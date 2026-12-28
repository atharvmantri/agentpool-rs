//! `agentpool-mcp`: an MCP server over stdio that lets one coding agent ask others over ACP.

#![forbid(unsafe_code)]

mod agent;
mod models;
mod pick;
mod prompts;
mod questions;
mod server;

use std::path::PathBuf;
use std::time::Duration;

use agentpool_core::services::agent::AgentProfileStore;
use anyhow::{Result, bail};
use rmcp::{ServiceExt as _, transport::stdio};

const USAGE: &str = "\
agentpool-mcp: ask other coding agents over ACP, as an MCP server on stdio

Usage: agentpool-mcp [--agents FILE] [--idle SECONDS]

  --agents FILE   agent profiles to offer (default: the agentpool-rs app's agents.json)
  --idle SECONDS  end an agent that was not used for so long (default: 600, 0: never)
  --version       print the version";

/// Without `--idle`.
const IDLE: Duration = Duration::from_secs(10 * 60);

#[tokio::main]
async fn main() -> Result<()> {
    let mut profiles = AgentProfileStore::load_default().path().to_path_buf();
    let mut idle = IDLE;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--agents" => match args.next() {
                Some(file) => profiles = PathBuf::from(file),
                None => bail!("--agents needs a file\n\n{USAGE}"),
            },
            "--idle" => {
                let seconds = args.next().and_then(|seconds| seconds.parse().ok());
                match seconds.map(Duration::try_from_secs_f64) {
                    Some(Ok(time)) => idle = time,
                    _ => bail!("--idle needs a number of seconds\n\n{USAGE}"),
                }
            }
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
    let server = server::Server::new(server::Agents::start(profiles, idle));
    let ended = server.clone().serve(stdio()).await?.waiting().await;
    server.shut_down().await;
    ended?;
    Ok(())
}
