//! Versioned schema migrations.
//!
//! `PRAGMA user_version` holds the number of migrations already applied. Each entry of
//! [`MIGRATIONS`] runs once, inside its own transaction, and is never edited after release: to
//! change the schema, append a new entry.

use rusqlite::Connection;

use crate::error::{Result, StoreError};

/// The schema, as an append-only list of migration scripts.
pub(crate) const MIGRATIONS: &[&str] = &[
    // 1: workflows, execution history and the search indexes.
    //
    // `seq` columns are integer keys used for joins, ordering and as FTS rowids; the text `id`
    // is what the rest of the application sees. The FTS tables are contentless (they store only
    // the index, not a second copy of the text) and are kept in step by the repository code plus
    // the delete triggers below.
    "
    CREATE TABLE workflows (
        seq         INTEGER PRIMARY KEY,
        id          TEXT    NOT NULL UNIQUE,
        name        TEXT    NOT NULL,
        description TEXT    NOT NULL,
        enabled     INTEGER NOT NULL,
        node_count  INTEGER NOT NULL,
        definition  TEXT    NOT NULL,
        created_at  INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL
    );

    CREATE TABLE executions (
        seq             INTEGER PRIMARY KEY,
        id              TEXT    NOT NULL UNIQUE,
        workflow_id     TEXT    NOT NULL,
        workflow_name   TEXT    NOT NULL,
        trigger_kind    TEXT    NOT NULL,
        trigger_node_id TEXT,
        status          TEXT    NOT NULL,
        started_at      INTEGER NOT NULL,
        ended_at        INTEGER,
        duration_ms     INTEGER,
        error           TEXT
    );
    CREATE INDEX executions_by_workflow ON executions (workflow_id, seq);
    CREATE INDEX executions_by_start ON executions (started_at);

    CREATE TABLE node_runs (
        execution_seq INTEGER NOT NULL REFERENCES executions (seq) ON DELETE CASCADE,
        node_id       TEXT    NOT NULL,
        position      INTEGER NOT NULL,
        node_type     TEXT    NOT NULL,
        node_name     TEXT    NOT NULL,
        status        TEXT    NOT NULL,
        started_at    INTEGER,
        ended_at      INTEGER,
        duration_ms   INTEGER NOT NULL,
        run_count     INTEGER NOT NULL,
        output        TEXT    NOT NULL,
        error         TEXT,
        PRIMARY KEY (execution_seq, node_id)
    ) WITHOUT ROWID;

    CREATE TABLE logs (
        seq           INTEGER PRIMARY KEY,
        execution_seq INTEGER NOT NULL REFERENCES executions (seq) ON DELETE CASCADE,
        node_id       TEXT,
        level         TEXT    NOT NULL,
        message       TEXT    NOT NULL,
        timestamp     INTEGER NOT NULL
    );
    CREATE INDEX logs_by_execution ON logs (execution_seq, seq);

    CREATE VIRTUAL TABLE workflows_fts USING fts5 (
        name, body,
        content = '', contentless_delete = 1,
        tokenize = 'unicode61 remove_diacritics 2', prefix = '2 3'
    );
    CREATE VIRTUAL TABLE executions_fts USING fts5 (
        workflow_name, body,
        content = '', contentless_delete = 1,
        tokenize = 'unicode61 remove_diacritics 2', prefix = '2 3'
    );
    CREATE TRIGGER workflows_fts_delete AFTER DELETE ON workflows BEGIN
        DELETE FROM workflows_fts WHERE rowid = old.seq;
    END;
    CREATE TRIGGER executions_fts_delete AFTER DELETE ON executions BEGIN
        DELETE FROM executions_fts WHERE rowid = old.seq;
    END;
    ",
    // 2: application settings, one JSON value per key.
    "
    CREATE TABLE settings (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    ) WITHOUT ROWID;
    ",
];

/// Brings the database up to the current schema. Returns the number of migrations applied.
pub(crate) fn migrate(conn: &mut Connection) -> Result<usize> {
    apply(conn, MIGRATIONS)
}

pub(crate) fn apply(conn: &mut Connection, migrations: &[&str]) -> Result<usize> {
    let current: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let supported = u32::try_from(migrations.len()).unwrap_or(u32::MAX);
    if current > supported {
        return Err(StoreError::NewerSchema {
            found: current,
            supported,
        });
    }
    let mut applied = 0;
    for (index, script) in migrations.iter().enumerate().skip(current as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(script)?;
        tx.pragma_update(
            None,
            "user_version",
            i64::try_from(index + 1).unwrap_or(i64::MAX),
        )?;
        tx.commit()?;
        applied += 1;
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(conn: &Connection) -> u32 {
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("user_version")
    }

    #[test]
    fn applies_each_migration_once() {
        let mut conn = Connection::open_in_memory().expect("opens");
        assert_eq!(migrate(&mut conn).expect("migrates"), MIGRATIONS.len());
        assert_eq!(version(&conn) as usize, MIGRATIONS.len());
        assert_eq!(migrate(&mut conn).expect("migrates again"), 0);
    }

    #[test]
    fn upgrades_step_by_step_and_keeps_data() {
        let v1 = "CREATE TABLE t (a INTEGER); INSERT INTO t VALUES (1);";
        let v2 = "ALTER TABLE t ADD COLUMN b TEXT DEFAULT 'x';";
        let mut conn = Connection::open_in_memory().expect("opens");
        assert_eq!(apply(&mut conn, &[v1]).expect("v1"), 1);
        assert_eq!(apply(&mut conn, &[v1, v2]).expect("v2"), 1);
        let (a, b): (i64, String) = conn
            .query_row("SELECT a, b FROM t", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .expect("row survives");
        assert_eq!((a, b.as_str()), (1, "x"));
        assert_eq!(version(&conn), 2);
    }

    #[test]
    fn a_version_1_database_gains_the_settings_table() {
        let mut conn = Connection::open_in_memory().expect("opens");
        apply(&mut conn, &MIGRATIONS[..1]).expect("version 1");
        conn.execute(
            "INSERT INTO workflows
                 (id, name, description, enabled, node_count, definition, created_at, updated_at)
             VALUES ('wf1', 'Kept', '', 0, 0, '{}', 1, 1)",
            [],
        )
        .expect("inserts");

        assert_eq!(migrate(&mut conn).expect("migrates"), MIGRATIONS.len() - 1);
        conn.execute("INSERT INTO settings (key, value) VALUES ('k', '1')", [])
            .expect("settings table exists");
        let name: String = conn
            .query_row("SELECT name FROM workflows WHERE id = 'wf1'", [], |row| {
                row.get(0)
            })
            .expect("workflow survives");
        assert_eq!(name, "Kept");
    }

    #[test]
    fn a_failing_migration_changes_nothing() {
        let mut conn = Connection::open_in_memory().expect("opens");
        let bad = "CREATE TABLE ok (a INTEGER); CREATE TABLE broken (;";
        assert!(apply(&mut conn, &[bad]).is_err());
        assert_eq!(version(&conn), 0);
        let tables: i64 = conn
            .query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))
            .expect("count");
        assert_eq!(tables, 0, "the transaction was rolled back");
    }

    #[test]
    fn refuses_databases_from_newer_builds() {
        let mut conn = Connection::open_in_memory().expect("opens");
        conn.pragma_update(None, "user_version", 99).expect("set");
        assert!(matches!(
            migrate(&mut conn),
            Err(StoreError::NewerSchema { found: 99, .. })
        ));
    }
}
