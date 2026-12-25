//! The store's error type.

use std::fmt;

/// Anything that can go wrong while reading or writing the database.
#[derive(Debug)]
pub enum StoreError {
    /// SQLite reported an error.
    Sqlite(rusqlite::Error),
    /// A stored JSON document could not be read or written.
    Json(serde_json::Error),
    /// The database was written by a newer build of the application.
    NewerSchema { found: u32, supported: u32 },
    /// The request itself is wrong (the message says how), e.g. saving a workflow without an id.
    Invalid(String),
    /// The background task running the query died.
    Task(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(err) => write!(f, "database error: {err}"),
            Self::Json(err) => write!(f, "stored data is not valid JSON: {err}"),
            Self::NewerSchema { found, supported } => write!(
                f,
                "the database uses schema version {found}, this build supports up to {supported}"
            ),
            Self::Invalid(message) => f.write_str(message),
            Self::Task(message) => write!(f, "database task failed: {message}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(err) => Some(err),
            Self::Json(err) => Some(err),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;
