//! Shared configuration, database, mail triage, and meeting detection primitives.

/// Returns the workspace crate banner.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
