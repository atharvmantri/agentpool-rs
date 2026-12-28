use std::fmt;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::{Model, Scores};

/// Where OpenRouter lists its models, the fastest first: it does not tell their speed without a key,
/// but it sorts by it.
pub const URL: &str = "https://openrouter.ai/api/v1/models?sort=throughput-high-to-low";

/// It has 1 MB now.
const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Loads the scores and keeps a copy of them on disk.
#[derive(Debug, Clone)]
pub struct Client {
    url: String,
    folder: PathBuf,
    max_age: Duration,
    timeout: Duration,
}

impl Client {
    /// A client that keeps its copy in `folder`, which is made if needed.
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self {
            url: URL.to_owned(),
            folder: folder.into(),
            max_age: Duration::from_secs(24 * 60 * 60),
            timeout: Duration::from_secs(20),
        }
    }

    /// Load them from somewhere else.
    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = url.into();
        self
    }

    /// How old the copy can get before the server is asked again. One day if not set.
    pub fn with_max_age(mut self, max_age: Duration) -> Self {
        self.max_age = max_age;
        self
    }

    /// How long the server has to answer. 20 seconds if not set.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The copy if it is recent, else the scores of now. If the server can't be reached, an old
    /// copy is better than nothing: it is then [outdated](Scores::is_outdated).
    pub fn load(&self) -> Result<Scores, Error> {
        let copy = fs::read(self.copy()).ok();
        let copy = copy.and_then(|copy| serde_json::from_slice::<Vec<Model>>(&copy).ok());
        match copy.filter(|models| !models.is_empty()).map(Scores::new) {
            Some(copy) if self.is_recent() => Ok(copy),
            Some(mut copy) => Ok(self.fetch().unwrap_or_else(|_| {
                copy.outdated = true;
                copy
            })),
            None => self.fetch(),
        }
    }

    fn copy(&self) -> PathBuf {
        self.folder.join("model-benchmarks.json")
    }

    /// The server does not tell whether something has changed, so only the age counts.
    fn is_recent(&self) -> bool {
        let written = fs::metadata(self.copy()).and_then(|copy| copy.modified());
        // A time in the future is not an age.
        written.is_ok_and(|written| written.elapsed().is_ok_and(|age| age < self.max_age))
    }

    fn fetch(&self) -> Result<Scores, Error> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(self.timeout))
            .http_status_as_error(false)
            .build();
        let mut response = ureq::Agent::from(config).get(&self.url).call()?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(Error::Status(status));
        }
        let body = response.body_mut().with_config().limit(MAX_BYTES);
        let scores = Scores::from_json(&body.read_to_vec()?).map_err(Error::Json)?;
        // Without a copy it works too, only slower the next time.
        let _ = self.keep(&scores);
        Ok(scores)
    }

    /// Others can read and write the copy at any time, so it appears as a whole.
    fn keep(&self, scores: &Scores) -> io::Result<()> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        fs::create_dir_all(&self.folder)?;
        let new = format!("model-benchmarks.{}-{count}.tmp", std::process::id());
        let new = self.folder.join(new);
        let models: Vec<&Model> = scores.models().collect();
        let kept = fs::write(&new, serde_json::to_vec(&models)?)
            .and_then(|()| fs::rename(&new, self.copy()));
        if kept.is_err() {
            let _ = fs::remove_file(&new);
        }
        kept
    }
}

/// Why there are no scores.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The server can't be reached, or stopped in between.
    Http(ureq::Error),
    /// The server says no.
    Status(u16),
    /// What came is no list of models.
    Json(serde_json::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(error) => write!(f, "can't load the model scores: {error}"),
            Self::Status(status) => write!(f, "can't load the model scores: HTTP {status}"),
            Self::Json(error) => write!(f, "can't read the model scores: {error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Http(error) => Some(error),
            Self::Status(_) => None,
            Self::Json(error) => Some(error),
        }
    }
}

impl From<ureq::Error> for Error {
    fn from(error: ureq::Error) -> Self {
        Self::Http(error)
    }
}
