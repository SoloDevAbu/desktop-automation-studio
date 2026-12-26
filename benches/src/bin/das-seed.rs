//! Writes workflow documents into an application database, through the same store code the app
//! uses (so the search index stays consistent). The measurement scripts use it to set up
//! triggers without driving the UI.
//!
//!   das-seed <database file> <workflow.json>...
//!
//! Each workflow is saved as it is in the file, including `enabled`. The database is created if
//! it does not exist. Stop the application first: it reads its workflows at startup.

use std::process::ExitCode;

use das_core::Workflow;
use das_store::Db;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(database) = args.next() else {
        eprintln!("usage: das-seed <database file> <workflow.json>...");
        return ExitCode::from(2);
    };
    let mut db = match Db::open(&database) {
        Ok(db) => db,
        Err(err) => {
            eprintln!("cannot open {database}: {err}");
            return ExitCode::FAILURE;
        }
    };
    for file in args {
        let saved = std::fs::read_to_string(&file)
            .map_err(|err| err.to_string())
            .and_then(|text| Workflow::from_json(&text).map_err(|err| err.to_string()))
            .and_then(|mut workflow| {
                if workflow.id.is_empty() {
                    workflow.id = das_core::new_id();
                }
                db.save_workflow(&workflow).map_err(|err| err.to_string())
            });
        match saved {
            Ok(summary) => println!(
                "saved {} ({}, enabled: {})",
                summary.id, summary.name, summary.enabled
            ),
            Err(err) => {
                eprintln!("{file}: {err}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}
