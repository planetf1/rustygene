//! Free* (FreeBMD / FreeCEN / FreeREG) self-hosted sidecar index connector.
//!
//! Free UK Genealogy publishes bulk CSV downloads with no API, so the
//! connector runs against a local SQLite sidecar that you populate once with
//! the `rustygene-freeuk-ingest` CLI (see src/bin/freeuk-ingest.rs).
//! Path comes from `RUSTYGENE_CONNECTOR_FREEUK_INDEX`.
//!
//! Sidecar schema (created by [`ensure_schema`]):
//! ```sql
//! CREATE TABLE records(
//!   source TEXT,        -- 'freebmd' | 'freecen' | 'fereg'
//!   event  TEXT,        -- 'birth' | 'death' | 'marriage' | 'census' | ...
//!   surname TEXT, given TEXT, year INTEGER,
//!   district TEXT, volume TEXT, page TEXT
//! );
//! ```

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use rusqlite::Connection;

use crate::scoring::{combine, name_score, name_tokens, year_score};
use crate::{
    ConnectorCapability, ConnectorError, ConnectorInfo, ConnectorKind, MatchHit, PersonQuery,
    PlaceHit, PlaceQuery, SuggestedAssertion, Transport,
};

pub struct FreeUkIndexConnector {
    db_path: PathBuf,
}

/// A registered-but-disabled placeholder so `GET /connectors` can show why.
pub struct DisabledFreeUk {
    reason: String,
}

impl DisabledFreeUk {
    pub fn new(reason: String) -> Self {
        Self { reason }
    }
}

#[async_trait]
impl crate::Connector for DisabledFreeUk {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            name: "freeuk".to_string(),
            kind: ConnectorKind::Records,
            enabled: false,
            requires_key: false,
            capabilities: vec![],
            description: format!(
                "FreeBMD/FreeCEN/FreeREG sidecar index — disabled: {}",
                self.reason
            ),
        }
    }
    async fn search_person(&self, _q: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError> {
        Err(ConnectorError::Disabled(self.reason.clone()))
    }
    async fn search_place(&self, _q: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError> {
        Err(ConnectorError::Disabled(self.reason.clone()))
    }
}

/// Create the sidecar schema if missing.
pub fn ensure_schema(conn: &Connection) -> Result<(), ConnectorError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS records(
            source TEXT NOT NULL,
            event  TEXT NOT NULL,
            surname TEXT NOT NULL,
            given  TEXT NOT NULL DEFAULT '',
            year   INTEGER,
            district TEXT NOT NULL DEFAULT '',
            volume TEXT NOT NULL DEFAULT '',
            page   TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS idx_records_surname ON records(surname);
        CREATE INDEX IF NOT EXISTS idx_records_year ON records(year);
        CREATE INDEX IF NOT EXISTS idx_records_event ON records(event);",
    )
    .map_err(|e| ConnectorError::Backend(format!("ensure_schema: {e}")))?;
    Ok(())
}

/// Ingest one Free* bulk CSV. Expected header (order-independent):
/// source,event,surname,given,year,district,volume,page
pub fn ingest_freeuk_csv(
    conn: &mut Connection,
    path: &Path,
    default_source: &str,
) -> Result<usize, ConnectorError> {
    ensure_schema(conn)?;
    let mut rdr = csv_reader(path)?;
    let headers = rdr
        .headers()
        .map_err(|e| ConnectorError::Backend(e.to_string()))?
        .clone();
    let col = |name: &str| headers.iter().position(|h| h == name);
    let (c_src, c_ev, c_sn, c_gv, c_yr, c_di, c_vo, c_pg) = (
        col("source"),
        col("event"),
        col("surname"),
        col("given"),
        col("year"),
        col("district"),
        col("volume"),
        col("page"),
    );
    let mut count = 0;
    let tx = conn
        .transaction()
        .map_err(|e| ConnectorError::Backend(e.to_string()))?;
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO records(source,event,surname,given,year,district,volume,page)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            )
            .map_err(|e| ConnectorError::Backend(e.to_string()))?;
        for rec in rdr.records() {
            let rec = rec.map_err(|e| ConnectorError::Backend(e.to_string()))?;
            let get = |idx: Option<usize>| {
                idx.and_then(|i| rec.get(i))
                    .unwrap_or("")
                    .trim()
                    .to_string()
            };
            let year = get(c_yr).parse::<i64>().ok().map(|y| y as i32);
            let source = if get(c_src).is_empty() {
                default_source.to_string()
            } else {
                get(c_src)
            };
            stmt.execute(rusqlite::params![
                source,
                get(c_ev),
                get(c_sn),
                get(c_gv),
                year,
                get(c_di),
                get(c_vo),
                get(c_pg),
            ])
            .map_err(|e| ConnectorError::Backend(e.to_string()))?;
            count += 1;
        }
    }
    tx.commit()
        .map_err(|e| ConnectorError::Backend(e.to_string()))?;
    Ok(count)
}

