//! # External data connectors (search/match layer)
//!
//! Connectors are the read-only bridge between rustygene and external
//! genealogy data sources (record indexes, collaborative trees, gazetteers,
//! archive catalogues). They never write to the tree directly: every hit can
//! be turned into *suggested assertions* that land in the staging queue with
//! full provenance (`connector:<name>`), where a human reviews and promotes
//! them.
//!
//! Design rules (see docs/CONNECTORS.md):
//! - deterministic first: scoring is transparent and testable;
//! - LLM augmentation is an optional later phase and also only ever writes
//!   to staging, never to the tree;
//! - HTTP connectors are tested against recorded fixtures (`Transport`),
//!   so the test suite runs offline;
//! - credentials come from `RUSTYGENE_CONNECTOR_*` env vars, never code.

pub mod config;
pub mod familysearch;
pub mod freeuk;
pub mod nominatim;
pub mod postcodes;
pub mod scoring;
pub mod usgs;
pub mod wikidata;
pub mod wikitree;

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

// Connectors produce/consume core domain types (EntityId, CitationRef, ...)
// when hits are staged; re-export so API code can stay in one namespace.
// async_trait is re-exported so downstream crates can implement Connector.
pub use async_trait::async_trait;
pub use rustygene_core;

pub use familysearch::FamilySearchConnector;
pub use freeuk::FreeUkIndexConnector;
pub use nominatim::NominatimConnector;
pub use postcodes::PostcodesIoConnector;
pub use usgs::UsgsGnisConnector;
pub use wikidata::WikidataConnector;
pub use wikitree::WikiTreeConnector;

/// What kind of data a connector serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorKind {
    /// Civil/census/parish record indexes (FreeBMD, FreeCEN, FreeREG, ...).
    Records,
    /// Collaborative family trees (WikiTree, Wikidata, ...).
    Tree,
    /// Gazetteers / geocoding (postcodes.io, GeoNames, ...).
    Places,
    /// Archive catalogues (TNA Discovery, NARA, ...).
    Catalogue,
}

/// Person search input. `surname` is required; everything else narrows.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersonQuery {
    pub given_names: Option<String>,
    pub surname: String,
    /// Birth year (or event year when `event` is set).
    pub year: Option<i32>,
    /// Which event the year refers to, e.g. "birth", "death", "marriage".
    pub event: Option<String>,
    /// Free-text place hint (district, county, town).
    pub place: Option<String>,
}

/// Place search input.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlaceQuery {
    pub name: String,
    pub country: Option<String>,
    pub postcode: Option<String>,
    /// Sub-country hint: US state code ("MA"), UK county, etc.
    #[serde(default)]
    pub region: Option<String>,
}

/// One suggested assertion derived from a hit. Staged via the staging queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuggestedAssertion {
    pub field: String,
    pub value: serde_json::Value,
    /// Connector-assigned confidence, always < 1.0 — never auto-promoted.
    pub confidence: f64,
}

/// A single match candidate returned by a connector.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchHit {
    pub connector: String,
    pub external_id: String,
    pub label: String,
    /// 0.0–1.0 deterministic score.
    pub score: f64,
    /// Raw source payload for display/debugging.
    pub source_payload: serde_json::Value,
    pub suggested_assertions: Vec<SuggestedAssertion>,
    /// Canonical URL of the record/profile, if any.
    pub url: Option<String>,
}

/// A place candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaceHit {
    pub connector: String,
    pub external_id: String,
    pub label: String,
    pub score: f64,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub source_payload: serde_json::Value,
    pub url: Option<String>,
}

/// What a connector can do. Connectors come in two roles:
/// **search** (record/place search → staging proposals) and **tree link**
/// (fetch an external tree fragment to link/import).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectorCapability {
    SearchPerson,
    SearchPlace,
    /// Fetch a person's external tree fragment (ancestors/relatives).
    TreeLink,
}

/// Public description of a registered connector.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectorInfo {
    pub name: String,
    pub kind: ConnectorKind,
    pub enabled: bool,
    pub requires_key: bool,
    pub capabilities: Vec<ConnectorCapability>,
    pub description: String,
}

