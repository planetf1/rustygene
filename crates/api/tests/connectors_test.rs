//! Connector endpoints: list, search (fixture transport), and staging a hit.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use reqwest::StatusCode;
use rusqlite::Connection;
use rustygene_api::{start_server, AppState};
use rustygene_connectors::{
    async_trait, Connector, ConnectorCapability, ConnectorInfo, ConnectorKind, ConnectorRegistry,
    MatchHit, PersonQuery, PlaceHit, PlaceQuery, Transport, TreeFragment, WikidataConnector,
};
use rustygene_storage::run_migrations;
use rustygene_storage::sqlite_impl::SqliteBackend;
use serde_json::{json, Value};

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../connectors/tests/fixtures/wikidata")
}

async fn spawn_connector_server() -> (rustygene_api::ServerHandle, reqwest::Client, String) {
    let mut conn = Connection::open_in_memory().expect("open in-memory sqlite");
    run_migrations(&mut conn).expect("migrations");
    let backend = Arc::new(SqliteBackend::new(conn));
    let registry = ConnectorRegistry::new(vec![Arc::new(WikidataConnector::new(
        Transport::Fixture(fixture_dir()),
    ))]);
    let state = AppState::with_default_cors_sqlite(backend, 0)
        .expect("app state")
        .with_connectors(registry);
    let server = start_server(state, 0).await.expect("start server");
    let client = reqwest::Client::new();
    let base = format!("http://{}", server.local_addr);
    (server, client, base)
}

#[tokio::test]
async fn connectors_list_search_and_stage() {
    let (_server, client, base) = spawn_connector_server().await;

    // 1. List connectors: wikidata present and enabled.
    let list: Value = client
        .get(format!("{base}/api/v1/connectors"))
        .send()
        .await
        .expect("list connectors")
        .json()
        .await
        .expect("list body");
    let connectors = list["connectors"].as_array().expect("connectors array");
    let wikidata = connectors
        .iter()
        .find(|c| c["name"] == "wikidata")
        .expect("wikidata listed");
    assert_eq!(wikidata["enabled"], true);

    // 2. Person search against the fixture SPARQL response.
    let search: Value = client
        .post(format!("{base}/api/v1/connectors/wikidata/search"))
        .json(&json!({
            "entity_type": "person",
            "given_names": "John",
            "surname": "Kennedy",
            "year": 1917,
            "event": "birth"
        }))
        .send()
        .await
        .expect("search request")
        .json()
        .await
        .expect("search body");
    assert_eq!(search["entity_type"], "person");
    let hits = search["hits"].as_array().expect("hits array");
    assert!(!hits.is_empty(), "fixture should return hits");
    let hit = &hits[0];
    assert_eq!(hit["external_id"], "Q61");
    assert!(
        hit["suggested_assertions"]
            .as_array()
            .expect("suggestions")
            .iter()
            .any(|s| s["field"] == "birth_date"),
        "hit should suggest birth_date"
    );

    // 3. Create a person to stage against.
    let created: Value = client
        .post(format!("{base}/api/v1/persons"))
        .json(&json!({
            "given_names": ["John"],
            "surnames": [{"value": "Kennedy", "origin_type": "patrilineal", "connector": null}],
            "name_type": "birth",
            "gender": "male"
        }))
        .send()
        .await
        .expect("create person")
        .json()
        .await
        .expect("person body");
    assert!(created["id"].as_str().is_some());
    let person_id = created["id"].as_str().unwrap().to_string();

    // 4. Stage the hit: every suggestion becomes a staging proposal.
    let stage_resp = client
        .post(format!("{base}/api/v1/connectors/wikidata/stage"))
        .json(&json!({
            "entity_id": person_id,
            "entity_type": "person",
            "hit": hit
        }))
        .send()
        .await
        .expect("stage request");
    assert_eq!(stage_resp.status(), StatusCode::CREATED);
    let staged: Value = stage_resp.json().await.expect("stage body");
    let staged_fields: Vec<&str> = staged["staged"]
        .as_array()
        .expect("staged array")
        .iter()
        .filter_map(|s| s["field"].as_str())
        .collect();
    assert!(staged_fields.contains(&"birth_date"));
    assert!(staged_fields.contains(&"name"));

    // 5. The proposals are visible in the staging queue with connector provenance.
    let proposals: Value = client
        .get(format!(
            "{base}/api/v1/staging?entity_id={person_id}&entity_type=person"
        ))
        .send()
        .await
        .expect("staging list")
        .json()
        .await
        .expect("staging body");
    let proposals = proposals.as_array().expect("proposals array");
    assert_eq!(proposals.len(), staged_fields.len());
    for p in proposals {
        assert_eq!(p["entity_id"], json!(person_id));
        assert_eq!(p["status"], "pending");
        assert_eq!(
            p["source"].as_str().unwrap_or(""),
            "connector:wikidata",
            "staged proposal must carry connector provenance"
        );
    }
}

