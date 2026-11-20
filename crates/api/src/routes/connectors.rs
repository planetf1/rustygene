//! Connector search/match endpoints.
//!
//! - `GET  /api/v1/connectors` — list registered connectors and their status.
//! - `POST /api/v1/connectors/{name}/search` — search one connector (person or place).
//! - `POST /api/v1/connectors/{name}/stage` — turn a hit's suggested assertions
//!   into staging-queue proposals with full provenance (`connector:<name>`).
//!
//! Connectors never write to the tree directly; staging review does.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use rustygene_connectors::{ConnectorInfo, MatchHit, PersonQuery, PlaceQuery, Transport};
use rustygene_core::assertion::{AssertionStatus, EvidenceType};
use rustygene_core::evidence::{Citation, CitationRef, Source};
use rustygene_core::types::{ActorRef, EntityId};
use rustygene_storage::{EntityType, JsonAssertion, Pagination};
use serde::{Deserialize, Serialize};

use crate::errors::{parse_entity_id, ApiError};
use crate::routes::staging::parse_entity_type;
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_connectors))
        .route("/config", get(get_config).put(update_config))
        .route("/{name}/search", post(search_connector))
        .route("/{name}/stage", post(stage_hit))
        .route("/{name}/link", post(link_connector))
        .route("/{name}/import", post(import_fragment))
}

fn connectors_reg(
    state: &AppState,
) -> std::sync::RwLockReadGuard<'_, rustygene_connectors::ConnectorRegistry> {
    state.connectors.read().unwrap_or_else(|e| e.into_inner())
}

