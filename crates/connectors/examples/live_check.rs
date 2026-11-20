//! One-off live smoke check. Run: cargo run -p rustygene-connectors --example live_check

use rustygene_connectors::nominatim::NominatimConnector;
use rustygene_connectors::postcodes::PostcodesIoConnector;
use rustygene_connectors::wikidata::WikidataConnector;
use rustygene_connectors::{Connector, ConnectorRegistry, PersonQuery, PlaceQuery, Transport};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    println!("== default registry (from_env) ==");
    for info in ConnectorRegistry::from_env().list() {
        println!(
            "- {:<14} enabled={:<5} key={:<5} caps={:?}",
            info.name, info.enabled, info.requires_key, info.capabilities
        );
    }

    let t = Transport::live();

    println!("\n== postcodes.io: UK place 'Westminster' ==");
    let pc = PostcodesIoConnector::new(t.clone());
    match pc
        .search_place(&PlaceQuery {
            name: "Westminster".to_string(),
            country: Some("GB".to_string()),
            postcode: None,
            region: None,
        })
        .await
    {
        Ok(hits) => println!(
            "{} hits; first: {:?}",
            hits.len(),
            hits.first().map(|h| &h.label)
        ),
        Err(e) => println!("ERROR: {e}"),
    }

    println!("\n== postcodes.io: UK postcode SW1A 1AA ==");
    match pc
        .search_place(&PlaceQuery {
            name: String::new(),
            country: Some("GB".to_string()),
            postcode: Some("SW1A 1AA".to_string()),
            region: None,
        })
        .await
    {
        Ok(hits) => println!(
            "{} hits; first: {:?}",
            hits.len(),
            hits.first().map(|h| &h.label)
        ),
        Err(e) => println!("ERROR: {e}"),
    }

    println!("\n== nominatim (OSM): worldwide place 'Killarney', Ireland ==");
    let nom = NominatimConnector::new(t.clone());
    match nom
        .search_place(&PlaceQuery {
            name: "Killarney".to_string(),
            country: Some("IE".to_string()),
            postcode: None,
            region: None,
        })
        .await
    {
        Ok(hits) => println!(
            "{} hits; first: {:?}",
            hits.len(),
            hits.first().map(|h| &h.label)
        ),
        Err(e) => println!("ERROR: {e}"),
    }

    println!("\n== wikidata raw SPARQL probe (fast query) ==");
    let sparql = r#"SELECT ?person ?personLabel ?dob WHERE {
  ?person wdt:P31 wd:Q5.
  ?person wdt:P734 ?fn. ?fn rdfs:label "Kennedy"@en.
  OPTIONAL { ?person wdt:P569 ?dob. }
  SERVICE wikibase:label { bd:serviceParam wikibase:language "en". }
} LIMIT 5"#;
    let url = format!(
        "https://query.wikidata.org/sparql?query={}&format=json",
        urlencoding(sparql)
    );
    match t.get_json(&url).await {
        Ok(body) => println!(
            "OK, bindings: {}",
            body.pointer("/results/bindings")
                .and_then(|b| b.as_array())
                .map(|a| a.len())
                .unwrap_or(0)
        ),
        Err(e) => println!("ERROR: {e}"),
    }

    println!("\n== wikidata connector: person 'John Kennedy' b.1917 ==");
    let wd = WikidataConnector::new(t);
    match wd
        .search_person(&PersonQuery {
            given_names: Some("John".to_string()),
            surname: "Kennedy".to_string(),
            year: Some(1917),
            event: Some("birth".to_string()),
            place: None,
        })
        .await
    {
        Ok(hits) => {
            println!("{} hits", hits.len());
            for h in hits.iter().take(3) {
                println!("  {} {} (score {:.2})", h.external_id, h.label, h.score);
            }
        }
        Err(e) => println!("ERROR: {e}"),
    }
}

fn urlencoding(s: &str) -> String {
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
