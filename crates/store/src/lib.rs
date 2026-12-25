//! SQLite persistence: schema, migrations, workflows, execution history and FTS5 search.
//!
//! Phase 0 only proves the storage stack: bundled SQLite compiles on every platform, FTS5 is
//! available, and the connection pragmas work for both file-backed (WAL) and in-memory databases.
//! The schema and migrations land in Phase 1.

use std::path::Path;

pub use rusqlite::{Connection, Result};

/// Pragmas applied to every connection.
///
/// `journal_mode = WAL` lets readers proceed while a workflow run is being recorded. In-memory
/// databases cannot use WAL and silently stay in `memory` mode, so the same batch is safe there.
const PRAGMAS: &str = "
    PRAGMA journal_mode = WAL;
    PRAGMA synchronous = NORMAL;
    PRAGMA foreign_keys = ON;
    PRAGMA busy_timeout = 5000;
";

/// Opens (creating if needed) the database at `path` with the standard pragmas applied.
pub fn open(path: impl AsRef<Path>) -> Result<Connection> {
    configure(Connection::open(path)?)
}

/// Opens a private in-memory database with the standard pragmas applied.
pub fn open_in_memory() -> Result<Connection> {
    configure(Connection::open_in_memory()?)
}

fn configure(conn: Connection) -> Result<Connection> {
    conn.execute_batch(PRAGMAS)?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pragma_text(conn: &Connection, name: &str) -> String {
        conn.pragma_query_value(None, name, |row| row.get(0))
            .expect("pragma readable")
    }

    #[test]
    fn in_memory_database_accepts_wal_pragmas() {
        let conn = open_in_memory().expect("in-memory database opens");

        assert_eq!(pragma_text(&conn, "journal_mode"), "memory");
        let foreign_keys: i64 = conn
            .pragma_query_value(None, "foreign_keys", |row| row.get(0))
            .expect("pragma");
        assert_eq!(foreign_keys, 1);
    }

    #[test]
    fn fts5_is_available() {
        let conn = open_in_memory().expect("in-memory database opens");
        conn.execute_batch(
            "CREATE VIRTUAL TABLE docs USING fts5(title, body);
             INSERT INTO docs (title, body) VALUES ('Resize images', 'watch a folder and resize');
             INSERT INTO docs (title, body) VALUES ('Backup', 'compress and move archives');",
        )
        .expect("fts5 table is created");

        let title: String = conn
            .query_row(
                "SELECT title FROM docs WHERE docs MATCH ?1",
                ["resize"],
                |row| row.get(0),
            )
            .expect("fts5 query matches");
        assert_eq!(title, "Resize images");
    }

    #[test]
    fn file_database_uses_wal() {
        let dir = std::env::temp_dir().join(format!("das-store-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir is created");
        let path = dir.join("wal.sqlite3");

        {
            let conn = open(&path).expect("file database opens");
            assert_eq!(pragma_text(&conn, "journal_mode"), "wal");
        }

        std::fs::remove_dir_all(&dir).expect("temp dir is removed");
    }
}