/// Masked view of the connector config (never returns key values).
fn masked_config(state: &AppState) -> Result<serde_json::Value, ApiError> {
    let file = rustygene_connectors::config::ConfigFile::load(&state.config_path)
        .map_err(|e| ApiError::internal(format!("load config: {e}")))?;
    let env_key = std::env::var("RUSTYGENE_CONNECTOR_FAMILYSEARCH_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .is_some();
    let env_index = std::env::var("RUSTYGENE_CONNECTOR_FREEUK_INDEX")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .is_some();
    let env_wt = std::env::var("RUSTYGENE_CONNECTOR_WIKITREE_APP_ID")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .is_some();
    Ok(serde_json::json!({
        "path": state.config_path,
        "familysearch_key_set": file.connectors.familysearch_key.is_some() || env_key,
        "familysearch_key_source": if env_key { "env" } else if file.connectors.familysearch_key.is_some() { "file" } else { "none" },
        "wikitree_app_id_set": file.connectors.wikitree_app_id.is_some() || env_wt,
        "wikitree_app_id_source": if env_wt { "env" } else if file.connectors.wikitree_app_id.is_some() { "file" } else { "none" },
        "freeuk_index": file.connectors.freeuk_index,
        "freeuk_index_source": if env_index { "env" } else if file.connectors.freeuk_index.is_some() { "file" } else { "none" },
        "disabled": file.connectors.disabled,
    }))
}

async fn get_config(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let mut body = masked_config(&state)?;
    body["connectors"] = serde_json::json!(connectors_reg(&state).list());
    Ok(Json(body))
}

fn apply_update(current: &mut Option<String>, update: &serde_json::Value) -> Result<(), ApiError> {
    match update {
        serde_json::Value::Null => *current = None,
        serde_json::Value::String(s) => *current = Some(s.clone()).filter(|s| !s.trim().is_empty()),
        other => {
            return Err(ApiError::bad_request(format!(
                "config field must be a string or null, got: {other}"
            )))
        }
    }
    Ok(())
}

/// Body is a raw map so that absent keys (keep), explicit null (clear) and
/// strings (set) stay distinguishable — `Option<T>` would collapse null and
/// absent both to `None`.
async fn update_config(
    State(state): State<AppState>,
    Json(body): Json<serde_json::Map<String, serde_json::Value>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut file = rustygene_connectors::config::ConfigFile::load(&state.config_path)
        .map_err(|e| ApiError::internal(format!("load config: {e}")))?;
    if let Some(v) = body.get("familysearch_key") {
        apply_update(&mut file.connectors.familysearch_key, v)?;
    }
    if let Some(v) = body.get("wikitree_app_id") {
        apply_update(&mut file.connectors.wikitree_app_id, v)?;
    }
    if let Some(v) = body.get("freeuk_index") {
        apply_update(&mut file.connectors.freeuk_index, v)?;
    }
    if let Some(serde_json::Value::Array(d)) = body.get("disabled") {
        file.connectors.disabled = d
            .iter()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
    } else if body.contains_key("disabled") {
        return Err(ApiError::bad_request(
            "'disabled' must be an array of names",
        ));
    }
    file.save(&state.config_path)
        .map_err(|e| ApiError::internal(format!("save config: {e}")))?;

    // Rebuild the registry (env still wins) and swap it in.
    let new_reg = rustygene_connectors::ConnectorRegistry::from_env_with_file(
        &state.config_path,
        Transport::live(),
    );
    let list = new_reg.list();
    *state.connectors.write().unwrap_or_else(|e| e.into_inner()) = new_reg;

    let mut body = masked_config(&state)?;
    body["connectors"] = serde_json::json!(list);
    Ok(Json(body))
}

/// Find-or-create the Source used for provenance of one connector.
async fn ensure_connector_source(
    state: &AppState,
    info: &ConnectorInfo,
) -> Result<EntityId, ApiError> {
    let source_title = format!("{} (external connector)", info.name);
    let existing = state
        .storage
        .list_sources(Pagination {
            limit: 1000,
            offset: 0,
        })
        .await?;
    if let Some(s) = existing.into_iter().find(|s| s.title == source_title) {
        return Ok(s.id);
    }
    let source = Source {
        id: EntityId::new(),
        title: source_title,
        author: None,
        publication_info: Some(format!("connector: {}", info.name)),
        abbreviation: None,
        repository_refs: Vec::new(),
        original_xref: None,
        _raw_gedcom: Default::default(),
    };
    let id = source.id;
    state.storage.create_source(&source).await?;
    Ok(id)
}

/// Create one Citation for a hit (volume/page from payload, URL in entry).
async fn create_hit_citation(
    state: &AppState,
    source_id: EntityId,
    hit: &MatchHit,
) -> Result<EntityId, ApiError> {
    let citation = Citation {
        id: EntityId::new(),
        source_id,
        volume: hit
            .source_payload
            .get("volume")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        page: hit
            .source_payload
            .get("page")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        folio: None,
        entry: Some(format!("{} [{}]", hit.label, hit.external_id)),
        confidence_level: None,
        date_accessed: None,
        transcription: None,
        _raw_gedcom: Default::default(),
    };
    let citation_id = citation.id;
    state.storage.create_citation(&citation).await?;
    Ok(citation_id)
}

async fn list_connectors(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "connectors": connectors_reg(&state).list(),
    }))
}

#[derive(Debug, Deserialize)]
struct SearchRequest {
    /// "person" or "place"
    entity_type: String,
    #[serde(default)]
    given_names: Option<String>,
    #[serde(default)]
    surname: Option<String>,
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    event: Option<String>,
    #[serde(default)]
    place: Option<String>,
    #[serde(default)]
    place_name: Option<String>,
    #[serde(default)]
    postcode: Option<String>,
    #[serde(default)]
    country: Option<String>,
    #[serde(default)]
    region: Option<String>,
}

#[derive(Debug, Serialize)]
struct SearchResponse {
    connector: String,
    entity_type: String,
    hits: Vec<serde_json::Value>,
}

