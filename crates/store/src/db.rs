//! The repository: every query the application runs, as blocking methods on [`Db`].
//!
//! Async callers go through [`crate::Store`], which runs these on the blocking thread pool.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use das_core::{
    ExecutionEvent, ExecutionStatus, LogEntry, LogLevel, NodeRun, NodeStatus, Workflow, cap_json,
    cap_text, now_ms,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{Result, StoreError};
use crate::migrations;
use crate::types::{
    ExecutionDetail, ExecutionQuery, ExecutionSummary, HistoryStats, RetentionPolicy,
    SearchResults, WorkflowSummary,
};

/// Settings key of the history [`RetentionPolicy`].
const RETENTION_KEY: &str = "history.retention";

/// Pragmas applied to every connection.
///
/// `journal_mode = WAL` lets readers proceed while a run is being recorded; in-memory databases
/// cannot use WAL and silently stay in `memory` mode, so the same batch is safe there.
/// `journal_size_limit` keeps the WAL file from staying large after a burst of writes.
const PRAGMAS: &str = "
    PRAGMA journal_mode = WAL;
    PRAGMA synchronous = NORMAL;
    PRAGMA foreign_keys = ON;
    PRAGMA busy_timeout = 5000;
    PRAGMA journal_size_limit = 4194304;
";

/// Default cap for a stored node output, matching the engine's default.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Cap for the text indexed per execution.
const MAX_INDEXED_BYTES: usize = 8 * 1024;

const WORKFLOW_SUMMARY: &str = "
    SELECT w.id, w.name, w.description, w.enabled, w.node_count, w.created_at, w.updated_at,
           e.started_at, e.status
    FROM workflows w
    LEFT JOIN executions e
           ON e.seq = (SELECT max(seq) FROM executions WHERE workflow_id = w.id)";

const EXECUTION_SUMMARY: &str = "
    SELECT e.id, e.workflow_id, e.workflow_name, e.trigger_kind, e.trigger_node_id, e.status,
           e.started_at, e.ended_at, e.duration_ms, e.error
    FROM executions e";

/// An open database.
pub struct Db {
    conn: Connection,
    max_output_bytes: usize,
}

fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn workflow_summary(row: &Row<'_>) -> rusqlite::Result<WorkflowSummary> {
    let status: Option<String> = row.get(8)?;
    Ok(WorkflowSummary {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        enabled: row.get(3)?,
        node_count: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
        last_run_at: row.get(7)?,
        last_run_status: status.as_deref().and_then(ExecutionStatus::parse),
    })
}

fn execution_summary(row: &Row<'_>) -> rusqlite::Result<ExecutionSummary> {
    let status: String = row.get(5)?;
    let duration: Option<i64> = row.get(8)?;
    Ok(ExecutionSummary {
        id: row.get(0)?,
        workflow_id: row.get(1)?,
        workflow_name: row.get(2)?,
        trigger_kind: row.get(3)?,
        trigger_node_id: row.get(4)?,
        status: ExecutionStatus::parse(&status).unwrap_or(ExecutionStatus::Failed),
        started_at: row.get(6)?,
        ended_at: row.get(7)?,
        duration_ms: duration.map(|d| u64::try_from(d).unwrap_or(0)),
        error: row.get(9)?,
    })
}

/// Turns free text into an FTS5 query: every word must match as a prefix. Punctuation is dropped
/// and words are quoted, so user input can never be parsed as FTS syntax.
fn fts_query(text: &str) -> Option<String> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(16)
        .map(|word| format!("\"{word}\"*"))
        .collect();
    if words.is_empty() {
        None
    } else {
        Some(words.join(" "))
    }
}

/// The searchable text of a workflow besides its name.
fn workflow_index_body(workflow: &Workflow) -> String {
    let mut body = workflow.description.clone();
    for node in &workflow.nodes {
        body.push(' ');
        body.push_str(&node.name);
        body.push(' ');
        body.push_str(&node.type_id);
    }
    cap_text(&body, MAX_INDEXED_BYTES)
}