/// Minimal tree-link-only connector for exercising POST /connectors/{name}/link.
struct StubTreeConnector;

#[async_trait]
impl Connector for StubTreeConnector {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            name: "stubtree".to_string(),
            kind: ConnectorKind::Tree,
            enabled: true,
            requires_key: false,
            capabilities: vec![ConnectorCapability::TreeLink],
            description: "stub tree connector".to_string(),
        }
    }
    async fn search_person(
        &self,
        _q: &PersonQuery,
    ) -> Result<Vec<MatchHit>, rustygene_connectors::ConnectorError> {
        Ok(Vec::new())
    }
    async fn search_place(
        &self,
        _q: &PlaceQuery,
    ) -> Result<Vec<PlaceHit>, rustygene_connectors::ConnectorError> {
        Ok(Vec::new())
    }
    async fn fetch_tree_fragment(
        &self,
        external_id: &str,
        _generations: u8,
    ) -> Result<Option<TreeFragment>, rustygene_connectors::ConnectorError> {
        Ok(Some(TreeFragment {
            connector: "stubtree".to_string(),
            root: external_id.to_string(),
            persons: vec![MatchHit {
                connector: "stubtree".to_string(),
                external_id: external_id.to_string(),
                label: "Stub Person".to_string(),
                score: 1.0,
                source_payload: json!({}),
                suggested_assertions: vec![rustygene_connectors::SuggestedAssertion {
                    field: "name".to_string(),
                    value: json!({"display": "Stub Person"}),
                    confidence: 0.8,
                }],
                url: Some(format!("https://example.com/{external_id}")),
            }],
            source_payload: json!({}),
        }))
    }
}

async fn spawn_stub_tree_server() -> (rustygene_api::ServerHandle, reqwest::Client, String) {
    let mut conn = Connection::open_in_memory().expect("open in-memory sqlite");
    run_migrations(&mut conn).expect("migrations");
    let backend = Arc::new(SqliteBackend::new(conn));
    let registry = ConnectorRegistry::new(vec![Arc::new(StubTreeConnector)]);
    let state = AppState::with_default_cors_sqlite(backend, 0)
        .expect("app state")
        .with_connectors(registry);
    let server = start_server(state, 0).await.expect("start server");
    let client = reqwest::Client::new();
    let base = format!("http://{}", server.local_addr);
    (server, client, base)
}

#[tokio::test]
async fn connectors_link_fetches_fragment_and_stages_external_ref() {
    let (_server, client, base) = spawn_stub_tree_server().await;

    // Create a person to link.
    let created: Value = client
        .post(format!("{base}/api/v1/persons"))
        .json(&json!({
            "given_names": ["John"],
            "surnames": [{"value": "Kennedy", "origin_type": "patrilineal", "connector": null}],
            "name_type": "birth",
            "gender": "male"
        }))
        .send()
        .await
        .expect("create person")
        .json()
        .await
        .expect("person body");
    let person_id = created["id"].as_str().unwrap().to_string();

    let resp = client
        .post(format!("{base}/api/v1/connectors/stubtree/link"))
        .json(&json!({
            "entity_id": person_id,
            "entity_type": "person",
            "external_id": "KWJY-Q4L",
            "generations": 2
        }))
        .send()
        .await
        .expect("link request");
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("link body");
    assert_eq!(body["fragment"]["root"], "KWJY-Q4L");
    assert_eq!(body["fragment"]["persons"][0]["external_id"], "KWJY-Q4L");
    assert_eq!(body["linked"]["field"], "external_ref");

    // The link landed in the staging queue with connector provenance.
    let proposals: Value = client
        .get(format!(
            "{base}/api/v1/staging?entity_id={person_id}&entity_type=person"
        ))
        .send()
        .await
        .expect("staging list")
        .json()
        .await
        .expect("staging body");
    let proposals = proposals.as_array().expect("proposals array");
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0]["proposed_field"], "external_ref");
    assert_eq!(proposals[0]["source"], "connector:stubtree");
    assert_eq!(proposals[0]["proposed_value"]["external_id"], "KWJY-Q4L");
}

