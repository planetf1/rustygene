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
use rustygene_connectors::{MatchHit, PersonQuery, PlaceQuery};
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
        .route("/{name}/search", post(search_connector))
        .route("/{name}/stage", post(stage_hit))
}

async fn list_connectors(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "connectors": state.connectors.list(),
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
    let connector = state
        .connectors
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
    let connector = state
        .connectors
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
    let source_title = format!("{} (external connector)", info.name);
    let existing = state
        .storage
        .list_sources(Pagination {
            limit: 1000,
            offset: 0,
        })
        .await?;
    let source_id = match existing.into_iter().find(|s| s.title == source_title) {
        Some(s) => s.id,
        None => {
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
            id
        }
    };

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