impl Db {
    /// Opens (creating and migrating if needed) the database at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    /// Opens a private in-memory database. Used by tests.
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version == 0 {
            // Must be set before the first table exists. Lets pruning hand freed pages back to
            // the OS without a full VACUUM.
            conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")?;
        }
        conn.execute_batch(PRAGMAS)?;
        migrations::migrate(&mut conn)?;
        Ok(Self {
            conn,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        })
    }

    /// Changes the cap applied to stored node outputs.
    pub fn set_max_output_bytes(&mut self, bytes: usize) {
        self.max_output_bytes = bytes;
    }

    /// The underlying connection, for diagnostics and tests.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    // --- workflows ------------------------------------------------------------------------------

    /// Inserts or replaces a workflow, keyed by its id (which must not be empty).
    pub fn save_workflow(&mut self, workflow: &Workflow) -> Result<WorkflowSummary> {
        if workflow.id.is_empty() {
            return Err(StoreError::Invalid(
                "a workflow needs an id to be saved".into(),
            ));
        }
        if workflow.name.trim().is_empty() {
            return Err(StoreError::Invalid("a workflow needs a name".into()));
        }
        let now = now_ms();
        let definition = serde_json::to_string(workflow)?;
        let tx = self.conn.transaction()?;
        let seq: i64 = tx.query_row(
            "INSERT INTO workflows
                 (id, name, description, enabled, node_count, definition, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT (id) DO UPDATE SET
                 name = excluded.name, description = excluded.description,
                 enabled = excluded.enabled, node_count = excluded.node_count,
                 definition = excluded.definition, updated_at = excluded.updated_at
             RETURNING seq",
            params![
                workflow.id,
                workflow.name,
                workflow.description,
                workflow.enabled,
                i64::try_from(workflow.nodes.len()).unwrap_or(i64::MAX),
                definition,
                now
            ],
            |row| row.get(0),
        )?;
        tx.execute("DELETE FROM workflows_fts WHERE rowid = ?1", [seq])?;
        tx.execute(
            "INSERT INTO workflows_fts (rowid, name, body) VALUES (?1, ?2, ?3)",
            params![seq, workflow.name, workflow_index_body(workflow)],
        )?;
        tx.commit()?;
        self.workflow_summary(&workflow.id)?
            .ok_or_else(|| StoreError::Invalid("workflow vanished while saving".into()))
    }

    pub fn get_workflow(&self, id: &str) -> Result<Option<Workflow>> {
        let definition: Option<String> = self
            .conn
            .query_row(
                "SELECT definition FROM workflows WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        definition.map(|text| parse_workflow(id, &text)).transpose()
    }

    pub fn workflow_summary(&self, id: &str) -> Result<Option<WorkflowSummary>> {
        Ok(self
            .conn
            .query_row(
                &format!("{WORKFLOW_SUMMARY} WHERE w.id = ?1"),
                [id],
                workflow_summary,
            )
            .optional()?)
    }

    /// Every workflow, most recently edited first.
    pub fn list_workflows(&self) -> Result<Vec<WorkflowSummary>> {
        let mut statement = self.conn.prepare(&format!(
            "{WORKFLOW_SUMMARY} ORDER BY w.updated_at DESC, w.seq DESC"
        ))?;
        let rows = statement.query_map([], workflow_summary)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Full documents of the enabled workflows: what the trigger subsystem arms at startup.
    pub fn list_enabled_workflows(&self) -> Result<Vec<Workflow>> {
        let mut statement = self
            .conn
            .prepare("SELECT id, definition FROM workflows WHERE enabled = 1 ORDER BY seq")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut workflows = Vec::new();
        for row in rows {
            let (id, definition) = row?;
            workflows.push(parse_workflow(&id, &definition)?);
        }
        Ok(workflows)
    }

    /// Enables or disables a workflow. Returns the updated summary, or `None` if it is unknown.
    pub fn set_workflow_enabled(
        &mut self,
        id: &str,
        enabled: bool,
    ) -> Result<Option<WorkflowSummary>> {
        let Some(mut workflow) = self.get_workflow(id)? else {
            return Ok(None);
        };
        workflow.enabled = enabled;
        self.save_workflow(&workflow).map(Some)
    }

    /// Deletes a workflow together with its execution history. Returns whether it existed.
    pub fn delete_workflow(&mut self, id: &str) -> Result<bool> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM executions WHERE workflow_id = ?1", [id])?;
        let deleted = tx.execute("DELETE FROM workflows WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(deleted > 0)
    }

    // --- recording ------------------------------------------------------------------------------

    /// Records a batch of execution events in one transaction.
    ///
    /// Events of executions the database has never seen start (or that were already deleted) are
    /// ignored. `NodeStarted` is not persisted: history holds one row per node, written when the
    /// node finishes.
    pub fn apply_events(&mut self, events: &[ExecutionEvent]) -> Result<()> {
        let max_output_bytes = self.max_output_bytes;
        let tx = self.conn.transaction()?;
        let mut seqs: HashMap<String, Option<i64>> = HashMap::new();
        for event in events {
            if let ExecutionEvent::ExecutionStarted {
                execution_id,
                workflow_id,
                workflow_name,
                trigger_kind,
                trigger_node_id,
                started_at,
            } = event
            {
                tx.execute(
                    "INSERT OR IGNORE INTO executions
                         (id, workflow_id, workflow_name, trigger_kind, trigger_node_id, status,
                          started_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)",
                    params![
                        execution_id,
                        workflow_id,
                        workflow_name,
                        trigger_kind,
                        trigger_node_id,
                        started_at
                    ],
                )?;
                let seq = tx.last_insert_rowid();
                tx.execute(
                    "INSERT OR REPLACE INTO executions_fts (rowid, workflow_name, body)
                     VALUES (?1, ?2, ?3)",
                    params![seq, workflow_name, trigger_kind],
                )?;
                seqs.remove(execution_id);
                continue;
            }
            let id = event.execution_id();
            let seq = match seqs.get(id) {
                Some(seq) => *seq,
                None => {
                    let seq = tx
                        .query_row("SELECT seq FROM executions WHERE id = ?1", [id], |row| {
                            row.get(0)
                        })
                        .optional()?;
                    seqs.insert(id.to_owned(), seq);
                    seq
                }
            };
            let Some(seq) = seq else { continue };
            match event {
                ExecutionEvent::ExecutionStarted { .. } | ExecutionEvent::NodeStarted { .. } => {}
                ExecutionEvent::NodeFinished { node, .. } => {
                    record_node(&tx, seq, node, max_output_bytes)?;
                }
                ExecutionEvent::Log { entry, .. } => {
                    tx.prepare_cached(
                        "INSERT INTO logs (execution_seq, node_id, level, message, timestamp)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                    )?
                    .execute(params![
                        seq,
                        entry.node_id,
                        entry.level.as_str(),
                        entry.message,
                        entry.timestamp
                    ])?;
                }
                ExecutionEvent::ExecutionFinished {
                    status,
                    ended_at,
                    duration_ms,
                    error,
                    ..
                } => {
                    tx.execute(
                        "UPDATE executions
                         SET status = ?2, ended_at = ?3, duration_ms = ?4, error = ?5
                         WHERE seq = ?1",
                        params![seq, status.as_str(), ended_at, to_i64(*duration_ms), error],
                    )?;
                    index_execution(&tx, seq)?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Marks executions still recorded as running as failed. Call once at startup: anything
    /// "running" then was cut short by the previous process ending.
    pub fn mark_interrupted(&mut self) -> Result<u64> {
        let tx = self.conn.transaction()?;
        let seqs: Vec<i64> = {
            let mut statement =
                tx.prepare("SELECT seq FROM executions WHERE status = 'running'")?;
            let rows = statement.query_map([], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for seq in &seqs {
            tx.execute(
                "UPDATE executions
                 SET status = 'failed', ended_at = ?2,
                     error = 'Interrupted: the application closed while this was running'
                 WHERE seq = ?1",
                params![seq, now_ms()],
            )?;
            tx.execute(
                "UPDATE node_runs SET status = 'cancelled'
                 WHERE execution_seq = ?1 AND status = 'running'",
                [seq],
            )?;
            index_execution(&tx, *seq)?;
        }
        tx.commit()?;
        Ok(seqs.len() as u64)
    }

    // --- history --------------------------------------------------------------------------------

    /// A page of history, newest first.
    pub fn list_executions(&self, query: &ExecutionQuery) -> Result<Vec<ExecutionSummary>> {
        let limit = query.limit.unwrap_or(50).clamp(1, 500);
        let status = query.status.map(ExecutionStatus::as_str);
        let search = query.search.as_deref().map(str::trim).unwrap_or_default();
        let fts = fts_query(search);
        if fts.is_none() && !search.is_empty() {
            // Only punctuation: nothing can match.
            return Ok(Vec::new());
        }
        let (join, matches) = if fts.is_some() {
            (
                "JOIN executions_fts f ON f.rowid = e.seq",
                "AND executions_fts MATCH ?7",
            )
        } else {
            ("", "AND ?7 IS NULL")
        };
        let mut statement = self.conn.prepare_cached(&format!(
            "{EXECUTION_SUMMARY} {join}
             WHERE (?1 IS NULL OR e.workflow_id = ?1)
               AND (?2 IS NULL OR e.status = ?2)
               AND (?3 IS NULL OR e.seq < (SELECT seq FROM executions WHERE id = ?3))
               AND (?4 IS NULL OR e.started_at >= ?4)
               AND (?5 IS NULL OR e.started_at < ?5)
               {matches}
             ORDER BY e.seq DESC
             LIMIT ?6"
        ))?;
        let rows = statement.query_map(
            params![
                query.workflow_id,
                status,
                query.before,
                query.started_after,
                query.started_before,
                limit,
                fts
            ],
            execution_summary,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// How much history is stored.
    pub fn history_stats(&self) -> Result<HistoryStats> {
        let (count, oldest): (i64, Option<i64>) = self.conn.query_row(
            "SELECT count(*), min(started_at) FROM executions",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let pages: i64 = self
            .conn
            .pragma_query_value(None, "page_count", |row| row.get(0))?;
        let page_size: i64 = self
            .conn
            .pragma_query_value(None, "page_size", |row| row.get(0))?;
        Ok(HistoryStats {
            execution_count: u64::try_from(count).unwrap_or(0),
            oldest_started_at: oldest,
            database_bytes: u64::try_from(pages.saturating_mul(page_size)).unwrap_or(0),
        })
    }

    /// One execution with its node records and log.
    pub fn get_execution(&self, id: &str) -> Result<Option<ExecutionDetail>> {
        let found = self
            .conn
            .query_row(
                &format!("{EXECUTION_SUMMARY} WHERE e.id = ?1"),
                [id],
                execution_summary,
            )
            .optional()?;
        let Some(execution) = found else {
            return Ok(None);
        };
        let seq: i64 =
            self.conn
                .query_row("SELECT seq FROM executions WHERE id = ?1", [id], |row| {
                    row.get(0)
                })?;

        let mut statement = self.conn.prepare_cached(
            "SELECT node_id, node_type, node_name, status, started_at, ended_at, duration_ms,
                    run_count, output, error
             FROM node_runs WHERE execution_seq = ?1 ORDER BY position",
        )?;
        let rows = statement.query_map([seq], |row| {
            let status: String = row.get(3)?;
            let output: String = row.get(8)?;
            Ok(NodeRun {
                node_id: row.get(0)?,
                node_type: row.get(1)?,
                node_name: row.get(2)?,
                status: NodeStatus::parse(&status).unwrap_or(NodeStatus::Failed),
                started_at: row.get(4)?,
                ended_at: row.get(5)?,
                duration_ms: u64::try_from(row.get::<_, i64>(6)?).unwrap_or(0),
                run_count: row.get(7)?,
                output: serde_json::from_str(&output).unwrap_or(Value::Null),
                error: row.get(9)?,
            })
        })?;
        let nodes = rows.collect::<rusqlite::Result<_>>()?;

        let mut statement = self.conn.prepare_cached(
            "SELECT node_id, level, message, timestamp
             FROM logs WHERE execution_seq = ?1 ORDER BY seq",
        )?;
        let rows = statement.query_map([seq], |row| {
            let level: String = row.get(1)?;
            Ok(LogEntry {
                node_id: row.get(0)?,
                level: LogLevel::parse(&level).unwrap_or(LogLevel::Info),
                message: row.get(2)?,
                timestamp: row.get(3)?,
            })
        })?;
        let logs = rows.collect::<rusqlite::Result<_>>()?;

        Ok(Some(ExecutionDetail {
            execution,
            nodes,
            logs,
        }))
    }

    /// Deletes one execution from history. Returns whether it existed.
    pub fn delete_execution(&mut self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM executions WHERE id = ?1", [id])?
            > 0)
    }

    /// Deletes the finished executions of one workflow, or of all workflows. Returns how many.
    pub fn clear_history(&mut self, workflow_id: Option<&str>) -> Result<u64> {
        let deleted = self.conn.execute(
            "DELETE FROM executions
             WHERE status != 'running' AND (?1 IS NULL OR workflow_id = ?1)",
            [workflow_id],
        )?;
        self.reclaim(deleted)?;
        Ok(deleted as u64)
    }

    /// Applies the retention policy to the whole history. Running executions are never pruned.
    /// Returns how many executions were deleted.
    pub fn prune(&mut self, policy: &RetentionPolicy) -> Result<u64> {
        let tx = self.conn.transaction()?;
        let mut deleted = 0;
        if let Some(days) = policy.max_age_days {
            let cutoff = now_ms() - i64::from(days) * 86_400_000;
            deleted += tx.execute(
                "DELETE FROM executions WHERE status != 'running' AND started_at < ?1",
                [cutoff],
            )?;
        }
        if let Some(keep) = policy.max_per_workflow {
            deleted += tx.execute(
                "DELETE FROM executions WHERE status != 'running' AND seq IN (
                     SELECT seq FROM (
                         SELECT seq, row_number() OVER (
                             PARTITION BY workflow_id ORDER BY seq DESC
                         ) AS newest_first
                         FROM executions
                     ) WHERE newest_first > ?1
                 )",
                [keep],
            )?;
        }
        if let Some(keep) = policy.max_total {
            deleted += tx.execute(
                "DELETE FROM executions WHERE status != 'running' AND seq <= (
                     SELECT seq FROM executions ORDER BY seq DESC LIMIT 1 OFFSET ?1
                 )",
                [keep],
            )?;
        }
        tx.commit()?;
        self.reclaim(deleted)?;
        Ok(deleted as u64)
    }

    /// Keeps only the newest `keep` executions of one workflow. Cheap enough to run after every
    /// execution.
    pub fn prune_workflow(&mut self, workflow_id: &str, keep: u32) -> Result<u64> {
        let deleted = self.conn.execute(
            "DELETE FROM executions WHERE workflow_id = ?1 AND status != 'running' AND seq <= (
                 SELECT seq FROM executions WHERE workflow_id = ?1
                 ORDER BY seq DESC LIMIT 1 OFFSET ?2
             )",
            params![workflow_id, keep],
        )?;
        self.reclaim(deleted)?;
        Ok(deleted as u64)
    }

    /// Hands pages freed by a delete back to the OS.
    fn reclaim(&self, deleted: usize) -> Result<()> {
        if deleted > 0 {
            self.conn.execute_batch("PRAGMA incremental_vacuum;")?;
        }
        Ok(())
    }

    // --- settings -------------------------------------------------------------------------------

    /// The file this database lives in; `None` for an in-memory database.
    pub fn path(&self) -> Option<PathBuf> {
        self.conn
            .path()
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    }

    /// Reads one setting. `None` when it was never set.
    pub fn setting<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let text: Option<String> = self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?;
        Ok(text.map(|text| serde_json::from_str(&text)).transpose()?)
    }

    /// Stores one setting as JSON, replacing the previous value.
    pub fn set_setting<T: Serialize>(&mut self, key: &str, value: &T) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, serde_json::to_string(value)?],
        )?;
        Ok(())
    }

    /// Forgets one setting, so that it reads as its default again. Returns whether it was set.
    pub fn remove_setting(&mut self, key: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM settings WHERE key = ?1", [key])?
            > 0)
    }

    /// The history retention policy the user chose, or the default. A stored value this build
    /// cannot read (written by a newer build) also falls back to the default.
    pub fn retention_policy(&self) -> Result<RetentionPolicy> {
        match self.setting(RETENTION_KEY) {
            Ok(policy) => Ok(policy.unwrap_or_default()),
            Err(StoreError::Json(_)) => Ok(RetentionPolicy::default()),
            Err(err) => Err(err),
        }
    }

    /// Stores the history retention policy. It takes effect at the next prune.
    pub fn set_retention_policy(&mut self, policy: &RetentionPolicy) -> Result<()> {
        policy.validate().map_err(StoreError::Invalid)?;
        self.set_setting(RETENTION_KEY, policy)
    }

    // --- search ---------------------------------------------------------------------------------

    /// Full-text search over workflows (name, description, node names and types) and history
    /// (workflow name, status, trigger, errors). Every word of `text` must match as a prefix.
    pub fn search(&self, text: &str, limit: u32) -> Result<SearchResults> {
        let Some(query) = fts_query(text) else {
            return Ok(SearchResults::default());
        };
        let limit = limit.clamp(1, 200);

        let mut statement = self.conn.prepare_cached(&format!(
            "{WORKFLOW_SUMMARY}
             JOIN workflows_fts f ON f.rowid = w.seq
             WHERE workflows_fts MATCH ?1
             ORDER BY bm25(workflows_fts, 10.0, 1.0)
             LIMIT ?2"
        ))?;
        let rows = statement.query_map(params![query, limit], workflow_summary)?;
        let workflows = rows.collect::<rusqlite::Result<_>>()?;

        let mut statement = self.conn.prepare_cached(&format!(
            "{EXECUTION_SUMMARY}
             JOIN executions_fts f ON f.rowid = e.seq
             WHERE executions_fts MATCH ?1
             ORDER BY e.seq DESC
             LIMIT ?2"
        ))?;
        let rows = statement.query_map(params![query, limit], execution_summary)?;
        let executions = rows.collect::<rusqlite::Result<_>>()?;

        Ok(SearchResults {
            workflows,
            executions,
        })
    }
}

fn parse_workflow(id: &str, definition: &str) -> Result<Workflow> {
    let mut workflow = Workflow::from_json(definition).map_err(|err| {
        StoreError::Invalid(format!("stored workflow `{id}` is unreadable: {err}"))
    })?;
    workflow.id = id.to_owned();
    Ok(workflow)
}

fn record_node(
    tx: &Transaction<'_>,
    seq: i64,
    node: &NodeRun,
    max_output_bytes: usize,
) -> Result<()> {
    let output = cap_json(&node.output, max_output_bytes).to_string();
    tx.prepare_cached(
        "INSERT INTO node_runs
             (execution_seq, node_id, position, node_type, node_name, status, started_at,
              ended_at, duration_ms, run_count, output, error)
         VALUES (?1, ?2,
                 (SELECT count(*) FROM node_runs WHERE execution_seq = ?1),
                 ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT (execution_seq, node_id) DO UPDATE SET
             status = excluded.status, started_at = excluded.started_at,
             ended_at = excluded.ended_at, duration_ms = excluded.duration_ms,
             run_count = excluded.run_count, output = excluded.output, error = excluded.error",
    )?
    .execute(params![
        seq,
        node.node_id,
        node.node_type,
        node.node_name,
        node.status.as_str(),
        node.started_at,
        node.ended_at,
        to_i64(node.duration_ms),
        node.run_count,
        output,
        node.error
    ])?;
    Ok(())
}

/// Rebuilds the search entry of one execution from its rows.
fn index_execution(tx: &Transaction<'_>, seq: i64) -> Result<()> {
    let (name, mut body): (String, String) = tx.query_row(
        "SELECT workflow_name,
                status || ' ' || trigger_kind || ' ' || coalesce(error, '')
         FROM executions WHERE seq = ?1",
        [seq],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    {
        let mut statement = tx.prepare_cached(
            "SELECT node_name || ' ' || coalesce(error, '') FROM node_runs
             WHERE execution_seq = ?1 ORDER BY position",
        )?;
        let mut rows = statement.query([seq])?;
        while let Some(row) = rows.next()? {
            if body.len() >= MAX_INDEXED_BYTES {
                break;
            }
            body.push(' ');
            body.push_str(&row.get::<_, String>(0)?);
        }
    }
    tx.execute("DELETE FROM executions_fts WHERE rowid = ?1", [seq])?;
    tx.execute(
        "INSERT INTO executions_fts (rowid, workflow_name, body) VALUES (?1, ?2, ?3)",
        params![seq, name, cap_text(&body, MAX_INDEXED_BYTES)],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pragma_text(db: &Db, name: &str) -> String {
        db.conn
            .pragma_query_value(None, name, |row| row.get(0))
            .expect("pragma readable")
    }

    #[test]
    fn in_memory_database_gets_pragmas_and_schema() {
        let db = Db::open_in_memory().expect("opens");
        assert_eq!(pragma_text(&db, "journal_mode"), "memory");
        let foreign_keys: i64 = db
            .conn
            .pragma_query_value(None, "foreign_keys", |row| row.get(0))
            .expect("pragma");
        assert_eq!(foreign_keys, 1);
        let tables: i64 = db
            .conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name IN
                     ('workflows', 'executions', 'node_runs', 'logs', 'workflows_fts',
                      'executions_fts', 'settings')",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(tables, 7);
    }

    #[test]
    fn fts_query_quotes_words_and_drops_syntax() {
        assert_eq!(
            fts_query("resize im").as_deref(),
            Some("\"resize\"* \"im\"*")
        );
        assert_eq!(
            fts_query("a\" OR b* NOT (c) : -d").as_deref(),
            Some("\"a\"* \"OR\"* \"b\"* \"NOT\"* \"c\"* \"d\"*")
        );
        assert_eq!(fts_query("  \"\" -- "), None);
    }
}
