//! Connector endpoints: list, search (fixture transport), and staging a hit.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use reqwest::StatusCode;
use rusqlite::Connection;
use rustygene_api::{start_server, AppState};
use rustygene_connectors::{ConnectorRegistry, Transport, WikidataConnector};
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