async fn search_connector(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(request): Json<SearchRequest>,
) -> Result<Json<SearchResponse>, ApiError> {
    let connector = connectors_reg(&state)
        .get(&name)
        .ok_or_else(|| ApiError::not_found(format!("unknown connector: {name}")))?;
    let info = connector.info();
    if !info.enabled {
        return Err(ApiError::bad_request(format!(
            "connector '{name}' is disabled: {}",
            info.description
        )));
    }

    match request.entity_type.as_str() {
        "person" => {
            let surname = request.surname.clone().unwrap_or_default();
            if surname.trim().is_empty() {
                return Err(ApiError::bad_request(
                    "'surname' is required for person search".to_string(),
                ));
            }
            let hits = connector
                .search_person(&PersonQuery {
                    given_names: request.given_names.clone(),
                    surname,
                    year: request.year,
                    event: request.event.clone(),
                    place: request.place.clone(),
                })
                .await
                .map_err(|e| ApiError::internal(format!("connector {name} failed: {e}")))?;
            Ok(Json(SearchResponse {
                connector: name,
                entity_type: "person".to_string(),
                hits: hits
                    .into_iter()
                    .map(|h| serde_json::to_value(h).unwrap_or_default())
                    .collect(),
            }))
        }
        "place" => {
            let place_name = request.place_name.clone().or(request.place.clone());
            if place_name
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
                && request
                    .postcode
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
            {
                return Err(ApiError::bad_request(
                    "'place_name' or 'postcode' is required for place search".to_string(),
                ));
            }
            let hits = connector
                .search_place(&PlaceQuery {
                    name: place_name.unwrap_or_default(),
                    country: request.country.clone(),
                    postcode: request.postcode.clone(),
                    region: request.region.clone(),
                })
                .await
                .map_err(|e| ApiError::internal(format!("connector {name} failed: {e}")))?;
            Ok(Json(SearchResponse {
                connector: name,
                entity_type: "place".to_string(),
                hits: hits
                    .into_iter()
                    .map(|h| serde_json::to_value(h).unwrap_or_default())
                    .collect(),
            }))
        }
        other => Err(ApiError::bad_request(format!(
            "invalid entity_type '{other}': expected 'person' or 'place'"
        ))),
    }
}

#[derive(Debug, Deserialize)]
struct StageRequest {
    entity_id: String,
    entity_type: String,
    hit: MatchHit,
}

#[derive(Debug, Serialize)]
struct StageResponse {
    connector: String,
    staged: Vec<serde_json::Value>,
}

async fn stage_hit(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(request): Json<StageRequest>,
) -> Result<(StatusCode, Json<StageResponse>), ApiError> {
    let connector = connectors_reg(&state)
        .get(&name)
        .ok_or_else(|| ApiError::not_found(format!("unknown connector: {name}")))?;
    let info = connector.info();
    if !info.enabled {
        return Err(ApiError::bad_request(format!(
            "connector '{name}' is disabled: {}",
            info.description
        )));
    }
    let entity_id = parse_entity_id(&request.entity_id)?;
    let entity_type: EntityType = parse_entity_type(&request.entity_type)?;
    let hit = request.hit;

    // Provenance: find-or-create a Source for this connector, then one
    // Citation for this hit, and reference it from every staged assertion.
    let source_id = ensure_connector_source(&state, &info).await?;
    let citation_id = create_hit_citation(&state, source_id, &hit).await?;

    let submitted_by = format!("connector:{}", info.name);
    let mut staged = Vec::new();
    for suggested in &hit.suggested_assertions {
        let assertion = JsonAssertion {
            id: EntityId::new(),
            value: suggested.value.clone(),
            confidence: suggested.confidence.min(0.95),
            status: AssertionStatus::Proposed,
            evidence_type: EvidenceType::Indirect,
            source_citations: vec![CitationRef {
                citation_id,
                note: hit.url.clone(),
            }],
            proposed_by: ActorRef::Agent(submitted_by.clone()),
            created_at: Utc::now(),
            reviewed_at: None,
            reviewed_by: None,
        };
        let proposal_id = state
            .storage
            .submit_staging_proposal(
                entity_id,
                entity_type,
                &suggested.field,
                &assertion,
                &submitted_by,
            )
            .await?;
        staged.push(serde_json::json!({
            "field": suggested.field,
            "proposal_id": proposal_id,
            "confidence": suggested.confidence,
        }));
    }

    Ok((
        StatusCode::CREATED,
        Json(StageResponse {
            connector: name,
            staged,
        }),
    ))
}

#[derive(Debug, Deserialize)]
struct LinkRequest {
    /// When set, an `external_ref` link assertion is staged on this entity.
    entity_id: Option<String>,
    entity_type: Option<String>,
    external_id: String,
    #[serde(default)]
    generations: Option<u8>,
}