/// A tree fragment fetched from an external source (tree link/import role).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TreeFragment {
    pub connector: String,
    /// External id of the root person of the fragment.
    pub root: String,
    /// Persons in the fragment (root first), each with suggested assertions.
    pub persons: Vec<MatchHit>,
    /// Raw upstream payload for display/debugging.
    pub source_payload: serde_json::Value,
}

#[derive(Debug)]
pub enum ConnectorError {
    Disabled(String),
    Http(String),
    /// Connector misconfigured (missing key/path).
    Config(String),
    /// Authentication with the external service failed.
    Auth(String),
    Backend(String),
}

impl std::fmt::Display for ConnectorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled(m) => write!(f, "connector disabled: {m}"),
            Self::Http(m) => write!(f, "http error: {m}"),
            Self::Config(m) => write!(f, "connector config error: {m}"),
            Self::Auth(m) => write!(f, "auth error: {m}"),
            Self::Backend(m) => write!(f, "backend error: {m}"),
        }
    }
}

impl std::error::Error for ConnectorError {}

/// How HTTP connectors fetch: live network or recorded fixtures (offline tests).
#[derive(Clone)]
pub enum Transport {
    Live(reqwest::Client),
    /// Directory of `<sha-ish>.json` fixtures; file name = sanitized URL.
    Fixture(PathBuf),
}

