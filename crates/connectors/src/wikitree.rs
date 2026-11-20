//! WikiTree connector — free (read-only API needs only a free appId from
//! wikitree.com, no secret). Millions of profiles including ordinary people.
//!
//! `GET https://api.wikitree.com/api.php?action=searchPerson&FirstName=…&LastName=…&appId=…`
//! → `[{ "status": 0, "matches": [ {Id, Name, FirstName, LastName, BirthDate, …} ] }]`
//!
//! App id comes from `RUSTYGENE_CONNECTOR_WIKITREE_APP_ID` or the config file
//! (`connectors.wikitree_app_id`). Without it a disabled placeholder is
//! registered. Fixtures keep tests offline.

use async_trait::async_trait;

use crate::scoring::{combine, name_score, name_tokens, year_score};
use crate::{
    ConnectorCapability, ConnectorError, ConnectorInfo, ConnectorKind, MatchHit, PersonQuery,
    PlaceHit, PlaceQuery, SuggestedAssertion, Transport,
};

const API: &str = "https://api.wikitree.com/api.php";

pub struct WikiTreeConnector {
    transport: Transport,
    app_id: String,
}

/// Registered-but-disabled placeholder so `GET /connectors` shows how to enable.
pub struct DisabledWikiTree {
    reason: String,
}

impl DisabledWikiTree {
    pub fn new(reason: String) -> Self {
        Self { reason }
    }
}

#[async_trait]
impl crate::Connector for DisabledWikiTree {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            name: "wikitree".to_string(),
            kind: ConnectorKind::Tree,
            enabled: false,
            requires_key: false,
            capabilities: vec![],
            description: format!("WikiTree person search — disabled: {}", self.reason),
        }
    }
    async fn search_person(&self, _q: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError> {
        Err(ConnectorError::Disabled(self.reason.clone()))
    }
    async fn search_place(&self, _q: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError> {
        Err(ConnectorError::Disabled(self.reason.clone()))
    }
}

impl WikiTreeConnector {
    pub fn new(app_id: String, transport: Transport) -> Self {
        Self { transport, app_id }
    }
}

#[async_trait]
impl crate::Connector for WikiTreeConnector {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            name: "wikitree".to_string(),
            kind: ConnectorKind::Tree,
            enabled: true,
            requires_key: false,
            capabilities: vec![ConnectorCapability::SearchPerson],
            description: "WikiTree person search (free appId, rate-limited): profiles with birth/death date+place"
                .to_string(),
        }
    }

    async fn search_person(&self, q: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError> {
        if q.surname.trim().is_empty() {
            return Ok(Vec::new());
        }
        let mut url = format!(
            "{API}?action=searchPerson&LastName={}&fields=Id,Name,FirstName,LastName,BirthDate,BirthLocation,DeathDate,DeathLocation&appId={}",
            urlencode(&q.surname),
            urlencode(&self.app_id)
        );
        if let Some(g) = q
            .given_names
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            url.push_str(&format!("&FirstName={}", urlencode(g)));
        }
        if let Some(y) = q.year {
            url.push_str(&format!("&BirthDate={y}"));
        }
        if let Some(p) = q.place.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            url.push_str(&format!("&BirthLocation={}", urlencode(p)));
        }

        let body = self.transport.get_json(&url).await?;
        let matches = body
            .as_array()
            .and_then(|a| a.first())
            .and_then(|o| o.get("matches"))
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default();

        let mut hits = Vec::new();
        for m in matches {
            let wiki_name = m
                .get("Name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if wiki_name.is_empty() {
                continue;
            }
            let first = m.get("FirstName").and_then(|v| v.as_str()).unwrap_or("");
            let last = m.get("LastName").and_then(|v| v.as_str()).unwrap_or("");
            let label = format!("{first} {last}").trim().to_string();
            let birth_date = m
                .get("BirthDate")
                .and_then(|v| v.as_str())
                .map(String::from);
            let birth_place = m
                .get("BirthLocation")
                .and_then(|v| v.as_str())
                .map(String::from);
            let death_date = m
                .get("DeathDate")
                .and_then(|v| v.as_str())
                .map(String::from);
            let death_place = m
                .get("DeathLocation")
                .and_then(|v| v.as_str())
                .map(String::from);

            let cand_year = birth_date.as_deref().and_then(extract_year);
            let q_name = format!("{} {}", q.given_names.as_deref().unwrap_or(""), q.surname);
            let name_s = name_score(&name_tokens(&q_name), &name_tokens(&label));
            let year_s = year_score(q.year, cand_year);
            let place_s = match q.place.as_deref() {
                Some(p) if !p.is_empty() => {
                    let hay = birth_place.as_deref().unwrap_or("");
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

            let mut suggested = vec![SuggestedAssertion {
                field: "name".to_string(),
                value: serde_json::json!({ "display": label }),
                confidence: (0.45 * score).min(0.85),
            }];
            if let Some(d) = &birth_date {
                if !d.is_empty() {
                    suggested.push(SuggestedAssertion {
                        field: "birth_date".to_string(),
                        value: serde_json::json!(d),
                        confidence: (0.5 * score).min(0.9),
                    });
                }
            }
            if let Some(p) = &birth_place {
                if !p.is_empty() {
                    suggested.push(SuggestedAssertion {
                        field: "birth_place".to_string(),
                        value: serde_json::json!(p),
                        confidence: (0.4 * score).min(0.85),
                    });
                }
            }
            if let Some(d) = &death_date {
                if !d.is_empty() {
                    suggested.push(SuggestedAssertion {
                        field: "death_date".to_string(),
                        value: serde_json::json!(d),
                        confidence: (0.5 * score).min(0.9),
                    });
                }
            }
            if let Some(p) = &death_place {
                if !p.is_empty() {
                    suggested.push(SuggestedAssertion {
                        field: "death_place".to_string(),
                        value: serde_json::json!(p),
                        confidence: (0.4 * score).min(0.85),
                    });
                }
            }

            hits.push(MatchHit {
                connector: "wikitree".to_string(),
                external_id: wiki_name.clone(),
                label,
                score,
                source_payload: m.clone(),
                suggested_assertions: suggested,
                url: Some(format!("https://www.wikitree.com/wiki/{wiki_name}")),
            });
        }

        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(25);
        Ok(hits)
    }

    async fn search_place(&self, _q: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError> {
        // Person search only; places are covered by postcodes/usgs/nominatim/wikidata.
        Ok(Vec::new())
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
