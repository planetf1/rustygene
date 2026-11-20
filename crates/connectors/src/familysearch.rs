//! FamilySearch connector — keyed (free key from https://developers.familysearch.org).
//!
//! Uses the FamilySearch Platform API with an OAuth2 client-credentials token
//! (API key as Basic username, empty password). Person search hits the public
//! tree search endpoint `/platform/v1/tree/persons?q=...`, which returns
//! `display` fields (name, birthDate, birthPlace, deathDate, deathPlace).
//!
//! Key comes from `RUSTYGENE_CONNECTOR_FAMILYSEARCH_KEY`. Without a key a
//! disabled placeholder is registered so `GET /connectors` explains how to
//! enable it. Fixtures keep tests offline (the token POST returns a canned
//! token in Fixture mode).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;

use crate::scoring::{combine, name_score, name_tokens, year_score};
use crate::{
    ConnectorCapability, ConnectorError, ConnectorInfo, ConnectorKind, MatchHit, PersonQuery,
    PlaceHit, PlaceQuery, SuggestedAssertion, Transport, TreeFragment,
};

const API_BASE: &str = "https://api.familysearch.org/platform/v1";
const TOKEN_URL: &str =
    "https://api.familysearch.org/platform/v1/oauth2/token?grant_type=client_credentials";

pub struct FamilySearchConnector {
    transport: Transport,
    api_key: String,
    token: Mutex<Option<(String, Instant)>>,
}

/// Registered-but-disabled placeholder so `GET /connectors` shows how to enable.
pub struct DisabledFamilySearch {
    reason: String,
}

impl DisabledFamilySearch {
    pub fn new(reason: String) -> Self {
        Self { reason }
    }
}

#[async_trait]
impl crate::Connector for DisabledFamilySearch {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            name: "familysearch".to_string(),
            kind: ConnectorKind::Tree,
            enabled: false,
            requires_key: true,
            capabilities: vec![],
            description: format!("FamilySearch tree search — disabled: {}", self.reason),
        }
    }
    async fn search_person(&self, _q: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError> {
        Err(ConnectorError::Disabled(self.reason.clone()))
    }
    async fn search_place(&self, _q: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError> {
        Err(ConnectorError::Disabled(self.reason.clone()))
    }
}

impl FamilySearchConnector {
    pub fn new(api_key: String, transport: Transport) -> Self {
        Self {
            transport,
            api_key,
            token: Mutex::new(None),
        }
    }

    /// OAuth2 client-credentials token, cached until ~60s before expiry.
    async fn access_token(&self) -> Result<String, ConnectorError> {
        {
            let guard = self.token.lock().unwrap();
            if let Some((token, expiry)) = guard.as_ref() {
                if Instant::now() < *expiry {
                    return Ok(token.clone());
                }
            }
        }
        let body = self
            .transport
            .post_form_json(
                TOKEN_URL,
                &[("grant_type".to_string(), "client_credentials".to_string())],
                Some((&self.api_key, "")),
            )
            .await?;
        let token = body
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ConnectorError::Auth("token response missing access_token".to_string()))?
            .to_string();
        let expires_in = body
            .get("expires_in")
            .and_then(|v| v.as_i64())
            .unwrap_or(3600);
        let expiry = Instant::now() + Duration::from_secs((expires_in - 60).max(60) as u64);
        *self.token.lock().unwrap() = Some((token.clone(), expiry));
        Ok(token)
    }
}

