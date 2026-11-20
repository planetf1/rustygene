//! OpenStreetMap Nominatim connector — free, no key, worldwide place search.
//!
//! `https://nominatim.openstreetmap.org/search?q=...&format=jsonv2`
//! Usage policy: max 1 req/s, descriptive User-Agent (set in Transport::live).
//! Fixtures keep tests offline.

use async_trait::async_trait;

use crate::scoring::name_score;
use crate::{
    ConnectorCapability, ConnectorError, ConnectorInfo, ConnectorKind, MatchHit, PersonQuery,
    PlaceHit, PlaceQuery, Transport,
};

const BASE: &str = "https://nominatim.openstreetmap.org/search";

pub struct NominatimConnector {
    transport: Transport,
    base: String,
}

impl NominatimConnector {
    pub fn new(transport: Transport) -> Self {
        Self {
            transport,
            base: BASE.to_string(),
        }
    }

    /// Custom base URL (e.g. a self-hosted Nominatim mirror).
    pub fn with_base(transport: Transport, base: &str) -> Self {
        Self {
            transport,
            base: base.trim_end_matches('/').to_string(),
        }
    }
}

#[async_trait]
impl crate::Connector for NominatimConnector {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            name: "nominatim".to_string(),
            kind: ConnectorKind::Places,
            enabled: true,
            requires_key: false,
            capabilities: vec![ConnectorCapability::SearchPlace],
            description:
                "OpenStreetMap Nominatim (free, no key, 1 req/s): worldwide place search → lat/long"
                    .to_string(),
        }
    }

    async fn search_person(&self, _q: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError> {
        Ok(Vec::new())
    }

    async fn search_place(&self, q: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError> {
        let name = q.name.trim();
        if name.is_empty() {
            return Ok(Vec::new());
        }
        let mut url = format!(
            "{}?q={}&format=jsonv2&limit=10&addressdetails=1",
            self.base,
            urlencode(name)
        );
        if let Some(cc) = q.country.as_deref() {
            let cc = cc.trim().to_ascii_lowercase();
            if cc.len() == 2 {
                url.push_str(&format!("&countrycodes={cc}"));
            }
        }
        let body = self.transport.get_json(&url).await?;
        let items = body.as_array().cloned().unwrap_or_default();

        let mut hits = Vec::new();
        for item in items {
            let display = item
                .get("display_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if display.is_empty() {
                continue;
            }
            let mut score = name_score(
                &crate::scoring::name_tokens(name),
                &crate::scoring::name_tokens(&display),
            );
            // Boost when the query appears as a prefix of the display name.
            if display.to_lowercase().starts_with(&name.to_lowercase()) {
                score = score.max(0.9);
            }
            if score < 0.3 {
                continue;
            }
            let place_id = item
                .get("place_id")
                .and_then(|v| v.as_i64())
                .map(|i| i.to_string())
                .unwrap_or_default();
            let osm_type = item.get("osm_type").and_then(|v| v.as_str()).unwrap_or("");
            let osm_id = item
                .get("osm_id")
                .and_then(|v| v.as_i64())
                .map(|i| i.to_string());
            let url = match (osm_type, osm_id) {
                ("node" | "way" | "relation", Some(id)) => {
                    Some(format!("https://www.openstreetmap.org/{osm_type}/{id}"))
                }
                _ => None,
            };
            let lat = item
                .get("lat")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<f64>().ok());
            let lon = item
                .get("lon")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<f64>().ok());
            hits.push(PlaceHit {
                connector: "nominatim".to_string(),
                external_id: place_id,
                label: display,
                score,
                latitude: lat,
                longitude: lon,
                source_payload: item,
                url,
            });
        }

        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(10);
        Ok(hits)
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
