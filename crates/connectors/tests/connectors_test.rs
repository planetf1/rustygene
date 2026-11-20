//! Offline tests for connectors: freeuk runs against a real (temp) SQLite
//! sidecar built from a CSV fixture; HTTP connectors run against recorded
//! JSON fixtures via `Transport::Fixture`.

use std::path::PathBuf;

use rustygene_connectors::familysearch::FamilySearchConnector;
use rustygene_connectors::freeuk::{build_index, FreeUkIndexConnector};
use rustygene_connectors::nominatim::NominatimConnector;
use rustygene_connectors::postcodes::PostcodesIoConnector;
use rustygene_connectors::usgs::UsgsGnisConnector;
use rustygene_connectors::wikidata::WikidataConnector;
use rustygene_connectors::wikitree::WikiTreeConnector;
use rustygene_connectors::{Connector, ConnectorRegistry, PersonQuery, PlaceQuery, Transport};

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

#[tokio::test]
async fn freeuk_sidecar_search_scores_and_suggests() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("freeuk.db");
    let csv = fixtures_dir().join("freeuk_sample.csv");
    let n = build_index(&db, &[(&csv, "freebmd")]).unwrap();
    assert_eq!(n, 4);

    let conn = FreeUkIndexConnector::new(db, Transport::Fixture(fixtures_dir())).unwrap();
    let hits = conn
        .search_person(&PersonQuery {
            given_names: Some("John Fitzgerald".to_string()),
            surname: "Kennedy".to_string(),
            year: Some(1917),
            event: Some("birth".to_string()),
            place: Some("Newton".to_string()),
        })
        .await
        .unwrap();

    assert!(!hits.is_empty(), "expected hits for Kennedy birth 1917");
    let top = &hits[0];
    assert_eq!(top.connector, "freeuk");
    assert!(top.label.contains("Kennedy"));
    assert!(
        top.score > 0.9,
        "top hit score {}, hit {:?}",
        top.score,
        top.label
    );
    assert!(top.url.is_some());
    assert!(
        top.suggested_assertions
            .iter()
            .any(|s| s.field == "birth_year"),
        "expected a birth_year suggestion: {:?}",
        top.suggested_assertions
    );
    // every suggestion is below auto-promote threshold
    assert!(top.suggested_assertions.iter().all(|s| s.confidence < 1.0));

    // a death query must not return the birth row
    let deaths = conn
        .search_person(&PersonQuery {
            surname: "Kennedy".to_string(),
            event: Some("death".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(deaths.iter().all(|h| h.source_payload["event"] == "death"));
}

#[tokio::test]
async fn wikidata_person_search_uses_fixture() {
    let transport = Transport::Fixture(fixtures_dir().join("wikidata"));
    let conn = WikidataConnector::new(transport);
    let hits = conn
        .search_person(&PersonQuery {
            surname: "Kennedy".to_string(),
            given_names: Some("John".to_string()),
            year: Some(1917),
            event: Some("birth".to_string()),
            place: None,
        })
        .await
        .unwrap();
    assert!(!hits.is_empty());
    let top = &hits[0];
    assert_eq!(top.connector, "wikidata");
    assert!(
        top.external_id.starts_with('Q'),
        "expected QID, got {}",
        top.external_id
    );
    assert!(top
        .url
        .as_deref()
        .unwrap_or("")
        .contains("wikidata.org/wiki/"));
    assert!(top
        .suggested_assertions
        .iter()
        .any(|s| s.field == "birth_date"));
}

#[tokio::test]
async fn postcodes_postcode_lookup_uses_fixture() {
    let transport = Transport::Fixture(fixtures_dir().join("postcodes-lookup"));
    let conn = PostcodesIoConnector::new(transport);
    let hits = conn
        .search_place(&PlaceQuery {
            name: String::new(),
            country: Some("GB".to_string()),
            postcode: Some("SW1A 1AA".to_string()),
            region: None,
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert!(hit.latitude.is_some() && hit.longitude.is_some());
    assert!(hit.label.contains("Westminster"));
    assert!(hit.label.contains("SW1A 1AA"));
}

#[tokio::test]
async fn postcodes_place_name_search_uses_fixture() {
    let transport = Transport::Fixture(fixtures_dir().join("postcodes-places"));
    let conn = PostcodesIoConnector::new(transport);
    let hits = conn
        .search_place(&PlaceQuery {
            name: "Westminster".to_string(),
            country: Some("GB".to_string()),
            postcode: None,
            region: None,
        })
        .await
        .unwrap();
    assert!(!hits.is_empty());
    assert_eq!(hits[0].label, "Westminster");
    assert!(hits[0].score > 0.9);
}

#[tokio::test]
async fn usgs_place_search_uses_fixture_and_filters_country() {
    let transport = Transport::Fixture(fixtures_dir().join("usgs"));
    let conn = UsgsGnisConnector::new(transport);

    let hits = conn
        .search_place(&PlaceQuery {
            name: "Brookline".to_string(),
            country: Some("US".to_string()),
            postcode: None,
            region: Some("MA".to_string()),
        })
        .await
        .unwrap();
    assert!(!hits.is_empty());
    // Exact name match scores 1.0 and sorts first.
    assert_eq!(hits[0].score, 1.0);
    assert!(hits[0].label.contains("Brookline"));
    assert!(hits[0].label.contains("MA"));
    assert!(hits[0].latitude.is_some() && hits[0].longitude.is_some());
    assert!(hits[0]
        .url
        .as_deref()
        .unwrap_or("")
        .contains("gaz-domestic"));

    // Non-US country → empty (GNIS is USA-only).
    let hits = conn
        .search_place(&PlaceQuery {
            name: "Brookline".to_string(),
            country: Some("GB".to_string()),
            postcode: None,
            region: None,
        })
        .await
        .unwrap();
    assert!(hits.is_empty());
}

#[tokio::test]
async fn familysearch_person_search_uses_fixture_and_suggests() {
    let transport = Transport::Fixture(fixtures_dir().join("familysearch"));
    let conn = FamilySearchConnector::new("fixture-key".to_string(), transport);
    let hits = conn
        .search_person(&PersonQuery {
            given_names: Some("John Fitzgerald".to_string()),
            surname: "Kennedy".to_string(),
            year: Some(1917),
            event: Some("birth".to_string()),
            place: Some("Brookline".to_string()),
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 2);
    // Best hit: exact surname+year+place → JFK, sorted first.
    let hit = &hits[0];
    assert_eq!(hit.external_id, "KWJY-Q4L");
    assert!(hit.score > 0.8);
    assert!(hit
        .url
        .as_deref()
        .unwrap_or("")
        .contains("tree/person/KWJY-Q4L"));
    let fields: Vec<&str> = hit
        .suggested_assertions
        .iter()
        .map(|s| s.field.as_str())
        .collect();
    for expected in [
        "name",
        "birth_date",
        "birth_place",
        "death_date",
        "death_place",
    ] {
        assert!(fields.contains(&expected), "missing suggestion {expected}");
    }
    assert!(hit
        .suggested_assertions
        .iter()
        .all(|s| s.confidence < 1.0 && s.confidence > 0.0));
}

#[tokio::test]
async fn familysearch_tree_fragment_uses_fixture_root_first() {
    let transport = Transport::Fixture(fixtures_dir().join("familysearch-tree"));
    let conn = FamilySearchConnector::new("fixture-key".to_string(), transport);
    let fragment = conn
        .fetch_tree_fragment("KWJY-Q4L", 2)
        .await
        .unwrap()
        .expect("fragment");
    assert_eq!(fragment.connector, "familysearch");
    assert_eq!(fragment.root, "KWJY-Q4L");
    assert_eq!(fragment.persons.len(), 3);
    // Root first, with score 1.0.
    assert_eq!(fragment.persons[0].external_id, "KWJY-Q4L");
    assert_eq!(fragment.persons[0].score, 1.0);
    assert!(fragment.persons[0]
        .suggested_assertions
        .iter()
        .any(|s| s.field == "birth_place"));
}

#[tokio::test]
async fn nominatim_place_search_uses_fixture_and_country_filter() {
    let transport = Transport::Fixture(fixtures_dir().join("nominatim"));
    let conn = NominatimConnector::new(transport);
    let hits = conn
        .search_place(&PlaceQuery {
            name: "Westminster".to_string(),
            country: Some("GB".to_string()),
            postcode: None,
            region: None,
        })
        .await
        .unwrap();
    assert!(!hits.is_empty());
    assert!(hits[0].label.contains("Westminster"));
    assert!(hits[0].latitude.is_some() && hits[0].longitude.is_some());
    assert!(hits[0]
        .url
        .as_deref()
        .unwrap_or("")
        .contains("openstreetmap.org/relation/"));
}

#[tokio::test]
async fn wikitree_person_search_uses_fixture_and_suggests() {
    let transport = Transport::Fixture(fixtures_dir().join("wikitree"));
    let conn = WikiTreeConnector::new("fixture-app".to_string(), transport);
    let hits = conn
        .search_person(&PersonQuery {
            given_names: Some("John Fitzgerald".to_string()),
            surname: "Kennedy".to_string(),
            year: Some(1917),
            event: Some("birth".to_string()),
            place: Some("Brookline".to_string()),
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 2);
    let hit = &hits[0];
    assert_eq!(hit.external_id, "Kennedy-4242");
    assert!(hit
        .url
        .as_deref()
        .unwrap_or("")
        .contains("wikitree.com/wiki/Kennedy-4242"));
    let fields: Vec<&str> = hit
        .suggested_assertions
        .iter()
        .map(|s| s.field.as_str())
        .collect();
    for expected in [
        "name",
        "birth_date",
        "birth_place",
        "death_date",
        "death_place",
    ] {
        assert!(fields.contains(&expected), "missing suggestion {expected}");
    }
}

#[test]
fn config_file_roundtrip_missing_and_permissions() {
    use rustygene_connectors::config::ConfigFile;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("nested/config.json");

    let mut file = ConfigFile::default();
    file.connectors.familysearch_key = Some("secret-key".to_string());
    file.connectors.freeuk_index = Some("/tmp/idx.db".to_string());
    file.connectors.disabled = vec!["usgs".to_string()];
    file.save(&path).unwrap();

    let loaded = ConfigFile::load(&path).unwrap();
    assert_eq!(loaded, file);

    // Missing file → default (empty) config, no error.
    let missing = ConfigFile::load(&tmp.path().join("nope.json")).unwrap();
    assert_eq!(missing, ConfigFile::default());

    // Keys on disk → owner-only permissions.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn registry_lists_connectors_and_resolves_by_name() {
    let reg = ConnectorRegistry::new(vec![
        std::sync::Arc::new(WikidataConnector::new(Transport::Fixture(fixtures_dir()))),
        std::sync::Arc::new(PostcodesIoConnector::new(
            Transport::Fixture(fixtures_dir()),
        )),
    ]);
    let infos = reg.list();
    assert_eq!(infos.len(), 2);
    assert!(reg.get("WIKIDATA").is_some(), "lookup is case-insensitive");
    assert!(reg.get("nope").is_none());
}
