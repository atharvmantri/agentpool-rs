//! How clients find the shared `agentpool-mcp serve` of this user, and how both say hello.
//!
//! While the server runs, a file that only the user can read has its port and two secrets. A client
//! connects to 127.0.0.1 and sends one line with the first secret, the server answers with one line
//! that has the second. So the server serves nobody else, and a client does not talk to whatever
//! has the port of a server that is gone. From then on the connection is MCP as on stdio: one
//! JSON-RPC message per line.

use std::io::{BufRead as _, BufReader, Error, ErrorKind, Read as _, Result, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::persistence::{state_dir, write_json_pretty_atomic};
use crate::services::workspace_mcp::{constant_time_eq, random_token};

/// The app and `agentpool-mcp` have the same version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// No line of the greeting is longer.
pub const MAX_HELLO: u64 = 64 * 1024;

const CONNECT_LIMIT: Duration = Duration::from_millis(500);
/// For the server's part of the greeting.
const WELCOME_LIMIT: Duration = Duration::from_secs(2);
const ANSWER_LIMIT: Duration = Duration::from_secs(5);

/// A running server, as its file describes it.
#[derive(Clone, Serialize, Deserialize)]
pub struct SharedServer {
    pub port: u16,
    pub version: String,
    pub pid: u32,
    /// The profile file whose agents it offers.
    pub agents: PathBuf,
    /// What the server wants to hear.
    token: String,
    /// What it answers.
    proof: String,
}

/// What a client says first.
#[derive(Serialize, Deserialize)]
pub struct Hello {
    token: String,
    /// Only the same version is served.
    pub version: String,
    /// The client's folder.
    pub cwd: Option<PathBuf>,
    /// End the server.
    #[serde(default)]
    pub stop: bool,
}

#[derive(Serialize, Deserialize)]
struct Welcome {
    proof: String,
    version: String,
}

/// What a server is doing, for all its clients.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Overview {
    /// Oldest first.
    pub prompts: Vec<RunningPrompt>,
    /// The agents that have a process.
    pub agents: Vec<RunningAgent>,
    /// Oldest first, also those that ended in the last day.
    #[serde(default)]
    pub scripts: Vec<Script>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RunningPrompt {
    /// The ID of its profile.
    pub agent: String,
    /// `None` until it is open.
    pub session: Option<String>,
    pub client: Option<String>,
    pub cwd: PathBuf,
    pub seconds: u64,
    /// The agent has asked the client's user something.
    #[serde(default)]
    pub waits_for_answer: bool,
    /// Its first words.
    pub prompt: String,
    /// The script that has asked it.
    pub script: Option<String>,
}

/// A program of the tool `run_script`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Script {
    pub id: String,
    pub state: ScriptState,
    pub client: Option<String>,
    pub cwd: Option<PathBuf>,
    pub since: DateTime<Local>,
    pub ended: Option<DateTime<Local>>,
    /// Its first words.
    pub code: String,
    #[serde(default)]
    pub waits_for: Vec<String>,
    /// Of its agents, which nobody has answered yet.
    #[serde(default)]
    pub open_questions: Vec<String>,
    /// The last line of its log.
    pub last_log: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScriptState {
    Running,
    Finished,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RunningAgent {
    pub id: String,
    /// `None` while it is used.
    pub idle_seconds: Option<u64>,
}

impl SharedServer {
    /// This process as the server of the profile file `agents`.
    pub fn new(port: u16, agents: &Path) -> Result<Self> {
        Ok(Self {
            port,
            version: VERSION.to_owned(),
            pid: std::process::id(),
            agents: full_path(agents),
            token: random_token()?,
            proof: random_token()?,
        })
    }

    /// The file for the server of the profile file `agents`.
    pub fn file(agents: &Path) -> Result<PathBuf> {
        let folder = state_dir().ok_or_else(|| Error::other("there is no folder for the state"))?;
        let agents = full_path(agents);
        // FNV-1a, as it has to be the same in the app and in the server.
        let bytes = agents.as_os_str().as_encoded_bytes();
        let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
        Ok(folder.join(format!("shared-server-{hash:016x}.json")))
    }

    /// What the file says. The server can be gone all the same.
    pub fn find(agents: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(Self::file(agents).ok()?).ok()?;
        let server: Self = serde_json::from_str(&text).ok()?;
        (server.agents == full_path(agents)).then_some(server)
    }

    pub fn write(&self) -> anyhow::Result<()> {
        write_json_pretty_atomic(&Self::file(&self.agents)?, self)
    }

    pub fn is_same_version(&self) -> bool {
        self.version == VERSION
    }

    /// The server's side: a client's first line, if it knows the token.
    pub fn admit(&self, line: &[u8]) -> Option<Hello> {
        let hello: Hello = serde_json::from_slice(line).ok()?;
        constant_time_eq(hello.token.as_bytes(), self.token.as_bytes()).then_some(hello)
    }

    /// The server's answer to that.
    pub fn welcome(&self) -> Result<String> {
        let welcome = Welcome {
            proof: self.proof.clone(),
            version: self.version.clone(),
        };
        Ok(serde_json::to_string(&welcome)? + "\n")
    }

    /// The client's side: a connection for MCP. An error, soon, if the server is gone or has another
    /// version.
    pub fn connect(&self) -> Result<TcpStream> {
        if !self.is_same_version() {
            return Err(Error::other("another version"));
        }
        let (stream, version) = self.greet(false)?;
        if version != VERSION {
            return Err(Error::other("another version"));
        }
        Ok(stream)
    }

    /// Whether the server runs, of whichever version.
    pub fn is_there(&self) -> bool {
        self.greet(false).is_ok()
    }

    /// Have the server end, with its agents. Also one of another version.
    pub fn stop(&self) -> Result<()> {
        self.greet(true).map(drop)
    }

    /// What the server is doing.
    pub fn overview(&self) -> Result<Overview> {
        Ok(serde_json::from_str(
            &self.call("running_prompts", json!({}))?,
        )?)
    }

    /// Cancel a prompt, whoever asked it.
    pub fn cancel(&self, agent: &str, session: &str) -> Result<()> {
        let prompt = json!({ "agent": agent, "session": session });
        self.call("cancel_prompt", prompt).map(drop)
    }

    /// Cancel a script, and with it its prompts.
    pub fn cancel_script(&self, script: &str) -> Result<()> {
        self.call("cancel_prompt", json!({ "script": script }))
            .map(drop)
    }

    /// Call one of the server's MCP tools and return the text it answers.
    fn call(&self, tool: &str, arguments: Value) -> Result<String> {
        let mut stream = self.connect()?;
        // This version of MCP needs no `initialize`.
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments, "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "agentpool-rs", "version": VERSION },
                "io.modelcontextprotocol/clientCapabilities": {},
            } },
        });
        stream.set_read_timeout(Some(ANSWER_LIMIT))?;
        stream.write_all(format!("{request}\n").as_bytes())?;
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer)?;
        let answer: Value = serde_json::from_str(&answer)?;
        let result = &answer["result"];
        match result["content"][0]["text"].as_str() {
            Some(text) if result["isError"] != true => Ok(text.to_owned()),
            Some(error) => Err(Error::other(error)),
            None => Err(Error::other(format!("unexpected answer: {answer}"))),
        }
    }

    /// The connection and the version of the server.
    fn greet(&self, stop: bool) -> Result<(TcpStream, String)> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let mut stream = TcpStream::connect_timeout(&address, CONNECT_LIMIT)?;
        let _ = stream.set_nodelay(true);
        let hello = Hello {
            token: self.token.clone(),
            version: VERSION.to_owned(),
            cwd: std::env::current_dir().ok(),
            stop,
        };
        let deadline = Instant::now() + WELCOME_LIMIT;
        stream.set_write_timeout(Some(WELCOME_LIMIT))?;
        stream.write_all((serde_json::to_string(&hello)? + "\n").as_bytes())?;
        // Byte by byte: what comes after the line is MCP.
        let mut line = Vec::new();
        let mut byte = [0];
        while !line.ends_with(b"\n") {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || line.len() as u64 > MAX_HELLO {
                return Err(ErrorKind::TimedOut.into());
            }
            stream.set_read_timeout(Some(left))?;
            stream.read_exact(&mut byte)?;
            line.push(byte[0]);
        }
        let welcome: Welcome = serde_json::from_slice(&line)?;
        if !constant_time_eq(welcome.proof.as_bytes(), self.proof.as_bytes()) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        stream.set_read_timeout(None)?;
        stream.set_write_timeout(None)?;
        Ok((stream, welcome.version))
    }
}

/// The same for all ways to name a file, and before and after it or its folders are made.
fn full_path(file: &Path) -> PathBuf {
    let path = std::path::absolute(file).unwrap_or_else(|_| file.to_owned());
    for there in path.ancestors() {
        if let (Ok(full), Ok(rest)) = (std::fs::canonicalize(there), path.strip_prefix(there)) {
            // Joining nothing would add a slash.
            return if there == path { full } else { full.join(rest) };
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_stays_the_same_when_its_folders_are_made() {
        let folder = std::env::temp_dir().join(format!("agentpool-path-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("real")).unwrap();
        let base = folder.join(if cfg!(unix) { "link" } else { "real" });
        #[cfg(unix)]
        std::os::unix::fs::symlink(folder.join("real"), &base).unwrap();
        let file = base.join("config/app/agents.json");
        let before = full_path(&file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{}").unwrap();
        assert_eq!(before, full_path(&file));
        assert_eq!(before, std::fs::canonicalize(&file).unwrap());
        let _ = std::fs::remove_dir_all(folder);
    }
}