#[tokio::test]
async fn connectors_import_stages_new_entity_proposals_and_accept_creates_person() {
    let (_server, client, base) = spawn_stub_tree_server().await;

    let resp = client
        .post(format!("{base}/api/v1/connectors/stubtree/import"))
        .json(&json!({"external_id": "KWJY-Q4L", "generations": 2}))
        .send()
        .await
        .expect("import request");
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body: Value = resp.json().await.expect("import body");
    assert_eq!(body["root"], "KWJY-Q4L");
    let imported = body["imported"].as_array().expect("imported array");
    assert_eq!(imported.len(), 1);
    let proposal_id = imported[0]["proposal_id"].as_str().unwrap().to_string();

    // The staging queue shows it as a new_entity proposal from the connector.
    let proposals: Value = client
        .get(format!(
            "{base}/api/v1/staging?entity_type=person&status=pending"
        ))
        .send()
        .await
        .expect("staging list")
        .json()
        .await
        .expect("staging body");
    let proposals = proposals.as_array().expect("proposals array");
    let proposal = proposals
        .iter()
        .find(|p| p["id"] == json!(proposal_id))
        .expect("proposal listed");
    assert_eq!(proposal["proposal_kind"], "new_entity");
    assert_eq!(proposal["source"], "connector:stubtree");
    let proposed_person_id = proposal["entity_id"].as_str().unwrap().to_string();

    // The person does not exist yet.
    let before = client
        .get(format!("{base}/api/v1/persons/{proposed_person_id}"))
        .send()
        .await
        .expect("get person before accept");
    assert_eq!(before.status(), StatusCode::NOT_FOUND);

    // Approve → the person is created.
    let approve = client
        .post(format!("{base}/api/v1/staging/{proposal_id}/approve"))
        .json(&json!({"reviewer": "tester"}))
        .send()
        .await
        .expect("approve request");
    assert_eq!(approve.status(), StatusCode::OK);

    let after = client
        .get(format!("{base}/api/v1/persons/{proposed_person_id}"))
        .send()
        .await
        .expect("get person after accept");
    assert_eq!(after.status(), StatusCode::OK);
    let person: Value = after.json().await.expect("person body");
    let name = &person["names"][0];
    let given = &name["given_names"];
    let given_str = given.as_str().map(String::from).unwrap_or_else(|| {
        given
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
    });
    assert_eq!(given_str, "Stub");
    assert_eq!(name["surnames"][0]["value"], "Person");
}

#[tokio::test]
async fn connectors_link_rejects_search_only_connector() {
    let (_server, client, base) = spawn_connector_server().await;
    let resp = client
        .post(format!("{base}/api/v1/connectors/wikidata/link"))
        .json(&json!({"external_id": "Q61"}))
        .send()
        .await
        .expect("request");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn connectors_config_roundtrip_rebuilds_registry() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = tmp.path().join("config.json");

    let mut conn = Connection::open_in_memory().expect("open in-memory sqlite");
    run_migrations(&mut conn).expect("migrations");
    let backend = Arc::new(SqliteBackend::new(conn));
    let state = AppState::with_default_cors_sqlite(backend, 0)
        .expect("app state")
        .with_connectors(ConnectorRegistry::empty())
        .with_config_path(config_path.clone());
    let server = start_server(state, 0).await.expect("start server");
    let client = reqwest::Client::new();
    let base = format!("http://{}", server.local_addr);

    // Initially: no key configured anywhere (env not set in tests).
    let cfg: Value = client
        .get(format!("{base}/api/v1/connectors/config"))
        .send()
        .await
        .expect("get config")
        .json()
        .await
        .expect("config body");
    assert_eq!(cfg["familysearch_key_set"], false);
    assert_eq!(cfg["familysearch_key_source"], "none");

    // Set a key via PUT → file written, registry rebuilt with familysearch on.
    let resp = client
        .put(format!("{base}/api/v1/connectors/config"))
        .json(&json!({"familysearch_key": "test-key-123"}))
        .send()
        .await
        .expect("put config");
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("put body");
    assert_eq!(body["familysearch_key_set"], true);
    assert_eq!(body["familysearch_key_source"], "file");
    assert!(body["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "familysearch" && c["enabled"] == true));

    // The key never appears in API responses.
    let raw = serde_json::to_string(&body).unwrap();
    assert!(!raw.contains("test-key-123"));
    // And it is on disk, with owner-only permissions.
    let on_disk = std::fs::read_to_string(&config_path).expect("config file exists");
    assert!(on_disk.contains("test-key-123"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&config_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "config file must be owner-only");
    }

    // Clearing the key returns familysearch to the disabled placeholder.
    let resp = client
        .put(format!("{base}/api/v1/connectors/config"))
        .json(&json!({"familysearch_key": null}))
        .send()
        .await
        .expect("put clear");
    let body: Value = resp.json().await.expect("clear body");
    assert_eq!(body["familysearch_key_set"], false);
    assert!(body["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "familysearch" && c["enabled"] == false));
}

#[tokio::test]
async fn connectors_search_rejects_unknown_connector_and_bad_input() {
    let (_server, client, base) = spawn_connector_server().await;

    let resp = client
        .post(format!("{base}/api/v1/connectors/nope/search"))
        .json(&json!({"entity_type": "person", "surname": "Kennedy"}))
        .send()
        .await
        .expect("request");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let resp = client
        .post(format!("{base}/api/v1/connectors/wikidata/search"))
        .json(&json!({"entity_type": "person"}))
        .send()
        .await
        .expect("request");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let resp = client
        .post(format!("{base}/api/v1/connectors/wikidata/search"))
        .json(&json!({"entity_type": "dragon", "surname": "Kennedy"}))
        .send()
        .await
        .expect("request");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}
