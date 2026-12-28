use std::fmt;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::Catalog;

/// Where the catalog is.
pub const URL: &str = "https://models.dev/api.json";

/// It has 8 MB now.
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Loads the catalog and keeps a copy of it on disk.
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

    /// Load it from somewhere else.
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

    /// The copy if it is recent, else the catalog of now. It is only sent if it has changed.
    /// If the server can't be reached, an old copy is better than nothing: it is then
    /// [outdated](Catalog::is_outdated).
    pub fn load(&self) -> Result<Catalog, Error> {
        let Some((etag, mut copy)) = self.read() else {
            return self.fetch(None)?.ok_or(Error::Status(304));
        };
        if self.is_recent() {
            return Ok(copy);
        }
        match self.fetch(Some(&etag)) {
            Ok(Some(catalog)) => return Ok(catalog),
            Ok(None) => {}
            Err(_) => copy.outdated = true,
        }
        Ok(copy)
    }

    /// The copy: the server's name for this version (its ETag) in the first line, then the JSON.
    /// In one file, so that they always belong together.
    fn copy(&self) -> PathBuf {
        self.folder.join("models-dev.txt")
    }

    fn read(&self) -> Option<(String, Catalog)> {
        let copy = fs::read(self.copy()).ok()?;
        let end = copy.iter().position(|byte| *byte == b'\n')?;
        let etag = std::str::from_utf8(&copy[..end]).ok()?;
        let catalog = Catalog::from_json(&copy[end..]).ok()?;
        Some((etag.to_owned(), catalog))
    }

    fn is_recent(&self) -> bool {
        let written = fs::metadata(self.copy()).and_then(|copy| copy.modified());
        // A time in the future is not an age.
        written.is_ok_and(|written| written.elapsed().is_ok_and(|age| age < self.max_age))
    }

    /// `None` if the server still has the version `etag`.
    fn fetch(&self, etag: Option<&str>) -> Result<Option<Catalog>, Error> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(self.timeout))
            .http_status_as_error(false)
            .build();
        let mut request = ureq::Agent::from(config).get(&self.url);
        if let Some(etag) = etag.filter(|etag| !etag.is_empty()) {
            request = request.header("If-None-Match", etag);
        }
        let mut response = request.call()?;
        match response.status().as_u16() {
            200 => {}
            304 => {
                let copy = fs::File::options().append(true).open(self.copy());
                let _ = copy.and_then(|copy| copy.set_modified(SystemTime::now()));
                return Ok(None);
            }
            status => return Err(Error::Status(status)),
        }
        let etag = response.headers().get("etag");
        let etag = etag.and_then(|etag| etag.to_str().ok()).unwrap_or_default();
        let mut copy = format!("{etag}\n").into_bytes();
        let start = copy.len();
        let body = response.body_mut().with_config().limit(MAX_BYTES);
        copy.extend(body.read_to_vec()?);
        let catalog = Catalog::from_json(&copy[start..]).map_err(Error::Json)?;
        // Without a copy it works too, only slower the next time.
        let _ = self.keep(&copy);
        Ok(Some(catalog))
    }

    /// Others can read and write the copy at any time, so it appears as a whole.
    fn keep(&self, copy: &[u8]) -> io::Result<()> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        fs::create_dir_all(&self.folder)?;
        let new = format!("models-dev.{}-{count}.tmp", std::process::id());
        let new = self.folder.join(new);
        let kept = fs::write(&new, copy).and_then(|()| fs::rename(&new, self.copy()));
        if kept.is_err() {
            let _ = fs::remove_file(&new);
        }
        kept
    }
}

/// Why there is no catalog.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The server can't be reached, or stopped in between.
    Http(ureq::Error),
    /// The server says no.
    Status(u16),
    /// What came is no catalog.
    Json(serde_json::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(error) => write!(f, "can't load the model catalog: {error}"),
            Self::Status(status) => write!(f, "can't load the model catalog: HTTP {status}"),
            Self::Json(error) => write!(f, "can't read the model catalog: {error}"),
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
