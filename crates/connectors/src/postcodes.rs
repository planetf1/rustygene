//! postcodes.io connector — free, no key, UK postcode → coordinates/places.
//!
//! Used to normalise/geocode UK place hints and to attach lat/long to Place
//! entities. Fixtures keep tests offline.

use async_trait::async_trait;

use crate::scoring::name_score;
use crate::{
    ConnectorCapability, ConnectorError, ConnectorInfo, ConnectorKind, MatchHit, PersonQuery,
    PlaceHit, PlaceQuery, Transport,
};

const BASE: &str = "https://api.postcodes.io";

pub struct PostcodesIoConnector {
    transport: Transport,
    base: String,
}

impl PostcodesIoConnector {
    pub fn new(transport: Transport) -> Self {
        Self {
            transport,
            base: BASE.to_string(),
        }
    }

    /// Custom base URL (e.g. a self-hosted postcodes.io mirror).
    pub fn with_base(transport: Transport, base: &str) -> Self {
        Self {
            transport,
            base: base.to_string(),
        }
    }
}

#[async_trait]
impl crate::Connector for PostcodesIoConnector {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            name: "postcodes".to_string(),
            kind: ConnectorKind::Places,
            enabled: true,
            requires_key: false,
            capabilities: vec![ConnectorCapability::SearchPlace],
            description:
                "postcodes.io (free, no key): UK postcode lookup → admin districts + lat/long"
                    .to_string(),
        }
    }

    async fn search_person(&self, _q: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError> {
        Ok(Vec::new())
    }

    async fn search_place(&self, q: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError> {
        let mut hits = Vec::new();

        // 1. If a postcode was given, look it up directly.
        if let Some(pc) = q
            .postcode
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            let url = format!("{}/postcodes/{}", self.base, urlencode(pc));
            if let Ok(body) = self.transport.get_json(&url).await {
                if let Some(result) = body.get("result") {
                    hits.push(place_hit_from_postcode(result, 1.0));
                }
            }
        }

        // 2. Free-text place search (admin district / parish names).
        if !q.name.trim().is_empty() {
            let url = format!("{}/places?q={}&limit=10", self.base, urlencode(&q.name));
            if let Ok(body) = self.transport.get_json(&url).await {
                if let Some(arr) = body.get("result").and_then(|r| r.as_array()) {
                    for item in arr {
                        // postcodes.io /places returns name_1 (not "name").
                        let label = item
                            .get("name_1")
                            .or_else(|| item.get("name"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let score = name_score(
                            &crate::scoring::name_tokens(&q.name),
                            &crate::scoring::name_tokens(&label),
                        );
                        if score < 0.3 {
                            continue;
                        }
                        hits.push(PlaceHit {
                            connector: "postcodes".to_string(),
                            external_id: item
                                .get("code")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            label,
                            score,
                            latitude: item.get("latitude").and_then(|v| v.as_f64()),
                            longitude: item.get("longitude").and_then(|v| v.as_f64()),
                            source_payload: item.clone(),
                            url: Some("https://postcodes.io/".to_string()),
                        });
                    }
                }
            }
        }

        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(10);
        Ok(hits)
    }
}

fn place_hit_from_postcode(result: &serde_json::Value, score: f64) -> PlaceHit {
    let label = [
        result.get("admin_district").and_then(|v| v.as_str()),
        result.get("admin_county").and_then(|v| v.as_str()),
        result.get("postcode").and_then(|v| v.as_str()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ");
    PlaceHit {
        connector: "postcodes".to_string(),
        external_id: result
            .get("postcode")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        label,
        score,
        latitude: result.get("latitude").and_then(|v| v.as_f64()),
        longitude: result.get("longitude").and_then(|v| v.as_f64()),
        source_payload: result.clone(),
        url: result
            .get("postcode")
            .and_then(|v| v.as_str())
            .map(|pc| format!("https://postcodes.io/postcodes/{pc}")),
    }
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
