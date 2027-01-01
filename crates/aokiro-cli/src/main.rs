//! `aokiro-update` morning briefing and interactive reminder CLI.

use anyhow::Result;
use clap::Parser;

#[derive(Debug, Parser)]
#[command(name = "aokiro-update", version, about = "Morning briefing, mail triage, WhatsApp digest, and localhost reminders")]
struct Cli {}

#[tokio::main]
async fn main() -> Result<()> {
    let _cli = Cli::parse();
    println!("aokiro-update v{} scaffold ready", aokiro_core::version());
    Ok(())
}
