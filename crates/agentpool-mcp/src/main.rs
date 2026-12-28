//! `agentpool-mcp`: an MCP server over stdio that lets one coding agent ask others over ACP.

#![forbid(unsafe_code)]

mod agent;
mod models;
mod pick;
mod questions;
mod server;

use std::path::PathBuf;

use agentpool_core::services::agent::AgentProfileStore;
use anyhow::{Result, bail};
use rmcp::{ServiceExt as _, transport::stdio};

const USAGE: &str = "\
agentpool-mcp: ask other coding agents over ACP, as an MCP server on stdio

Usage: agentpool-mcp [--agents FILE]

  --agents FILE  agent profiles to offer (default: the agentpool-rs app's agents.json)
  --version      print the version";

#[tokio::main]
async fn main() -> Result<()> {
    let mut profiles = AgentProfileStore::load_default().path().to_path_buf();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--agents" => match args.next() {
                Some(file) => profiles = PathBuf::from(file),
                None => bail!("--agents needs a file\n\n{USAGE}"),
            },
            "--version" => {
                println!("agentpool-mcp {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => bail!("unknown argument `{other}`\n\n{USAGE}"),
        }
    }
    let server = server::Server::new(server::Agents::new(profiles));
    let ended = server.clone().serve(stdio()).await?.waiting().await;
    server.shut_down().await;
    ended?;
    Ok(())
}
