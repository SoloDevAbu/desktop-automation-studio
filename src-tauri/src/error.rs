//! The error type every command returns.

use das_core::{EngineError, ValidationIssue};
use das_store::StoreError;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// What the frontend receives when a command is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CommandError {
    pub code: ErrorCode,
    /// Human readable, safe to show to the user.
    pub message: String,
    /// The validation issues, when `code` is `validation`.
    pub issues: Vec<ValidationIssue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The workflow or execution does not exist.
    NotFound,
    /// The request is malformed, e.g. a workflow without a name.
    Invalid,
    /// The workflow cannot run; see `issues`.
    Validation,
    /// The database failed.
    Storage,
}

impl CommandError {
    pub fn not_found(what: &str, id: &str) -> Self {
        Self {
            code: ErrorCode::NotFound,
            message: format!("{what} `{id}` does not exist"),
            issues: Vec::new(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Invalid,
            message: message.into(),
            issues: Vec::new(),
        }
    }
}

impl From<StoreError> for CommandError {
    fn from(err: StoreError) -> Self {
        let code = match err {
            StoreError::Invalid(_) => ErrorCode::Invalid,
            _ => ErrorCode::Storage,
        };
        Self {
            code,
            message: err.to_string(),
            issues: Vec::new(),
        }
    }
}

impl From<EngineError> for CommandError {
    fn from(err: EngineError) -> Self {
        let message = err.to_string();
        match err {
            EngineError::Invalid(issues) => Self {
                code: ErrorCode::Validation,
                message,
                issues,
            },
            EngineError::UnknownTrigger(_) => Self::invalid(message),
        }
    }
}

pub type CommandResult<T> = Result<T, CommandError>;