impl Transport {
    pub fn live() -> Self {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .user_agent(concat!("rustygene/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self::Live(client)
    }

    /// GET a URL and parse JSON. In Fixture mode the body is read from
    /// `<dir>/<sanitized-url>.json`.
    pub async fn get_json(&self, url: &str) -> Result<serde_json::Value, ConnectorError> {
        self.get_json_headers(url, &[]).await
    }

    /// GET with extra headers (e.g. `Authorization: Bearer …`). In Fixture
    /// mode headers are ignored and the fixture file is used as-is.
    pub async fn get_json_headers(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<serde_json::Value, ConnectorError> {
        match self {
            Self::Live(client) => {
                let mut req = client.get(url);
                for (k, v) in headers {
                    req = req.header(*k, *v);
                }
                let resp = req
                    .send()
                    .await
                    .map_err(|e| ConnectorError::Http(format!("GET {url}: {e}")))?;
                Self::read_json(resp, url).await
            }
            Self::Fixture(_) => self.fixture_body(url),
        }
    }

    /// POST `application/x-www-form-urlencoded` (OAuth client-credentials
    /// style) and parse JSON. In Fixture mode a canned token response is
    /// returned so keyed connectors stay offline-testable.
    pub async fn post_form_json(
        &self,
        url: &str,
        form: &[(String, String)],
        basic_auth: Option<(&str, &str)>,
    ) -> Result<serde_json::Value, ConnectorError> {
        match self {
            Self::Live(client) => {
                let mut req = client.post(url).form(form);
                if let Some((u, p)) = basic_auth {
                    req = req.basic_auth(u, Some(p));
                }
                let resp = req
                    .send()
                    .await
                    .map_err(|e| ConnectorError::Http(format!("POST {url}: {e}")))?;
                Self::read_json(resp, url).await
            }
            Self::Fixture(_) => Ok(serde_json::json!({
                "access_token": "fixture-access-token",
                "token_type": "Bearer",
                "expires_in": 86400
            })),
        }
    }

    async fn read_json(
        resp: reqwest::Response,
        url: &str,
    ) -> Result<serde_json::Value, ConnectorError> {
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| ConnectorError::Http(format!("GET {url}: {e}")))?;
        if !status.is_success() {
            return Err(ConnectorError::Http(format!(
                "GET {url}: HTTP {status}: {}",
                &body[..body.len().min(200)]
            )));
        }
        serde_json::from_str(&body)
            .map_err(|e| ConnectorError::Http(format!("GET {url}: bad json: {e}")))
    }

    fn fixture_body(&self, url: &str) -> Result<serde_json::Value, ConnectorError> {
        let Self::Fixture(dir) = self else {
            unreachable!("fixture_body only called in Fixture mode");
        };
        let name = sanitize_filename(url);
        let path = dir.join(format!("{name}.json"));
        // Fallback: a single __default__.json serves any URL in that dir
        // (one fixture per connector per test dir).
        let path = if path.exists() {
            path
        } else {
            let fallback = dir.join("__default__.json");
            if fallback.exists() {
                fallback
            } else {
                path
            }
        };
        let body = std::fs::read_to_string(&path).map_err(|e| {
            ConnectorError::Http(format!("fixture missing for {url} ({path:?}): {e}"))
        })?;
        serde_json::from_str(&body)
            .map_err(|e| ConnectorError::Http(format!("fixture {path:?}: bad json: {e}")))
    }
}

fn sanitize_filename(url: &str) -> String {
    let mut out: String = url
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.len() > 180 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut h = DefaultHasher::new();
        url.hash(&mut h);
        out = format!("{}_{:x}", &out[..160], h.finish());
    }
    out
}

/// A connector: read-only access to one external source. Search-role methods
/// return match candidates; the tree-role method fetches a linkable fragment.
/// All results are staged for human review — connectors never write directly.
#[async_trait]
pub trait Connector: Send + Sync {
    fn info(&self) -> ConnectorInfo;
    async fn search_person(&self, query: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError>;
    async fn search_place(&self, query: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError>;
    /// Tree link/import role: fetch the external tree fragment rooted at
    /// `external_id` (up to `generations` deep). Default: not supported.
    async fn fetch_tree_fragment(
        &self,
        _external_id: &str,
        _generations: u8,
    ) -> Result<Option<TreeFragment>, ConnectorError> {
        Ok(None)
    }
}

/// Registry of available connectors, built from env config.
pub struct ConnectorRegistry {
    connectors: Vec<Arc<dyn Connector>>,
}

impl ConnectorRegistry {
    pub fn empty() -> Self {
        Self {
            connectors: Vec::new(),
        }
    }

    pub fn new(connectors: Vec<Arc<dyn Connector>>) -> Self {
        Self { connectors }
    }

    /// Build the default registry from `RUSTYGENE_CONNECTOR_*` env vars with
    /// live HTTP. Connectors whose required config is missing are registered
    /// but report `enabled: false`.
    /// Build from environment **and** the config file
    /// (`~/.rustygene/config.json`, override `RUSTYGENE_CONFIG`); env vars win.
    pub fn from_env() -> Self {
        Self::from_env_with_file(&config::ConfigFile::default_path(), Transport::live())
    }

    /// Like [`from_env`], but reading the config file from an explicit path
    /// (used by the API when the file is edited at runtime, and by tests).
    pub fn from_env_with_file(path: &std::path::Path, transport: Transport) -> Self {
        let file = config::ConfigFile::load(path).unwrap_or_default();
        let cfg = file.connectors;
        let familysearch_key = std::env::var("RUSTYGENE_CONNECTOR_FAMILYSEARCH_KEY")
            .ok()
            .filter(|k| !k.trim().is_empty())
            .or(cfg.familysearch_key);
        let freeuk_index = std::env::var("RUSTYGENE_CONNECTOR_FREEUK_INDEX")
            .ok()
            .filter(|p| !p.trim().is_empty())
            .or(cfg.freeuk_index);
        let wikitree_app_id = std::env::var("RUSTYGENE_CONNECTOR_WIKITREE_APP_ID")
            .ok()
            .filter(|k| !k.trim().is_empty())
            .or(cfg.wikitree_app_id);
        let disabled = match std::env::var("RUSTYGENE_CONNECTORS_DISABLED") {
            Ok(v) => v
                .split(',')
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            Err(_) => cfg.disabled,
        };
        Self::build(
            transport,
            familysearch_key,
            wikitree_app_id,
            freeuk_index,
            disabled,
        )
    }

    /// Env-only build (used by tests, which must not read the real config file).
    pub fn from_env_with_transport(transport: Transport) -> Self {
        let familysearch_key = std::env::var("RUSTYGENE_CONNECTOR_FAMILYSEARCH_KEY")
            .ok()
            .filter(|k| !k.trim().is_empty());
        let freeuk_index = std::env::var("RUSTYGENE_CONNECTOR_FREEUK_INDEX")
            .ok()
            .filter(|p| !p.trim().is_empty());
        let wikitree_app_id = std::env::var("RUSTYGENE_CONNECTOR_WIKITREE_APP_ID")
            .ok()
            .filter(|k| !k.trim().is_empty());
        let disabled = std::env::var("RUSTYGENE_CONNECTORS_DISABLED")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        Self::build(
            transport,
            familysearch_key,
            wikitree_app_id,
            freeuk_index,
            disabled,
        )
    }

    /// Build from an explicit config (used by `from_env` after merging the
    /// config file, and by the API when the config file is edited at runtime).
    pub fn from_config_with_transport(cfg: &config::ConnectorConfig, transport: Transport) -> Self {
        Self::build(
            transport,
            cfg.familysearch_key.clone(),
            cfg.wikitree_app_id.clone(),
            cfg.freeuk_index.clone(),
            cfg.disabled.clone(),
        )
    }

    fn build(
        transport: Transport,
        familysearch_key: Option<String>,
        wikitree_app_id: Option<String>,
        freeuk_index: Option<String>,
        disabled: Vec<String>,
    ) -> Self {
        let mut connectors: Vec<Arc<dyn Connector>> = Vec::new();

        // Free* (FreeBMD/FreeCEN/FreeREG) self-hosted sidecar index.
        if let Some(path) = freeuk_index {
            match FreeUkIndexConnector::new(PathBuf::from(&path), transport.clone()) {
                Ok(c) => connectors.push(Arc::new(c)),
                Err(e) => {
                    tracing::warn!("freeuk connector disabled: {e}");
                    connectors.push(Arc::new(freeuk::DisabledFreeUk::new(e.to_string())));
                }
            }
        }

        // Wikidata SPARQL — no key required.
        connectors.push(Arc::new(WikidataConnector::new(transport.clone())));

        // postcodes.io — no key required (UK postcodes).
        connectors.push(Arc::new(PostcodesIoConnector::new(transport.clone())));

        // USGS GNIS — no key required (USA place names).
        connectors.push(Arc::new(UsgsGnisConnector::new(transport.clone())));

        // OSM Nominatim — no key required, worldwide places (1 req/s policy).
        connectors.push(Arc::new(NominatimConnector::new(transport.clone())));

        // FamilySearch tree search — free API key from developers.familysearch.org.
        match familysearch_key {
            Some(key) => connectors.push(Arc::new(FamilySearchConnector::new(
                key.trim().to_string(),
                transport.clone(),
            ))),
            None => connectors.push(Arc::new(familysearch::DisabledFamilySearch::new(
                "set a FamilySearch API key in Settings (or RUSTYGENE_CONNECTOR_FAMILYSEARCH_KEY) — free key from developers.familysearch.org"
                    .to_string(),
            ))),
        }

        // WikiTree person search — free appId (read-only API), no secret.
        match wikitree_app_id {
            Some(app_id) => connectors.push(Arc::new(WikiTreeConnector::new(
                app_id.trim().to_string(),
                transport.clone(),
            ))),
            None => connectors.push(Arc::new(wikitree::DisabledWikiTree::new(
                "set a WikiTree appId in Settings (or RUSTYGENE_CONNECTOR_WIKITREE_APP_ID) — free registration at wikitree.com, read-only API needs no secret"
                    .to_string(),
            ))),
        }

        // Optional keyed connectors can be added here as they are built
        // (e.g. RUSTYGENE_CONNECTOR_TNA_KEY for TNA Discovery).

        connectors.retain(|c| !disabled.contains(&c.info().name.to_lowercase()));
        Self { connectors }
    }

    pub fn list(&self) -> Vec<ConnectorInfo> {
        self.connectors.iter().map(|c| c.info()).collect()
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Connector>> {
        let needle = name.to_lowercase();
        self.connectors
            .iter()
            .find(|c| c.info().name.to_lowercase() == needle)
            .cloned()
    }
}

impl Default for ConnectorRegistry {
    fn default() -> Self {
        Self::empty()
    }
}