#[async_trait]
impl crate::Connector for FamilySearchConnector {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            name: "familysearch".to_string(),
            kind: ConnectorKind::Tree,
            enabled: true,
            requires_key: true,
            capabilities: vec![ConnectorCapability::SearchPerson, ConnectorCapability::TreeLink],
            description: "FamilySearch tree search (free API key, rate-limited): person records with birth/death date+place"
                .to_string(),
        }
    }

    async fn search_person(&self, q: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError> {
        let token = self.access_token().await?;

        // FamilySearch query syntax: field:value pairs, space separated.
        let mut parts: Vec<String> = vec![format!("surname:{}", q.surname.replace(' ', "%20"))];
        if let Some(g) = q
            .given_names
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("givenName:{}", g.replace(' ', "%20")));
        }
        if let Some(y) = q.year {
            let event = q.event.as_deref().unwrap_or("birth");
            parts.push(format!("{event}LikeDate:{y}"));
        }
        if let Some(p) = q.place.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let event = q.event.as_deref().unwrap_or("birth");
            parts.push(format!("{event}LikePlace:{}", p.replace(' ', "%20")));
        }
        let query = parts.join(" ");
        let url = format!("{API_BASE}/tree/persons?q={}&count=25", urlencode(&query));
        let body = self
            .transport
            .get_json_headers(&url, &[("Authorization", &format!("Bearer {token}"))])
            .await?;

        let mut hits = Vec::new();
        if let Some(persons) = body.get("persons").and_then(|p| p.as_array()) {
            for person in persons {
                let display = person.get("display").cloned().unwrap_or_default();
                let name = display
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let birth_date = display.get("birthDate").and_then(|v| v.as_str());
                let cand_year = birth_date.and_then(extract_year);
                let q_name = format!("{} {}", q.given_names.as_deref().unwrap_or(""), q.surname);
                let name_s = name_score(&name_tokens(&q_name), &name_tokens(&name));
                let year_s = year_score(q.year, cand_year);
                let place_s = match q.place.as_deref() {
                    Some(p) if !p.is_empty() => {
                        let hay = format!(
                            "{} {}",
                            display
                                .get("birthPlace")
                                .and_then(|v| v.as_str())
                                .unwrap_or(""),
                            display
                                .get("deathPlace")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                        );
                        if hay.to_lowercase().contains(&p.to_lowercase()) {
                            1.0
                        } else {
                            0.2
                        }
                    }
                    _ => 0.5,
                };
                let score = combine(&[(0.55, name_s), (0.30, year_s), (0.15, place_s)]);
                if score < 0.35 {
                    continue;
                }
                hits.push(person_to_hit(person, score));
            }
        }

        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(25);
        Ok(hits)
    }

    async fn fetch_tree_fragment(
        &self,
        external_id: &str,
        generations: u8,
    ) -> Result<Option<TreeFragment>, ConnectorError> {
        let token = self.access_token().await?;
        let url = format!(
            "{API_BASE}/tree/person/{external_id}/ancestry?generations={}&personDetails=true",
            generations.min(10)
        );
        let body = self
            .transport
            .get_json_headers(&url, &[("Authorization", &format!("Bearer {token}"))])
            .await?;
        let persons: Vec<serde_json::Value> = body
            .get("persons")
            .and_then(|p| p.as_array())
            .cloned()
            .unwrap_or_default();
        if persons.is_empty() {
            return Ok(None);
        }
        let root_id = body
            .get("rootPersonId")
            .and_then(|v| v.as_str())
            .unwrap_or(external_id)
            .to_string();
        let mut hits: Vec<MatchHit> = persons
            .iter()
            .filter(|p| {
                !p.get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .is_empty()
            })
            .map(|p| {
                // Root scores 1.0; relatives slightly lower — within a
                // fragment, ordering is by relationship, not match quality.
                let score = if p.get("id").and_then(|v| v.as_str()) == Some(root_id.as_str()) {
                    1.0
                } else {
                    0.8
                };
                person_to_hit(p, score)
            })
            .collect();
        // Root first, then by score descending.
        hits.sort_by(|a, b| {
            let a_root = a.external_id == root_id;
            let b_root = b.external_id == root_id;
            b_root.cmp(&a_root).then(b.score.total_cmp(&a.score))
        });
        Ok(Some(TreeFragment {
            connector: "familysearch".to_string(),
            root: root_id,
            persons: hits,
            source_payload: body,
        }))
    }

    async fn search_place(&self, _q: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError> {
        // Person search only; places are covered by postcodes (UK) / usgs (USA) / wikidata.
        Ok(Vec::new())
    }
}

/// Build a MatchHit from a FamilySearch tree person object (display fields).
fn person_to_hit(person: &serde_json::Value, score: f64) -> MatchHit {
    let display = person.get("display").cloned().unwrap_or_default();
    let id = person
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let name = display
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let birth_date = display
        .get("birthDate")
        .and_then(|v| v.as_str())
        .map(String::from);
    let birth_place = display
        .get("birthPlace")
        .and_then(|v| v.as_str())
        .map(String::from);
    let death_date = display
        .get("deathDate")
        .and_then(|v| v.as_str())
        .map(String::from);
    let death_place = display
        .get("deathPlace")
        .and_then(|v| v.as_str())
        .map(String::from);

    let mut suggested = vec![SuggestedAssertion {
        field: "name".to_string(),
        value: serde_json::json!({ "display": name }),
        confidence: (0.45 * score).min(0.85),
    }];
    if let Some(d) = &birth_date {
        suggested.push(SuggestedAssertion {
            field: "birth_date".to_string(),
            value: serde_json::json!(d),
            confidence: (0.5 * score).min(0.9),
        });
    }
    if let Some(p) = &birth_place {
        suggested.push(SuggestedAssertion {
            field: "birth_place".to_string(),
            value: serde_json::json!(p),
            confidence: (0.4 * score).min(0.85),
        });
    }
    if let Some(d) = &death_date {
        suggested.push(SuggestedAssertion {
            field: "death_date".to_string(),
            value: serde_json::json!(d),
            confidence: (0.5 * score).min(0.9),
        });
    }
    if let Some(p) = &death_place {
        suggested.push(SuggestedAssertion {
            field: "death_place".to_string(),
            value: serde_json::json!(p),
            confidence: (0.4 * score).min(0.85),
        });
    }

    MatchHit {
        connector: "familysearch".to_string(),
        external_id: id.clone(),
        label: name,
        score,
        source_payload: person.clone(),
        suggested_assertions: suggested,
        url: Some(format!("https://www.familysearch.org/tree/person/{id}")),
    }
}

/// Pull the first plausible 4-digit year (1500–2100) out of a date string.
fn extract_year(date: &str) -> Option<i32> {
    let digits: String = date.chars().filter(|c| c.is_ascii_digit()).collect();
    let bytes = digits.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if let Ok(y) = digits[i..i + 4].parse::<i32>() {
            if (1500..=2100).contains(&y) {
                return Some(y);
            }
        }
        i += 1;
    }
    None
}

fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
