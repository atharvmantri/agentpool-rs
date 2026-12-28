//! Shell commands that end with everything they have started.

use std::path::Path;
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use smol::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use smol::process::{Child, Stdio};

/// How long output is still read once the shell has ended: a process it left in the background
/// keeps the pipes open.
const OUTPUT_GRACE: Duration = Duration::from_secs(1);

/// What came of a command.
pub(crate) struct Ran {
    /// `None` if it was killed because it took too long.
    pub(crate) status: Option<ExitStatus>,
    pub(crate) stdout: Captured,
    pub(crate) stderr: Captured,
}

/// Run `command` in `cwd` with `input` as its stdin, for at most `timeout`, and keep the first
/// `keep` bytes of each stream. Dropping the future kills it.
pub(crate) async fn run(
    command: &str,
    cwd: &Path,
    input: Option<Vec<u8>>,
    timeout: Duration,
    keep: usize,
) -> std::io::Result<Ran> {
    let stdin = match input {
        Some(_) => Stdio::piped(),
        None => Stdio::null(),
    };
    let mut shell = Shell::spawn(command, cwd, stdin)?;
    let (stdout, stderr) = (Captured::new(keep), Captured::new(keep));
    let mut reading = smol::spawn(futures_util::future::join(
        capture(shell.child.stdout.take(), stdout.clone()),
        capture(shell.child.stderr.take(), stderr.clone()),
    ));
    let writing = shell
        .child
        .stdin
        .take()
        .zip(input)
        .map(|(mut stdin, input)| {
            smol::spawn(async move {
                // A command need not read it.
                let _ = stdin.write_all(&input).await;
            })
        });

    let status = smol::future::or(async { Some(shell.wait().await) }, async {
        smol::Timer::after(timeout).await;
        None
    })
    .await;
    // After a timeout this kills the command.
    drop(shell);
    drop(writing);
    let read_all = smol::future::or(
        async {
            (&mut reading).await;
            true
        },
        async {
            smol::Timer::after(OUTPUT_GRACE).await;
            false
        },
    )
    .await;
    if status.is_some() && !read_all {
        // Keep emptying the pipes: closing them would break the background process.
        reading.detach();
    }
    Ok(Ran {
        status: status.transpose()?,
        stdout,
        stderr,
    })
}

/// The start of one stream of a command, as far as it has arrived.
#[derive(Clone)]
pub(crate) struct Captured {
    keep: usize,
    /// What is kept, and how much there was.
    state: Arc<Mutex<(Vec<u8>, usize)>>,
}

impl Captured {
    fn new(keep: usize) -> Self {
        Self {
            keep,
            state: Arc::default(),
        }
    }

    fn add(&self, bytes: &[u8]) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let room = self.keep.saturating_sub(state.0.len());
        state.0.extend_from_slice(&bytes[..bytes.len().min(room)]);
        state.1 += bytes.len();
    }

    pub(crate) fn text(&self) -> String {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&state.0).into_owned()
    }

    pub(crate) fn truncated(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.1 > state.0.len()
    }
}

async fn capture(stream: Option<impl AsyncRead + Unpin>, captured: Captured) {
    let Some(mut stream) = stream else {
        return;
    };
    let mut buffer = [0; 8192];
    while let Ok(count @ 1..) = stream.read(&mut buffer).await {
        captured.add(&buffer[..count]);
    }
}

/// A running shell (`sh -c`, `cmd /C` on Windows). Dropping it before it has ended (timeout,
/// cancelled call) kills it with everything it started: on Unix it leads its own process group.
struct Shell {
    child: Child,
    ended: bool,
}

impl Shell {
    fn spawn(command: &str, cwd: &Path, stdin: Stdio) -> std::io::Result<Self> {
        #[cfg(windows)]
        let mut shell = {
            use std::os::windows::process::CommandExt as _;
            let mut shell = Command::new("cmd");
            // With `/S` only the outer quotes are taken off, and the command is as it was written.
            shell.args(["/S", "/C"]).raw_arg(format!("\"{command}\""));
            shell
        };
        #[cfg(not(windows))]
        let mut shell = {
            let mut shell = Command::new("sh");
            shell.arg("-c").arg(command);
            shell
        };
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut shell, 0);
        shell.current_dir(cwd);
        let child = smol::process::Command::from(shell)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        Ok(Self {
            child,
            ended: false,
        })
    }

    async fn wait(&mut self) -> std::io::Result<ExitStatus> {
        let status = self.child.status().await;
        self.ended = true;
        status
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // Once the shell has been waited for, its process id may belong to something else.
        if self.ended {
            return;
        }
        #[cfg(unix)]
        if let Some(group) = rustix::process::Pid::from_raw(self.child.id().cast_signed()) {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        // It finds the children by their parent, so the shell must not be killed before.
        #[cfg(windows)]
        if Command::new("taskkill")
            .args(["/T", "/F", "/PID", &self.child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
        {
            return;
        }
        let _ = self.child.kill();
    }
}