fn csv_reader(path: &Path) -> Result<csv::Reader<std::fs::File>, ConnectorError> {
    csv::ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_path(path)
        .map_err(|e| ConnectorError::Backend(format!("open {}: {e}", path.display())))
}

impl FreeUkIndexConnector {
    pub fn new(db_path: PathBuf, _transport: Transport) -> Result<Self, ConnectorError> {
        if !db_path.exists() {
            return Err(ConnectorError::Config(format!(
                "index file not found: {}",
                db_path.display()
            )));
        }
        Ok(Self { db_path })
    }

    fn open(&self) -> Result<Connection, ConnectorError> {
        Connection::open(&self.db_path)
            .map_err(|e| ConnectorError::Backend(format!("open sidecar: {e}")))
    }
}

#[async_trait]
impl crate::Connector for FreeUkIndexConnector {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            name: "freeuk".to_string(),
            kind: ConnectorKind::Records,
            enabled: true,
            requires_key: false,
            capabilities: vec![ConnectorCapability::SearchPerson],
            description: format!(
                "Self-hosted FreeBMD/FreeCEN/FreeREG index at {}",
                self.db_path.display()
            ),
        }
    }

    async fn search_person(&self, q: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError> {
        let surname = q.surname.trim().to_lowercase();
        if surname.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.open()?;
        let event = q.event.as_deref().unwrap_or("birth");
        // soundex prefilter in SQL is not available; fetch by surname prefix
        // then score in Rust.
        let mut stmt = conn
            .prepare(
                "SELECT source,event,surname,given,year,district,volume,page
                 FROM records
                 WHERE event = ?1 AND lower(surname) LIKE ?2
                 ORDER BY year LIMIT 200",
            )
            .map_err(|e| ConnectorError::Backend(e.to_string()))?;
        let prefix = format!("{surname}%");
        let rows = stmt
            .query_map(rusqlite::params![event, prefix], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<i32>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })
            .map_err(|e| ConnectorError::Backend(e.to_string()))?;

        let q_given = q.given_names.as_deref().unwrap_or("");
        let q_tokens = {
            let mut t = name_tokens(&q.surname);
            t.extend(name_tokens(q_given));
            t
        };

        let mut hits = Vec::new();
        for row in rows {
            let (source, event, sn, given, year, district, volume, page) =
                row.map_err(|e| ConnectorError::Backend(e.to_string()))?;
            let cand_tokens = {
                let mut t = name_tokens(&sn);
                t.extend(name_tokens(&given));
                t
            };
            let score = combine(&[
                (0.55, name_score(&q_tokens, &cand_tokens)),
                (0.30, year_score(q.year, year)),
                (
                    0.15,
                    if q.place.as_deref().is_some_and(|p| {
                        !p.is_empty() && district.to_lowercase().contains(&p.to_lowercase())
                    }) {
                        1.0
                    } else if q.place.is_some() {
                        0.2
                    } else {
                        0.5
                    },
                ),
            ]);
            if score < 0.35 {
                continue;
            }
            let label = format!("{given} {sn} — {event} {year:?} ({district})");
            let payload = serde_json::json!({
                "source": source, "event": event, "surname": sn, "given": given,
                "year": year, "district": district, "volume": volume, "page": page,
            });
            let mut suggested = Vec::new();
            if !given.is_empty() || !sn.is_empty() {
                suggested.push(SuggestedAssertion {
                    field: "name".to_string(),
                    value: serde_json::json!({"given_names": given, "surnames": [{"value": sn}]}),
                    confidence: (0.5 * score).min(0.9),
                });
            }
            if let Some(y) = year {
                suggested.push(SuggestedAssertion {
                    field: format!("{event}_year"),
                    value: serde_json::json!(y),
                    confidence: (0.5 * score).min(0.9),
                });
            }
            hits.push(MatchHit {
                connector: "freeuk".to_string(),
                external_id: format!("{source}:{volume}:{page}:{sn}:{year:?}"),
                label,
                score,
                source_payload: payload,
                suggested_assertions: suggested,
                url: Some(format!(
                    "https://www.freebmd.org.uk/ (volume {volume}, page {page})"
                )),
            });
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(25);
        Ok(hits)
    }

    async fn search_place(&self, _q: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError> {
        // The Free* sidecar has no gazetteer in v1; districts are searchable
        // via person search's place hint.
        Ok(Vec::new())
    }
}

/// Helper used by tests and a future CLI: build a sidecar DB from CSVs.
pub fn build_index(db_path: &Path, csvs: &[(&Path, &str)]) -> Result<usize, ConnectorError> {
    let mut conn = Connection::open(db_path)
        .map_err(|e| ConnectorError::Backend(format!("open {}: {e}", db_path.display())))?;
    let mut total = 0;
    for (path, source) in csvs {
        total += ingest_freeuk_csv(&mut conn, path, source)?;
    }
    Ok(total)
}