/// Tree link/import role: fetch the external tree fragment rooted at
/// `external_id`. If `entity_id` is given, also stage an `external_ref`
/// proposal linking that entity to the external record.
async fn link_connector(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(request): Json<LinkRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let connector = connectors_reg(&state)
        .get(&name)
        .ok_or_else(|| ApiError::not_found(format!("unknown connector: {name}")))?;
    let info = connector.info();
    if !info.enabled {
        return Err(ApiError::bad_request(format!(
            "connector '{name}' is disabled: {}",
            info.description
        )));
    }
    if !info
        .capabilities
        .contains(&rustygene_connectors::ConnectorCapability::TreeLink)
    {
        return Err(ApiError::bad_request(format!(
            "connector '{name}' does not support tree link/import (capabilities: {:?})",
            info.capabilities
        )));
    }

    let fragment = connector
        .fetch_tree_fragment(&request.external_id, request.generations.unwrap_or(2))
        .await
        .map_err(|e| ApiError::internal(format!("connector {name} failed: {e}")))?
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "connector '{name}' found no tree fragment for '{}'",
                request.external_id
            ))
        })?;

    let mut linked = serde_json::Value::Null;
    if let Some(entity_id_raw) = request.entity_id.as_deref().filter(|s| !s.is_empty()) {
        let entity_id = parse_entity_id(entity_id_raw)?;
        let entity_type: EntityType = parse_entity_type(
            request
                .entity_type
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("person"),
        )?;
        let root =
            fragment.persons.first().cloned().ok_or_else(|| {
                ApiError::internal("tree fragment has no root person".to_string())
            })?;
        let source_id = ensure_connector_source(&state, &info).await?;
        let citation_id = create_hit_citation(&state, source_id, &root).await?;
        let submitted_by = format!("connector:{}", info.name);
        let assertion = JsonAssertion {
            id: EntityId::new(),
            value: serde_json::json!({
                "connector": info.name,
                "external_id": request.external_id,
                "url": root.url,
            }),
            confidence: 0.9,
            status: AssertionStatus::Proposed,
            evidence_type: EvidenceType::Indirect,
            source_citations: vec![CitationRef {
                citation_id,
                note: root.url.clone(),
            }],
            proposed_by: ActorRef::Agent(submitted_by.clone()),
            created_at: Utc::now(),
            reviewed_at: None,
            reviewed_by: None,
        };
        let proposal_id = state
            .storage
            .submit_staging_proposal(
                entity_id,
                entity_type,
                "external_ref",
                &assertion,
                &submitted_by,
            )
            .await?;
        linked = serde_json::json!({
            "field": "external_ref",
            "proposal_id": proposal_id,
        });
    }

    Ok(Json(serde_json::json!({
        "connector": name,
        "fragment": fragment,
        "linked": linked,
    })))
}

#[derive(Debug, Deserialize)]
struct ImportRequest {
    external_id: String,
    #[serde(default)]
    generations: Option<u8>,
    /// When set, the fragment root is linked to this entity via an
    /// `external_ref` proposal instead of being staged as a new entity.
    #[serde(default)]
    link_entity_id: Option<String>,
}

/// Build a Person JSON payload from a connector hit (label → given/surname,
/// suggested assertions become extra assertions staged alongside).
fn person_data_from_hit(hit: &MatchHit) -> serde_json::Value {
    let display = hit
        .suggested_assertions
        .iter()
        .find(|s| s.field == "name")
        .and_then(|s| s.value.get("display"))
        .and_then(|v| v.as_str())
        .unwrap_or(&hit.label)
        .to_string();
    let tokens: Vec<&str> = display.split_whitespace().collect();
    let (given, surname) = if tokens.len() > 1 {
        (
            tokens[..tokens.len() - 1].join(" "),
            tokens[tokens.len() - 1].to_string(),
        )
    } else {
        (String::new(), display.clone())
    };
    serde_json::json!({
        "names": [{
            "name_type": "birth",
            "date_range": null,
            "given_names": given,
            "call_name": null,
            "surnames": [{"value": surname, "origin_type": "patrilineal", "connector": null}],
            "prefix": null,
            "suffix": null,
            "sort_as": null
        }],
        "gender": "unknown",
        "living": false,
        "private": false,
        "original_xref": null,
        "_raw_gedcom": {}
    })
}

