//! The workflow library and application settings: built-in templates, import/export of workflow
//! files, history retention and the data folder. See `docs/IPC.md` for the contract.

pub mod commands;
pub mod templates;
pub mod transfer;

#[cfg(test)]
mod tests;
