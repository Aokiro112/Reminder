//! Localhost reminder scheduler daemon and HTTP API.

use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    println!("aokiro-daemon v{} initialized", aokiro_core::version());
    Ok(())
}
