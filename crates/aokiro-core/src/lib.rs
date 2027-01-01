//! Shared configuration, database, mail triage, and meeting detection primitives.

pub mod config;
pub mod db;
pub mod mail;
pub mod meeting;
pub mod models;

/// Returns the workspace crate version.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