/// Tree import: fetch the external fragment and stage one new-entity
/// proposal per person (root linked via `external_ref` when `link_entity_id`
/// is given). Approving a proposal in the staging queue creates the person.
async fn import_fragment(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(request): Json<ImportRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let connector = connectors_reg(&state)
        .get(&name)
        .ok_or_else(|| ApiError::not_found(format!("unknown connector: {name}")))?;
    let info = connector.info();
    if !info.enabled {
        return Err(ApiError::bad_request(format!(
            "connector '{name}' is disabled: {}",
            info.description
        )));
    }
    if !info
        .capabilities
        .contains(&rustygene_connectors::ConnectorCapability::TreeLink)
    {
        return Err(ApiError::bad_request(format!(
            "connector '{name}' does not support tree link/import (capabilities: {:?})",
            info.capabilities
        )));
    }

    let fragment = connector
        .fetch_tree_fragment(&request.external_id, request.generations.unwrap_or(2))
        .await
        .map_err(|e| ApiError::internal(format!("connector {name} failed: {e}")))?
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "connector '{name}' found no tree fragment for '{}'",
                request.external_id
            ))
        })?;

    let source_id = ensure_connector_source(&state, &info).await?;
    let submitted_by = format!("connector:{}", info.name);

    let mut imported = Vec::new();
    let mut linked = serde_json::Value::Null;

    for hit in &fragment.persons {
        let citation_id = create_hit_citation(&state, source_id, hit).await?;
        let is_root = hit.external_id == fragment.root;

        if is_root
            && request
                .link_entity_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty())
        {
            let entity_id = parse_entity_id(request.link_entity_id.as_deref().unwrap())?;
            let assertion = JsonAssertion {
                id: EntityId::new(),
                value: serde_json::json!({
                    "connector": info.name,
                    "external_id": hit.external_id,
                    "url": hit.url,
                }),
                confidence: 0.9,
                status: AssertionStatus::Proposed,
                evidence_type: EvidenceType::Indirect,
                source_citations: vec![CitationRef {
                    citation_id,
                    note: hit.url.clone(),
                }],
                proposed_by: ActorRef::Agent(submitted_by.clone()),
                created_at: Utc::now(),
                reviewed_at: None,
                reviewed_by: None,
            };
            let proposal_id = state
                .storage
                .submit_staging_proposal(
                    entity_id,
                    EntityType::Person,
                    "external_ref",
                    &assertion,
                    &submitted_by,
                )
                .await?;
            linked = serde_json::json!({
                "entity_id": entity_id,
                "field": "external_ref",
                "proposal_id": proposal_id,
            });
            continue;
        }

        let extra_assertions: Vec<serde_json::Value> = hit
            .suggested_assertions
            .iter()
            .map(|s| {
                serde_json::json!({
                    "field": s.field,
                    "value": s.value,
                    "confidence": s.confidence,
                    "source_citations": [{
                        "citation_id": citation_id,
                        "note": hit.url,
                    }],
                    "proposed_by": format!("connector:{}", info.name),
                })
            })
            .collect();

        let payload = JsonAssertion {
            id: EntityId::new(),
            value: serde_json::json!({
                "data": person_data_from_hit(hit),
                "extra_assertions": extra_assertions,
            }),
            confidence: hit.score.min(0.95),
            status: AssertionStatus::Proposed,
            evidence_type: EvidenceType::Indirect,
            source_citations: vec![CitationRef {
                citation_id,
                note: hit.url.clone(),
            }],
            proposed_by: ActorRef::Agent(submitted_by.clone()),
            created_at: Utc::now(),
            reviewed_at: None,
            reviewed_by: None,
        };
        let proposal_id = state
            .storage
            .submit_new_entity_proposal(EntityType::Person, &payload, &submitted_by)
            .await?;
        imported.push(serde_json::json!({
            "external_id": hit.external_id,
            "label": hit.label,
            "proposal_id": proposal_id,
        }));
    }

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "connector": name,
            "root": fragment.root,
            "imported": imported,
            "linked": linked,
        })),
    ))
}
