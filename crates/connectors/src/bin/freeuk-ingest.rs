//! Build/refresh a Free* sidecar index from bulk CSV downloads.
//!
//! Usage:
//!   rustygene-freeuk-ingest --db <index.db> --csv <file.csv> --source <freebmd|freecen|fereg> \
//!       [--csv <file2.csv> --source <...> ...]
//!
//! CSV header (order-independent): source,event,surname,given,year,district,volume,page

use std::path::PathBuf;
use std::process::ExitCode;

use rustygene_connectors::freeuk::build_index;

fn usage() -> &'static str {
    "usage: rustygene-freeuk-ingest --db <index.db> --csv <file.csv> --source <name> [--csv <f> --source <s> ...]"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut db: Option<PathBuf> = None;
    let mut csvs: Vec<(PathBuf, String)> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--db" => {
                i += 1;
                db = args.get(i).map(PathBuf::from);
            }
            "--csv" => {
                i += 1;
                let path = args.get(i).map(PathBuf::from);
                // expect a following --source
                let mut source = None;
                if args.get(i + 1).map(String::as_str) == Some("--source") {
                    source = args.get(i + 2).cloned();
                    i += 2;
                }
                match (path, source) {
                    (Some(p), Some(s)) => csvs.push((p, s)),
                    _ => {
                        eprintln!("--csv must be followed by --source <name>\n{}", usage());
                        return ExitCode::from(2);
                    }
                }
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument: {other}\n{}", usage());
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let Some(db) = db else {
        eprintln!("missing --db <index.db>\n{}", usage());
        return ExitCode::from(2);
    };
    if csvs.is_empty() {
        eprintln!(
            "nothing to ingest: pass at least one --csv/--source pair\n{}",
            usage()
        );
        return ExitCode::from(2);
    }

    let refs: Vec<(&std::path::Path, &str)> = csvs
        .iter()
        .map(|(p, s)| (p.as_path(), s.as_str()))
        .collect();
    match build_index(&db, &refs) {
        Ok(n) => {
            println!("ingested {n} rows into {}", db.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ingest failed: {e}");
            ExitCode::FAILURE
        }
    }
}
