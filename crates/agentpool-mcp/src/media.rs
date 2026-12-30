//! Pictures and sound of an answer and of the tools before it: each is kept in a file. Small ones of the
//! answer also go to the client itself, while those of tools are only named: an agent can look at
//! dozens of screenshots.

use std::collections::{HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agentpool_core::persistence::state_dir;
use agentpool_core::thread::{AssistantChunk, ThreadEntry};
use anyhow::{Context as _, Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::Local;
use rmcp::model::ContentBlock;
use serde_json::{Value, json};

use crate::prompts::start_of;

/// So many bytes of one go to the client: as base64 it is a third more, and Anthropic's API takes 5 MB.
const MAX_ONE: usize = 3_500_000;
/// And so many of all in a result, as some APIs take 20 MB for a whole conversation, and the result
/// of a task stays in memory for a day.
pub const MAX_ALL: usize = 8_000_000;
/// So many are kept of what the tools have returned for a prompt, the last ones.
const OF_TOOLS: usize = 10;
/// The files are removed after this time.
const KEPT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// A picture or a sound.
#[derive(Debug, Clone)]
pub struct Medium {
    bytes: Arc<[u8]>,
    file: Result<PathBuf, String>,
    /// The title of the tool call that has returned it. Without, the agent has said it.
    from: Option<String>,
}

/// The bytes, and what a [`Medium`] is `from`.
type Unsaved = (Arc<[u8]>, Option<String>);

/// What the tools have returned for a prompt so far, the newest last.
#[derive(Default)]
pub struct OfTools {
    media: VecDeque<(Arc<[u8]>, String)>,
    /// The hashes of all, also of those that are gone.
    seen: HashSet<u64>,
}

fn hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

impl OfTools {
    /// Add what a tool call has returned as base64, if it is not there yet.
    pub fn add(&mut self, title: &str, data: &[String]) {
        for data in data {
            let Some(bytes) = BASE64.decode(data).ok().filter(|b| !b.is_empty()) else {
                continue;
            };
            if self.seen.insert(hash(&bytes)) {
                let title = start_of(&title.replace(char::is_control, " "));
                self.media.push_back((bytes.into(), title));
                if self.media.len() > OF_TOOLS {
                    self.media.pop_front();
                }
            }
        }
    }

    /// Those that the agent does not show in its `answer`, in files, and how many more there were.
    pub async fn save(mut self, answer: &[Medium]) -> (Vec<Medium>, usize) {
        for shown in answer {
            self.seen.remove(&hash(&shown.bytes));
            self.media.retain(|(bytes, _)| *bytes != shown.bytes);
        }
        let left_out = self.seen.len() - self.media.len();
        let media = self.media.into_iter();
        let media = media.map(|(bytes, title)| (bytes, Some(title))).collect();
        (save(media).await, left_out)
    }
}

/// The type and the extension that `bytes` have. What an agent says of them can be wrong, and a
/// client that passes a wrong type on to its model may get nothing but errors from then on.
fn kind(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    Some(match bytes {
        [0x89, b'P', b'N', b'G', ..] => ("image/png", "png"),
        [0xff, 0xd8, 0xff, ..] => ("image/jpeg", "jpg"),
        [b'G', b'I', b'F', b'8', ..] => ("image/gif", "gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, rest @ ..] if rest.starts_with(b"WEBP") => {
            ("image/webp", "webp")
        }
        [b'R', b'I', b'F', b'F', _, _, _, _, rest @ ..] if rest.starts_with(b"WAVE") => {
            ("audio/wav", "wav")
        }
        [b'I', b'D', b'3', ..] | [0xff, 0xfb | 0xf3 | 0xf2, ..] => ("audio/mpeg", "mp3"),
        [b'O', b'g', b'g', b'S', ..] => ("audio/ogg", "ogg"),
        [b'f', b'L', b'a', b'C', ..] => ("audio/flac", "flac"),
        [b'<', b's', b'v', b'g', ..] | [b'<', b'?', b'x', b'm', b'l', ..] => {
            ("image/svg+xml", "svg")
        }
        _ => return None,
    })
}

impl Medium {
    fn kind(&self) -> (&'static str, &'static str) {
        kind(&self.bytes).unwrap_or(("application/octet-stream", "bin"))
    }

    /// For the client itself, if the agent has said it and it can be shown there.
    fn content(&self) -> Option<ContentBlock> {
        let is_small = self.bytes.len() <= MAX_ONE;
        let (mime, _) = kind(&self.bytes).filter(|_| is_small && self.from.is_none())?;
        let data = || BASE64.encode(&self.bytes);
        if mime.starts_with("audio/") {
            Some(ContentBlock::audio(data(), mime))
        } else if mime != "image/svg+xml" {
            Some(ContentBlock::image(data(), mime))
        } else {
            None
        }
    }

    pub fn describe(&self) -> Value {
        let mut about = json!({ "type": self.kind().0, "bytes": self.bytes.len() });
        match &self.file {
            Ok(file) => about["file"] = json!(file),
            Err(error) => about["error"] = json!(error),
        }
        if let Some(from) = &self.from {
            about["from"] = json!(from);
        }
        about
    }
}

/// What the agent has said in `entries` besides text, in that order.
pub fn of(entries: &[ThreadEntry]) -> Vec<Unsaved> {
    let messages = entries.iter().filter_map(|entry| match entry {
        ThreadEntry::Assistant(message) => Some(&message.chunks),
        _ => None,
    });
    let media = messages.flatten().filter_map(|chunk| match chunk {
        AssistantChunk::Image { decoded_bytes, .. }
        | AssistantChunk::Audio { decoded_bytes, .. } => {
            Some((decoded_bytes.clone().unwrap_or_default(), None))
        }
        _ => None,
    });
    media.collect()
}

/// Write each to a file, for as long as they are [`KEPT`].
pub async fn save(media: Vec<Unsaved>) -> Vec<Medium> {
    if media.is_empty() {
        return Vec::new();
    }
    let saving = tokio::task::spawn_blocking(|| {
        tidy();
        let saved = media.into_iter().map(|(bytes, from)| Medium {
            file: write(&bytes).map_err(|error| format!("{error:#}")),
            bytes,
            from,
        });
        saved.collect()
    });
    saving.await.unwrap_or_default()
}

fn folder() -> Result<PathBuf> {
    let state = state_dir().context("there is no folder for the state")?;
    Ok(state.join("media"))
}

/// Nothing of the name comes from the agent.
fn write(bytes: &[u8]) -> Result<PathBuf> {
    if bytes.is_empty() {
        return Err(anyhow!("the agent has sent no data that can be read"));
    }
    let folder = folder()?;
    std::fs::create_dir_all(&folder)?;
    let time = Local::now().format("%y%m%d-%H%M%S%3f").to_string();
    let extension = kind(bytes).map_or("bin", |(_, extension)| extension);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut number = 1;
    loop {
        let path = folder.join(format!("{time}-{number}.{extension}"));
        match options.open(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes) {
                    let _ = std::fs::remove_file(&path);
                    return Err(error).context("could not write it to a file");
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => number += 1,
            Err(error) => return Err(error).context("could not make a file"),
        }
    }
}

/// Remove the files that are too old.
pub fn tidy() {
    if let Ok(folder) = folder() {
        tidy_in(&folder);
    }
}

fn tidy_in(folder: &Path) {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    for file in files {
        let modified = file.metadata().and_then(|about| about.modified()).ok();
        let age = modified.and_then(|modified| modified.elapsed().ok());
        if age.is_some_and(|age| age > KEPT) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// A line about each, and those that go to the client itself as long as they fit into the bytes `left`.
pub fn show(media: &[Medium], left: &mut usize) -> (String, Vec<ContentBlock>) {
    let (mut about, mut content) = (String::new(), Vec::new());
    for medium in media {
        let bytes = medium.bytes.len();
        let shown = (bytes <= *left).then(|| medium.content()).flatten();
        let size = match bytes {
            1_000_000.. => format!("{:.1} MB", bytes as f64 / 1e6),
            _ => format!("{} KB", bytes.div_ceil(1000)),
        };
        let file = match &medium.file {
            Ok(file) => file.display().to_string(),
            Err(error) => format!("not saved, {error}"),
        };
        let only = match &medium.from {
            Some(from) => format!(", from the tool call: {from}"),
            None if shown.is_some() || medium.file.is_err() => String::new(),
            None => ", only in the file".into(),
        };
        about.push_str(&format!(
            "\nmedia: {file} ({}, {size}{only})",
            medium.kind().0
        ));
        if let Some(shown) = shown {
            *left -= bytes;
            content.push(shown);
        }
    }
    (about, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_type_is_what_the_bytes_say() {
        let kinds = [
            (&b"\x89PNG\r\n"[..], Some("image/png")),
            (b"RIFF1234WEBPVP8 ", Some("image/webp")),
            (b"RIFF1234WAVEfmt ", Some("audio/wav")),
            (b"RIFF1234", None),
            (b"<svg xmlns=", Some("image/svg+xml")),
            (b"", None),
        ];
        for (bytes, mime) in kinds {
            assert_eq!(kind(bytes).map(|(mime, _)| mime), mime, "{bytes:?}");
        }
    }

    #[test]
    fn only_old_files_are_removed() {
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str, age: Duration| {
            let file = std::fs::File::create(folder.path().join(name)).unwrap();
            let time = std::time::SystemTime::now() - age;
            file.set_modified(time).unwrap();
        };
        file("old.png", KEPT + Duration::from_secs(60));
        file("new.png", KEPT - Duration::from_secs(60));
        tidy_in(folder.path());
        let left = std::fs::read_dir(folder.path()).unwrap();
        let left: Vec<_> = left.map(|file| file.unwrap().file_name()).collect();
        assert_eq!(left, ["new.png"]);
    }
}
