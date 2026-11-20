//! USGS GNIS connector — free, no key, USA place search.
//!
//! Queries The National Map Gazetteer (GNIS) ArcGIS REST FeatureServer:
//!   {base}/0/query?where=...&outFields=...&f=json&resultRecordCount=25
//! Keyless public endpoint, so this is always-on like wikidata/postcodes.
//! Fixtures keep tests offline.

use async_trait::async_trait;

use crate::scoring::name_score;
use crate::{
    ConnectorCapability, ConnectorError, ConnectorInfo, ConnectorKind, MatchHit, PersonQuery,
    PlaceHit, PlaceQuery, Transport,
};

const BASE: &str = "https://cartowfs.nationalmap.gov/arcgis/rest/services/geonames/FeatureServer";

pub struct UsgsGnisConnector {
    transport: Transport,
    base: String,
}

impl UsgsGnisConnector {
    pub fn new(transport: Transport) -> Self {
        Self {
            transport,
            base: BASE.to_string(),
        }
    }

    /// Custom base URL (e.g. a mirror of the TNM geonames FeatureServer).
    pub fn with_base(transport: Transport, base: &str) -> Self {
        Self {
            transport,
            base: base.trim_end_matches('/').to_string(),
        }
    }
}

#[async_trait]
impl crate::Connector for UsgsGnisConnector {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            name: "usgs".to_string(),
            kind: ConnectorKind::Places,
            enabled: true,
            requires_key: false,
            capabilities: vec![ConnectorCapability::SearchPlace],
            description: "USGS GNIS / The National Map Gazetteer (free, no key): USA place names → county, state, lat/long"
                .to_string(),
        }
    }

    async fn search_person(&self, _q: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError> {
        Ok(Vec::new())
    }

    async fn search_place(&self, q: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError> {
        // GNIS is USA-only: if a country was given and it isn't the US, no hits.
        if let Some(c) = q.country.as_deref() {
            let cc = c.trim().to_ascii_lowercase();
            if !cc.is_empty()
                && !["us", "usa", "united states", "u.s.", "u.s.a."].contains(&cc.as_str())
            {
                return Ok(Vec::new());
            }
        }
        let name = q.name.trim();
        if name.is_empty() {
            return Ok(Vec::new());
        }

        let escaped = name.replace('\'', "''");
        let mut where_clause = format!("UPPER(feature_name) LIKE UPPER('%{escaped}%')");
        if let Some(state) = q.region.as_deref() {
            let st = state.trim().to_ascii_uppercase();
            if st.len() == 2 {
                where_clause.push_str(&format!(" AND state_alpha = '{st}'"));
            }
        }
        let url = format!(
            "{}/0/query?where={}&outFields=feature_id,feature_name,feature_class,state_alpha,county_name,prim_lat_dec,prim_long_dec&f=json&resultRecordCount=25&orderByFields=feature_name",
            self.base,
            urlencode(&where_clause)
        );
        let body = self.transport.get_json(&url).await?;

        let mut hits = Vec::new();
        if let Some(features) = body.get("features").and_then(|f| f.as_array()) {
            for feature in features {
                let a = &feature["attributes"];
                let feature_name = a
                    .get("feature_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if feature_name.is_empty() {
                    continue;
                }
                let mut score = name_score(
                    &crate::scoring::name_tokens(name),
                    &crate::scoring::name_tokens(&feature_name),
                );
                if feature_name.eq_ignore_ascii_case(name) {
                    score = score.max(1.0);
                }
                if score < 0.3 {
                    continue;
                }
                let state = a.get("state_alpha").and_then(|v| v.as_str()).unwrap_or("");
                let county = a.get("county_name").and_then(|v| v.as_str()).unwrap_or("");
                let class = a
                    .get("feature_class")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let label = if county.is_empty() {
                    format!("{feature_name}, {state} ({class})")
                } else {
                    format!("{feature_name}, {county} County, {state} ({class})")
                };
                let id = a
                    .get("feature_id")
                    .and_then(|v| v.as_i64())
                    .map(|i| i.to_string())
                    .or_else(|| {
                        a.get("feature_id")
                            .and_then(|v| v.as_str())
                            .map(String::from)
                    })
                    .unwrap_or_default();
                hits.push(PlaceHit {
                    connector: "usgs".to_string(),
                    external_id: id.clone(),
                    label,
                    score,
                    latitude: a.get("prim_lat_dec").and_then(|v| v.as_f64()),
                    longitude: a.get("prim_long_dec").and_then(|v| v.as_f64()),
                    source_payload: feature.clone(),
                    url: if id.is_empty() {
                        None
                    } else {
                        Some(format!(
                            "https://edits.nationalmap.gov/apps/gaz-domestic/public/summary/{id}"
                        ))
                    },
                });
            }
        }

        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(25);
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
