//! Wikidata connector — free, no API key, SPARQL endpoint.
//!
//! Searches humans (wdt:P31 wd:Q5) by label with an optional birth-year
//! window, and returns candidates with suggested assertions (name, birth
//! date, death date, place of birth) plus a canonical URL. Fixtures make
//! the HTTP layer testable offline.

use async_trait::async_trait;

use crate::scoring::{combine, name_score, name_tokens, year_score};
use crate::{
    ConnectorCapability, ConnectorError, ConnectorInfo, ConnectorKind, MatchHit, PersonQuery,
    PlaceHit, PlaceQuery, SuggestedAssertion, Transport,
};

const SPARQL_ENDPOINT: &str = "https://query.wikidata.org/sparql";

pub struct WikidataConnector {
    transport: Transport,
    endpoint: String,
}

impl WikidataConnector {
    pub fn new(transport: Transport) -> Self {
        Self {
            transport,
            endpoint: SPARQL_ENDPOINT.to_string(),
        }
    }

    /// Custom SPARQL endpoint (e.g. a Wikidata mirror / query service).
    pub fn with_endpoint(transport: Transport, endpoint: &str) -> Self {
        Self {
            transport,
            endpoint: endpoint.to_string(),
        }
    }

    fn sparql_for_person(q: &PersonQuery) -> String {
        let label = q.surname.replace(['\\', '"'], "");
        let year_filter = match q.year {
            Some(y) => format!(
                "AND ?dob >= \"{}-01-01\"^^xsd:dateTime && ?dob <= \"{}-12-31\"^^xsd:dateTime",
                y - 2,
                y + 2
            ),
            None => String::new(),
        };
        format!(
            r#"SELECT ?person ?personLabel ?dob ?dod ?pobLabel WHERE {{
  ?person wdt:P31 wd:Q5.
  ?person rdfs:label ?label.
  FILTER(LANG(?label) = "en")
  FILTER(CONTAINS(LCASE(?label), "{label}"))
  OPTIONAL {{ ?person wdt:P569 ?dob. }}
  OPTIONAL {{ ?person wdt:P570 ?dod. }}
  OPTIONAL {{ ?person wdt:P19 ?pob. }}
  {year_filter}
  SERVICE wikibase:label {{ bd:serviceParam wikibase:language "en". }}
}} LIMIT 25"#,
            label = label.to_lowercase(),
            year_filter = year_filter,
        )
    }
}

#[async_trait]
impl crate::Connector for WikidataConnector {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            name: "wikidata".to_string(),
            kind: ConnectorKind::Tree,
            enabled: true,
            requires_key: false,
            capabilities: vec![
                ConnectorCapability::SearchPerson,
                ConnectorCapability::SearchPlace,
            ],
            description: "Wikidata SPARQL (free, no key): person candidates with dates/places"
                .to_string(),
        }
    }

    async fn search_person(&self, q: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError> {
        if q.surname.trim().is_empty() {
            return Ok(Vec::new());
        }
        let sparql = Self::sparql_for_person(q);
        let url = format!(
            "{}?query={}&format=json",
            self.endpoint,
            urlencoding_encode(&sparql)
        );
        let body = self.transport.get_json(&url).await?;
        let bindings = body
            .pointer("/results/bindings")
            .and_then(|b| b.as_array())
            .cloned()
            .unwrap_or_default();

        let q_tokens: Vec<String> = {
            let mut t = name_tokens(&q.surname);
            t.extend(name_tokens(q.given_names.as_deref().unwrap_or("")));
            t
        };

        let mut hits = Vec::new();
        for b in bindings {
            let get = |key: &str| -> Option<String> {
                b.get(key)
                    .and_then(|v| v.get("value"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            };
            let qid = match get("person") {
                Some(u) => u.rsplit('/').next().unwrap_or("").to_string(),
                None => continue,
            };
            let label = get("personLabel").unwrap_or_default();
            let cand_tokens = name_tokens(&label);
            let dob = get("dob");
            let cand_year = dob
                .as_deref()
                .and_then(|d| d.get(0..4))
                .and_then(|y| y.parse::<i32>().ok());
            let score = combine(&[
                (0.6, name_score(&q_tokens, &cand_tokens)),
                (0.4, year_score(q.year, cand_year)),
            ]);
            if score < 0.35 {
                continue;
            }

            let mut suggested = Vec::new();
            if !label.is_empty() {
                suggested.push(SuggestedAssertion {
                    field: "name".to_string(),
                    value: serde_json::json!({"display": label}),
                    confidence: (0.45 * score).min(0.85),
                });
            }
            if let Some(d) = &dob {
                suggested.push(SuggestedAssertion {
                    field: "birth_date".to_string(),
                    value: serde_json::json!(d),
                    confidence: (0.5 * score).min(0.9),
                });
            }
            if let Some(d) = get("dod") {
                suggested.push(SuggestedAssertion {
                    field: "death_date".to_string(),
                    value: serde_json::json!(d),
                    confidence: (0.5 * score).min(0.9),
                });
            }

            hits.push(MatchHit {
                connector: "wikidata".to_string(),
                external_id: qid.clone(),
                label: label.clone(),
                score,
                source_payload: serde_json::json!({
                    "qid": qid, "label": label, "dob": dob, "dod": get("dod"),
                    "place_of_birth": get("pobLabel"),
                }),
                suggested_assertions: suggested,
                url: Some(format!("https://www.wikidata.org/wiki/{qid}")),
            });
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(25);
        Ok(hits)
    }

    async fn search_place(&self, q: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError> {
        // Wikidata place search via wbsearchentities.
        let url = format!(
            "https://www.wikidata.org/w/api.php?action=wbsearchentities&search={}&language=en&format=json&type=item&limit=10",
            urlencoding_encode(&q.name)
        );
        let body = self.transport.get_json(&url).await?;
        let mut hits = Vec::new();
        if let Some(arr) = body.get("search").and_then(|s| s.as_array()) {
            for item in arr {
                let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let label = item.get("label").and_then(|v| v.as_str()).unwrap_or("");
                let desc = item
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let score = name_score(&name_tokens(&q.name), &name_tokens(label));
                hits.push(PlaceHit {
                    connector: "wikidata".to_string(),
                    external_id: id.to_string(),
                    label: format!("{label} ({desc})"),
                    score,
                    latitude: None,
                    longitude: None,
                    source_payload: item.clone(),
                    url: Some(format!("https://www.wikidata.org/wiki/{id}")),
                });
            }
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        Ok(hits)
    }
}

fn urlencoding_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
