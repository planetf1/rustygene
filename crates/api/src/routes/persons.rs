use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, put};
use axum::{Json, Router};
use chrono::Utc;
use rustygene_core::assertion::{AssertionStatus, EvidenceType};
use rustygene_core::event::{Event, EventType};
use rustygene_core::person::{Person, PersonName};
use rustygene_core::types::DateValue;
use rustygene_core::types::{ActorRef, EntityId, Gender};
use rustygene_storage::{
    EntityType, FieldAssertion, JsonAssertion, Pagination, StorageError, StorageErrorCode,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::errors::{parse_entity_id, ApiError};
use crate::models::persons::{
    AssertionValueResponse, CreateAssertionRequest, CreatePersonRequest, CreatedPersonResponse,
    FamilySummaryResponse, GenderAssertionResponse, PersonDetailResponse, PersonListResponse,
    PersonNameAssertion, PersonResponse, TimelineEventResponse,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
struct PersonsQuery {
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    offset: Option<u32>,
    /// Free-text search on display name (case-insensitive substring match).
    #[serde(default)]
    q: Option<String>,
    /// Sort field: name | birth_year | death_year | assertion_count
    #[serde(default)]
    sort: Option<String>,
    /// Sort direction: asc | desc (default: asc)
    #[serde(default)]
    dir: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct UpdatePersonAssertionRequest {
    #[serde(default)]
    confidence: Option<f64>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    preferred: Option<bool>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_persons).post(create_person))
        .route(
            "/{id}",
            get(get_person).put(update_person).delete(delete_person),
        )
        .route(
            "/{id}/assertions",
            get(get_person_assertions).post(create_person_assertion),
        )
        .route(
            "/{id}/assertions/{assertion_id}",
            put(update_person_assertion),
        )
        .route("/{id}/timeline", get(get_person_timeline))
        .route("/{id}/families", get(get_person_families))
}

/// List persons with pagination, sorting, and name filtering.
///
/// Returns a summaries of persons, including display name, birth/death years,
/// and assertion counts. This handler uses optimized SQL to avoid N+1 queries.
async fn list_persons(
    State(state): State<AppState>,
    Query(query): Query<PersonsQuery>,
) -> Result<Json<PersonListResponse>, ApiError> {
    if state.sqlite_backend.is_none() {
        return Ok(Json(list_persons_fallback(&state, &query).await?));
    }

    // Use a single SQL query to fetch persons with aggregated assertion counts and
    // birth/death years, avoiding N+1 queries for each person.
    let backend = state
        .sqlite_backend
        .clone()
        .ok_or_else(|| ApiError::internal("list_persons requires sqlite backend"))?;

    // Push WHERE / ORDER BY / LIMIT / OFFSET into SQL using indexed generated columns.
    let sort_field = query.sort.as_deref().unwrap_or("name");
    let descending = query.dir.as_deref() == Some("desc");
    let dir = if descending { "DESC" } else { "ASC" };
    let limit = query.limit.unwrap_or(50) as i64;
    let offset = query.offset.unwrap_or(0) as i64;

    // ORDER BY fragment — column names come from a fixed match, not user input.
    let order_by = match sort_field {
        "birth_year" => format!("p.birth_year {dir} NULLS LAST"),
        "death_year" => format!("p.death_year {dir} NULLS LAST"),
        "assertion_count" => format!(
            "(SELECT COUNT(*) FROM assertions WHERE entity_id = p.id AND sandbox_id IS NULL) {dir}"
        ),
        _ => format!(
            "LOWER(COALESCE(p.primary_surname, '')) {dir}, LOWER(COALESCE(p.primary_given_name, '')) {dir}"
        ),
    };

    struct PersonRow {
        total_count: i64,
        id: String,
        data: String,
        assertion_counts_json: Option<String>,
        birth_year: Option<i32>,
        death_year: Option<i32>,
    }

    let (rows, total) = backend.with_connection(|conn: &mut rusqlite::Connection| {
        let search_pattern: Option<String> = query.q.as_ref().map(|q| {
            format!("%{}%", q.replace('%', "\\%").replace('_', "\\_"))
        });

        let where_clause = if search_pattern.is_some() {
            " WHERE (p.primary_given_name LIKE ?1 ESCAPE '\\' OR p.primary_surname LIKE ?1 ESCAPE '\\')"
        } else {
            ""
        };

        let sql = format!(
            "SELECT COUNT(*) OVER () AS total_count, p.id, p.data,
                (SELECT json_group_object(field, cnt)
                 FROM (SELECT field, COUNT(*) AS cnt FROM assertions
                       WHERE entity_id = p.id AND sandbox_id IS NULL GROUP BY field)
                ) AS assertion_counts_json,
                p.birth_year,
                p.death_year
             FROM persons p
             {where_clause}
             ORDER BY {order_by}
             LIMIT ?2 OFFSET ?3"
        );

        let mut stmt = conn.prepare(&sql).map_err(|e| StorageError {
            code: StorageErrorCode::Backend,
            message: format!("prepare list_persons query failed: {e}"),
        })?;

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<PersonRow> {
            Ok(PersonRow {
                total_count: row.get(0)?,
                id: row.get(1)?,
                data: row.get(2)?,
                assertion_counts_json: row.get(3)?,
                birth_year: row.get(4)?,
                death_year: row.get(5)?,
            })
        };

        let raw_rows = if let Some(ref pattern) = search_pattern {
            stmt.query_map(rusqlite::params![pattern, limit, offset], map_row)
        } else {
            stmt.query_map(rusqlite::params![rusqlite::types::Null, limit, offset], map_row)
        }
        .map_err(|e| StorageError {
            code: StorageErrorCode::Backend,
            message: format!("list_persons query failed: {e}"),
        })?
        .filter_map(|r: Result<PersonRow, rusqlite::Error>| r.ok())
        .collect::<Vec<_>>();

        let total = raw_rows.first().map_or(0, |r| r.total_count) as usize;
        Ok((raw_rows, total))
    })?;

    let mut items: Vec<PersonResponse> = Vec::with_capacity(rows.len());
    for row in rows {
        let person: rustygene_core::person::Person = match serde_json::from_str(&row.data) {
            Ok(p) => p,
            Err(_) => continue,
        };
        let display_name = display_name_for_person(&person);
        let assertion_counts: BTreeMap<String, usize> = row
            .assertion_counts_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .and_then(|v: serde_json::Value| v.as_object().cloned())
            .map(|obj: serde_json::Map<String, serde_json::Value>| {
                obj.into_iter()
                    .filter_map(|(k, v): (String, serde_json::Value)| {
                        v.as_u64().map(|n| (k, n as usize))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let id = match Uuid::parse_str(&row.id).map(EntityId) {
            Ok(id) => id,
            Err(_) => continue,
        };
        items.push(PersonResponse {
            id,
            display_name,
            birth_year: row.birth_year,
            death_year: row.death_year,
            assertion_counts,
        });
    }

    Ok(Json(PersonListResponse { total, items }))
}

async fn list_persons_fallback(
    state: &AppState,
    query: &PersonsQuery,
) -> Result<PersonListResponse, ApiError> {
    let mut response: Vec<PersonResponse> = Vec::new();
    let people = state
        .storage
        .list_persons(Pagination {
            limit: u32::MAX,
            offset: 0,
        })
        .await?;

    for person in people {
        let assertions = state
            .storage
            .list_assertion_records_for_entity(person.id)
            .await?;
        let events = state.storage.list_events_for_person(person.id).await?;
        let (birth_year, death_year) = birth_death_years_from_events(&events);

        let mut assertion_counts = BTreeMap::new();
        for record in assertions {
            *assertion_counts.entry(record.field).or_insert(0) += 1;
        }

        response.push(PersonResponse {
            id: person.id,
            display_name: display_name_for_person(&person),
            birth_year,
            death_year,
            assertion_counts,
        });
    }

    if let Some(ref q) = query.q {
        let q_lc = q.to_lowercase();
        response.retain(|p| p.display_name.to_lowercase().contains(&q_lc));
    }

    let sort_field = query.sort.as_deref().unwrap_or("name");
    let descending = query.dir.as_deref() == Some("desc");
    match sort_field {
        "birth_year" => response.sort_by(|a, b| {
            let ord = a.birth_year.cmp(&b.birth_year);
            if descending {
                ord.reverse()
            } else {
                ord
            }
        }),
        "death_year" => response.sort_by(|a, b| {
            let ord = a.death_year.cmp(&b.death_year);
            if descending {
                ord.reverse()
            } else {
                ord
            }
        }),
        "assertion_count" => response.sort_by(|a, b| {
            let ca: usize = a.assertion_counts.values().sum();
            let cb: usize = b.assertion_counts.values().sum();
            let ord = ca.cmp(&cb);
            if descending {
                ord.reverse()
            } else {
                ord
            }
        }),
        _ => response.sort_by(|a, b| {
            let ord = a
                .display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase());
            if descending {
                ord.reverse()
            } else {
                ord
            }
        }),
    }

    let total = response.len();
    let limit = query.limit.unwrap_or(50) as usize;
    let offset = query.offset.unwrap_or(0) as usize;
    let items = response.into_iter().skip(offset).take(limit).collect();

    Ok(PersonListResponse { total, items })
}

fn birth_death_years_from_events(events: &[Event]) -> (Option<i32>, Option<i32>) {
    let mut birth_year: Option<i32> = None;
    let mut death_year: Option<i32> = None;

    for event in events {
        let year = extract_event_year(event);
        if let Some(year) = year {
            match event.event_type {
                EventType::Birth => {
                    birth_year = Some(match birth_year {
                        Some(existing) => existing.min(year),
                        None => year,
                    });
                }
                EventType::Death => {
                    death_year = Some(match death_year {
                        Some(existing) => existing.max(year),
                        None => year,
                    });
                }
                _ => {}
            }
        }
    }

    (birth_year, death_year)
}

fn extract_event_year(event: &Event) -> Option<i32> {
    match &event.date {
        Some(DateValue::Exact { date, .. }) => Some(date.year),
        Some(DateValue::Before { date, .. }) => Some(date.year),
        Some(DateValue::After { date, .. }) => Some(date.year),
        Some(DateValue::About { date, .. }) => Some(date.year),
        Some(DateValue::Tolerance { date, .. }) => Some(date.year),
        Some(DateValue::Range { from, .. }) => Some(from.year),
        Some(DateValue::Quarter { year, .. }) => Some(*year),
        Some(DateValue::Textual { .. }) | None => None,
    }
}

/// Create a new person entity with an initial name and optional gender.
///
/// This creates a bare Person record and populates initial confirmed assertions
/// for the provided name and gender fields.
async fn create_person(
    State(state): State<AppState>,
    Json(request): Json<CreatePersonRequest>,
) -> Result<impl IntoResponse, ApiError> {
    validate_create_person_request(&request)?;

    let person_id = EntityId::new();
    let person_name = request.to_person_name();
    let person = Person {
        id: person_id,
        names: vec![person_name.clone()],
        gender: request.gender.clone().unwrap_or(Gender::Unknown),
        living: true,
        private: false,
        original_xref: None,
        _raw_gedcom: Default::default(),
    };

    state.storage.create_person(&person).await?;
    state
        .storage
        .create_assertion(
            person_id,
            EntityType::Person,
            "name",
            &json_assertion(person_name, Some(0.95), None, None, Vec::new(), None)?,
        )
        .await?;

    if let Some(gender) = request.gender {
        state
            .storage
            .create_assertion(
                person_id,
                EntityType::Person,
                "gender",
                &json_assertion(gender, Some(0.95), None, None, Vec::new(), None)?,
            )
            .await?;
    }

    state.publish_entity_created("person", person_id, "user");

    Ok((
        StatusCode::CREATED,
        Json(CreatedPersonResponse { id: person_id }),
    ))
}

/// Fetch full details for a specific person by unique ID.
///
/// Includes names, timeline events, gender assertions, and family memberships.
async fn get_person(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PersonDetailResponse>, ApiError> {
    let person_id = parse_entity_id(&id)?;
    let person = state.storage.get_person(person_id).await?;
    let assertions = state
        .storage
        .list_assertion_records_for_entity(person_id)
        .await?;
    let events = state.storage.list_events_for_person(person_id).await?;
    let families = state.storage.list_families_for_person(person_id).await?;

    Ok(Json(PersonDetailResponse {
        id: person.id,
        names: name_assertions(&assertions),
        events: events.iter().map(TimelineEventResponse::from).collect(),
        gender_assertions: gender_assertions(&assertions),
        families: families.iter().map(FamilySummaryResponse::from).collect(),
    }))
}

/// Update a person's core data by adding a new name or gender assertion.
async fn update_person(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<CreatePersonRequest>,
) -> Result<Json<CreatedPersonResponse>, ApiError> {
    validate_create_person_request(&request)?;

    let person_id = parse_entity_id(&id)?;
    let mut person = state.storage.get_person(person_id).await?;
    let person_name = request.to_person_name();

    person.names.push(person_name.clone());
    if let Some(gender) = request.gender.clone() {
        person.gender = gender;
    }

    state.storage.update_person(&person).await?;
    state
        .storage
        .create_assertion(
            person_id,
            EntityType::Person,
            "name",
            &json_assertion(person_name, Some(0.95), None, None, Vec::new(), None)?,
        )
        .await?;

    if let Some(gender) = request.gender {
        state
            .storage
            .create_assertion(
                person_id,
                EntityType::Person,
                "gender",
                &json_assertion(gender, Some(0.95), None, None, Vec::new(), None)?,
            )
            .await?;
    }

    state.publish_entity_updated("person", person_id, "user");

    Ok(Json(CreatedPersonResponse { id: person_id }))
}

/// Delete a person entity and all associated assertions.
async fn delete_person(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let person_id = parse_entity_id(&id)?;
    let _ = state.storage.get_person(person_id).await?;
    state.storage.delete_person(person_id).await?;
    state.publish_entity_deleted("person", person_id, "user");
    Ok(StatusCode::NO_CONTENT)
}

/// List all assertions (claims) recorded for a specific person.
async fn get_person_assertions(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<BTreeMap<String, Vec<AssertionValueResponse>>>, ApiError> {
    let person_id = parse_entity_id(&id)?;
    let _ = state.storage.get_person(person_id).await?;
    let records = state
        .storage
        .list_assertion_records_for_entity(person_id)
        .await?;

    let mut grouped: BTreeMap<String, Vec<AssertionValueResponse>> = BTreeMap::new();
    for record in records {
        grouped
            .entry(record.field.clone())
            .or_default()
            .push(AssertionValueResponse {
                assertion_id: record.assertion.id,
                field: record.field,
                value: record.assertion.value.clone(),
                status: record.assertion.status.clone(),
                confidence: record.assertion.confidence,
                evidence_type: record.assertion.evidence_type.clone(),
                sources: dedupe_citation_refs(record.assertion.source_citations),
            });
    }

    Ok(Json(grouped))
}

/// Propose a new assertion for a person (e.g., a new name, occupation, or birth fact).
async fn create_person_assertion(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<CreateAssertionRequest>,
) -> Result<impl IntoResponse, ApiError> {
    if request.field.trim().is_empty() {
        return Err(ApiError::BadRequest {
            message:
                "Assertion field must not be empty. Provide a non-empty string for the field name."
                    .to_string(),
            details: Some(serde_json::json!({ "field": request.field })),
        });
    }

    let person_id = parse_entity_id(&id)?;
    let _ = state.storage.get_person(person_id).await?;
    let assertion = JsonAssertion {
        id: EntityId::new(),
        value: request.value,
        confidence: request.confidence.unwrap_or(0.8),
        status: request.status.unwrap_or(AssertionStatus::Proposed),
        evidence_type: request.evidence_type.unwrap_or(EvidenceType::Direct),
        source_citations: request.source_citations,
        proposed_by: request
            .proposed_by
            .unwrap_or_else(|| ActorRef::User("api".to_string())),
        created_at: Utc::now(),
        reviewed_at: None,
        reviewed_by: None,
    };

    state
        .storage
        .create_assertion(person_id, EntityType::Person, &request.field, &assertion)
        .await?;

    state.publish_entity_updated("person", person_id, "user");

    Ok((
        StatusCode::CREATED,
        Json(AssertionValueResponse {
            assertion_id: assertion.id,
            field: request.field,
            value: assertion.value,
            status: assertion.status,
            confidence: assertion.confidence,
            evidence_type: assertion.evidence_type,
            sources: assertion.source_citations,
        }),
    ))
}

/// Update an existing assertion's status, confidence, or preferred flag.
async fn update_person_assertion(
    State(state): State<AppState>,
    Path((id, assertion_id)): Path<(String, String)>,
    Json(request): Json<UpdatePersonAssertionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let person_id = parse_entity_id(&id)?;
    let _ = state.storage.get_person(person_id).await?;
    let assertion_id = parse_entity_id(&assertion_id)?;

    if request.confidence.is_none() && request.status.is_none() && request.preferred.is_none() {
        return Err(ApiError::BadRequest {
            message: "Missing update parameters. At least one of 'confidence', 'status', or 'preferred' must be provided in the request body.".to_string(),
            details: Some(serde_json::json!({ "provided": request })),
        });
    }

    if let Some(confidence) = request.confidence {
        if !(0.0..=1.0).contains(&confidence) {
            return Err(ApiError::BadRequest {
                message: format!("Confidence is out of range (got {confidence}). Provide a float between 0.0 and 1.0 (inclusive)."),
                details: Some(serde_json::json!({ "confidence": confidence, "range": [0.0, 1.0] })),
            });
        }

        state
            .storage
            .update_assertion_confidence(
                assertion_id,
                person_id,
                rustygene_storage::EntityType::Person,
                confidence,
            )
            .await?;
    }

    if let Some(status_raw) = request.status.as_deref() {
        let status = match status_raw.trim().to_ascii_lowercase().as_str() {
            "pending" | "proposed" => AssertionStatus::Proposed,
            "approved" | "confirmed" => AssertionStatus::Confirmed,
            "rejected" | "retract" | "retracted" => AssertionStatus::Rejected,
            "disputed" => AssertionStatus::Disputed,
            value => {
                return Err(ApiError::BadRequest {
                    message: format!("Invalid assertion status: '{value}'. Valid values are: proposed (pending), confirmed (approved), rejected (retract), disputed."),
                    details: Some(serde_json::json!({ "invalid_status": value, "allowed": ["proposed", "pending", "confirmed", "approved", "rejected", "retracted", "retract", "disputed"] })),
                })
            }
        };

        state
            .storage
            .update_assertion_status(assertion_id, status)
            .await?;
    }

    if let Some(preferred) = request.preferred {
        state
            .storage
            .set_assertion_preferred(
                assertion_id,
                person_id,
                rustygene_storage::EntityType::Person,
                preferred,
            )
            .await?;
    }

    state.publish_entity_updated("person", person_id, "user");

    Ok(Json(serde_json::json!({ "id": assertion_id })))
}

async fn get_person_timeline(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<TimelineEventResponse>>, ApiError> {
    let person_id = parse_entity_id(&id)?;
    let _ = state.storage.get_person(person_id).await?;
    let events = state.storage.list_events_for_person(person_id).await?;
    Ok(Json(
        events.iter().map(TimelineEventResponse::from).collect(),
    ))
}

async fn get_person_families(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<super::super::models::families::FamilySummaryForPerson>>, ApiError> {
    let person_id = parse_entity_id(&id)?;
    let _ = state.storage.get_person(person_id).await?;

    let families = state.storage.list_families_for_person(person_id).await?;

    // Collect all partner IDs for a single batch fetch.
    let mut partner_ids: Vec<rustygene_core::types::EntityId> = Vec::new();
    for family in &families {
        if let Some(pid) = family.partner1_id {
            partner_ids.push(pid);
        }
        if let Some(pid) = family.partner2_id {
            partner_ids.push(pid);
        }
    }
    partner_ids.sort_unstable();
    partner_ids.dedup();
    let persons = state.storage.get_persons_batch(&partner_ids).await?;

    let mut response = Vec::with_capacity(families.len());
    for family in families {
        let partner1 = family.partner1_id.and_then(|pid| persons.get(&pid));
        let partner2 = family.partner2_id.and_then(|pid| persons.get(&pid));

        let your_role = if family.partner1_id == Some(person_id) {
            "partner1".to_string()
        } else if family.partner2_id == Some(person_id) {
            "partner2".to_string()
        } else if family.child_links.iter().any(|c| c.child_id == person_id) {
            "child".to_string()
        } else {
            "unknown".to_string()
        };

        response.push(super::super::models::families::FamilySummaryForPerson {
            id: family.id,
            partner1: partner1.map(|p| super::super::models::families::PartnerSummary {
                id: p.id,
                display_name: display_name_for_person(p),
            }),
            partner2: partner2.map(|p| super::super::models::families::PartnerSummary {
                id: p.id,
                display_name: display_name_for_person(p),
            }),
            your_role,
        });
    }

    Ok(Json(response))
}

fn validate_create_person_request(request: &CreatePersonRequest) -> Result<(), ApiError> {
    if request.given_names.is_empty() {
        return Err(ApiError::BadRequest {
            message: "Creation request is missing 'given_names'. Provide at least one given name."
                .to_string(),
            details: Some(serde_json::json!({ "field": "given_names" })),
        });
    }

    if request.surnames.is_empty() {
        return Err(ApiError::BadRequest {
            message: "Creation request is missing 'surnames'. Provide at least one surname."
                .to_string(),
            details: Some(serde_json::json!({ "field": "surnames" })),
        });
    }

    Ok(())
}

fn display_name_for_person(person: &Person) -> String {
    let primary = person.primary_name();
    let surname = primary
        .surnames
        .iter()
        .map(|surname| surname.value.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    if surname.is_empty() {
        primary.given_names
    } else if primary.given_names.is_empty() {
        surname
    } else {
        format!("{} {}", primary.given_names, surname)
    }
}

fn name_assertions(assertions: &[FieldAssertion]) -> Vec<PersonNameAssertion> {
    assertions
        .iter()
        .filter(|record| record.field == "name")
        .filter_map(|record| {
            serde_json::from_value::<PersonName>(record.assertion.value.clone())
                .ok()
                .map(|name| PersonNameAssertion {
                    assertion_id: record.assertion.id,
                    given_names: name
                        .given_names
                        .split_whitespace()
                        .map(ToString::to_string)
                        .collect(),
                    surnames: name.surnames,
                    name_type: Some(name.name_type),
                    sort_as: name.sort_as,
                    call_name: name.call_name,
                    confidence: record.assertion.confidence,
                    sources: record.assertion.source_citations.clone(),
                })
        })
        .collect()
}

fn gender_assertions(assertions: &[FieldAssertion]) -> Vec<GenderAssertionResponse> {
    assertions
        .iter()
        .filter(|record| record.field == "gender")
        .filter_map(|record| {
            serde_json::from_value::<Gender>(record.assertion.value.clone())
                .ok()
                .map(|gender| GenderAssertionResponse {
                    assertion_id: record.assertion.id,
                    value: gender,
                    confidence: record.assertion.confidence,
                    sources: record.assertion.source_citations.clone(),
                })
        })
        .collect()
}

fn json_assertion<T: serde::Serialize>(
    value: T,
    confidence: Option<f64>,
    status: Option<AssertionStatus>,
    evidence_type: Option<EvidenceType>,
    source_citations: Vec<rustygene_core::evidence::CitationRef>,
    proposed_by: Option<ActorRef>,
) -> Result<JsonAssertion, ApiError> {
    Ok(JsonAssertion {
        id: EntityId::new(),
        value: serde_json::to_value(value)
            .map_err(|err| ApiError::internal(format!("serialize assertion failed: {err}")))?,
        confidence: confidence.unwrap_or(0.9),
        status: status.unwrap_or(AssertionStatus::Confirmed),
        evidence_type: evidence_type.unwrap_or(EvidenceType::Direct),
        source_citations,
        proposed_by: proposed_by.unwrap_or_else(|| ActorRef::User("api".to_string())),
        created_at: Utc::now(),
        reviewed_at: None,
        reviewed_by: None,
    })
}

fn dedupe_citation_refs(
    citation_refs: Vec<rustygene_core::evidence::CitationRef>,
) -> Vec<rustygene_core::evidence::CitationRef> {
    let mut unique = Vec::with_capacity(citation_refs.len());
    for citation_ref in citation_refs {
        if !unique.contains(&citation_ref) {
            unique.push(citation_ref);
        }
    }
    unique
}
