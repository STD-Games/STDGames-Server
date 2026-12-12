//! Launcher configs served from a directory, reloaded while the server runs.
//!
//! The dir has the launcher's layout: `games/`, `defaults/global.toml`,
//! `defaults/runners/*.toml` and `emulators/`. [`ConfigStore`] keeps an
//! [`ConfigIndex`] of the files clients may fetch (path, SHA-256, size) and
//! [`ConfigStore::rescan`] refreshes it, rehashing only the files whose size
//! or mtime changed.
//!
//! Which files are listed:
//! - `games/`: every file, since a game config names others relative to its
//!   own dir (`[metadata] cover = "art/cover.jpg"`, `[[settings]]` preset
//!   files of any type);
//! - `defaults/` and `emulators/`: `*.toml` only, the only files the launcher
//!   reads there.
//!
//! Hidden files and dirs (`.name`), editor and download leftovers (`name~`,
//! `#name#`, `*.swp`, `*.tmp`, `*.part`, ...) and symlinks pointing outside the
//! config dir are left out. A path is only served when it is in the index,
//! which is what keeps requests inside the dir.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::task::{JoinError, spawn_blocking};
use tokio::time::{MissedTickBehavior, interval};
use tracing::{debug, info, warn};

/// How often [`ConfigStore::reload_loop`] rescans the dir by default.
pub const RELOAD_EVERY: Duration = Duration::from_secs(2);

/// Top-level dirs of the config dir, and whether every file in them is
/// listed (`true`) or only `*.toml` (`false`).
const ROOTS: [(&str, bool); 4] = [
    ("games", true),
    ("clients", true),
    ("defaults", false),
    ("emulators", false),
];

/// An error reading the config dir.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// A file or dir couldn't be read.
    #[error("reading {}", path.display())]
    Io {
        /// What was read.
        path: PathBuf,
        /// Why it failed.
        #[source]
        source: io::Error,
    },
    /// The config dir isn't a dir.
    #[error("{} is not a directory", .0.display())]
    NotADir(PathBuf),
    /// The blocking scan task panicked or was cancelled.
    #[error("config scan task failed")]
    Join(#[from] JoinError),
}

impl ConfigError {
    fn io(path: &Path) -> impl FnOnce(io::Error) -> Self + '_ {
        move |source| Self::Io {
            path: path.to_owned(),
            source,
        }
    }
}

/// A request path that can't name a config file.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum InvalidPath {
    /// The path is empty.
    #[error("empty path")]
    Empty,
    /// The path starts with `/`.
    #[error("absolute path")]
    Absolute,
    /// The path contains `\`.
    #[error("backslash in path")]
    Backslash,
    /// The path has an empty, `.` or `..` segment.
    #[error("invalid path segment `{0}`")]
    Segment(String),
}

/// Checks a requested path is plain and relative: non-empty, no leading `/`,
/// no `\`, no empty, `.` or `..` segment, no NUL.
///
/// # Examples
///
/// ```
/// use stdgames_server::config::{InvalidPath, check_path};
///
/// assert!(check_path("games/repo.toml").is_ok());
/// assert_eq!(check_path("games/../secret"), Err(InvalidPath::Segment("..".to_owned())));
/// ```
pub fn check_path(path: &str) -> Result<(), InvalidPath> {
    if path.is_empty() {
        return Err(InvalidPath::Empty);
    }
    if path.starts_with('/') {
        return Err(InvalidPath::Absolute);
    }
    if path.contains('\\') {
        return Err(InvalidPath::Backslash);
    }
    match path
        .split('/')
        .find(|s| s.is_empty() || *s == "." || *s == ".." || s.contains('\0'))
    {
        Some(segment) => Err(InvalidPath::Segment(segment.to_owned())),
        None => Ok(()),
    }
}

/// One listed file, as clients see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IndexedFile {
    /// Path relative to the config dir, `/`-separated.
    pub path: String,
    /// SHA-256 of the contents, lowercase hex.
    pub sha256: String,
    /// Size in bytes.
    pub size: u64,
}

/// What the server knows of a listed file, to skip rehashing it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    sha256: String,
    size: u64,
    modified: Option<SystemTime>,
}

/// The files clients may fetch, at one point in time.
#[derive(Debug, Clone, Default)]
pub struct ConfigIndex {
    files: BTreeMap<String, Entry>,
    generation: u64,
}

impl ConfigIndex {
    /// Bumped each time a file is added, changed or removed; starts at 1.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The listed files, sorted by path.
    pub fn files(&self) -> impl Iterator<Item = IndexedFile> + '_ {
        self.files.iter().map(|(path, e)| IndexedFile {
            path: path.clone(),
            sha256: e.sha256.clone(),
            size: e.size,
        })
    }

    /// The SHA-256 of `path`, if it is listed.
    pub fn sha256(&self, path: &str) -> Option<&str> {
        self.files.get(path).map(|e| e.sha256.as_str())
    }

    /// Whether both list the same files with the same contents.
    fn same_files(&self, other: &Self) -> bool {
        self.files.len() == other.files.len()
            && self
                .files
                .iter()
                .zip(&other.files)
                .all(|((p1, e1), (p2, e2))| {
                    p1 == p2 && e1.sha256 == e2.sha256 && e1.size == e2.size
                })
    }
}

/// JSON body of `GET /v1/config/index`.
#[derive(Debug, Serialize)]
pub struct IndexBody {
    /// The files, sorted by path.
    pub files: Vec<IndexedFile>,
    /// See [`ConfigIndex::generation`].
    pub generation: u64,
}

impl From<&ConfigIndex> for IndexBody {
    fn from(index: &ConfigIndex) -> Self {
        Self {
            files: index.files().collect(),
            generation: index.generation,
        }
    }
}

/// A file read for a client.
#[derive(Debug)]
pub struct ConfigFile {
    /// The contents.
    pub bytes: Vec<u8>,
    /// SHA-256 of `bytes`, lowercase hex.
    pub sha256: String,
}

/// The config dir and its current index, cheap to clone.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    root: Arc<Path>,
    // The lock only guards swapping the `Arc`: never held across I/O.
    index: Arc<RwLock<Arc<ConfigIndex>>>,
}

impl ConfigStore {
    /// Scans `root` once and returns a store holding its index.
    ///
    /// # Errors
    ///
    /// When `root` is missing, isn't a dir, or can't be read.
    pub async fn open(root: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let root: PathBuf = root.into();
        let store = Self {
            root: root.into(),
            index: Arc::default(),
        };
        store.rescan().await?;
        Ok(store)
    }

    /// The config dir.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The current index.
    pub fn index(&self) -> Arc<ConfigIndex> {
        Arc::clone(&self.index.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Rescans the dir and swaps in the new index. Returns whether the listed
    /// files changed (and so the generation was bumped). On error, the
    /// current index stays.
    ///
    /// # Errors
    ///
    /// When the config dir can't be read.
    pub async fn rescan(&self) -> Result<bool, ConfigError> {
        let previous = self.index();
        let root = Arc::clone(&self.root);
        let scan_from = Arc::clone(&previous);
        let mut next = spawn_blocking(move || scan(&root, &scan_from)).await??;

        // Generation 0 is the empty index before the first scan.
        let changed = previous.generation == 0 || !next.same_files(&previous);
        next.generation = if changed {
            previous.generation + 1
        } else {
            previous.generation
        };
        if changed {
            info!(
                files = next.files.len(),
                generation = next.generation,
                "config index updated"
            );
        }
        // Swapped even when unchanged, to remember new mtimes.
        *self.index.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(next);
        Ok(changed)
    }

    /// Rescans every `every` forever, logging failures and keeping the
    /// previous index. Spawn it and keep the handle; abort it to stop.
    pub async fn reload_loop(self, every: Duration) {
        let mut ticks = interval(every);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // The first tick is immediate; `open` already scanned.
        ticks.tick().await;
        loop {
            ticks.tick().await;
            if let Err(e) = self.rescan().await {
                warn!(error = %crate::clients::ErrorChain(&e), "config rescan failed, keeping the previous index");
            }
        }
    }

    /// Reads a listed file. `None` when `path` isn't in the index or no
    /// longer resolves inside the config dir.
    ///
    /// The returned hash is the one of the bytes read, which may be newer
    /// than the index's until the next rescan.
    ///
    /// # Errors
    ///
    /// When the file is listed but can't be read.
    pub async fn read(&self, path: &str) -> Result<Option<ConfigFile>, ConfigError> {
        if check_path(path).is_err() || self.index().sha256(path).is_none() {
            return Ok(None);
        }
        let root = Arc::clone(&self.root);
        let path = path.to_owned();
        spawn_blocking(move || read_inside(&root, &path)).await?
    }
}

/// Reads `root/rel`, checking it still resolves inside `root`.
fn read_inside(root: &Path, rel: &str) -> Result<Option<ConfigFile>, ConfigError> {
    let real_root = root.canonicalize().map_err(ConfigError::io(root))?;
    let path = root.join(rel);
    let resolved = match path.canonicalize() {
        Ok(resolved) => resolved,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ConfigError::io(&path)(e)),
    };
    if !resolved.starts_with(&real_root) {
        return Ok(None);
    }
    let bytes = match fs::read(&resolved) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ConfigError::io(&path)(e)),
    };
    let sha256 = hex(&Sha256::digest(&bytes));
    Ok(Some(ConfigFile { bytes, sha256 }))
}

/// Lists the files under `root`, reusing `previous` hashes for files whose
/// size and mtime didn't change. The generation is left at 0.
fn scan(root: &Path, previous: &ConfigIndex) -> Result<ConfigIndex, ConfigError> {
    let meta = fs::metadata(root).map_err(ConfigError::io(root))?;
    if !meta.is_dir() {
        return Err(ConfigError::NotADir(root.to_owned()));
    }
    let real_root = root.canonicalize().map_err(ConfigError::io(root))?;
    let mut walk = Walk {
        real_root: &real_root,
        previous,
        files: BTreeMap::new(),
        visited: HashSet::new(),
    };
    for (dir, all_files) in ROOTS {
        walk.dir(&root.join(dir), dir, all_files)?;
    }
    Ok(ConfigIndex {
        files: walk.files,
        generation: 0,
    })
}

/// State of one scan.
struct Walk<'a> {
    real_root: &'a Path,
    previous: &'a ConfigIndex,
    files: BTreeMap<String, Entry>,
    /// Canonical dirs already walked: a symlink to one of them (or a loop)
    /// is not walked again.
    visited: HashSet<PathBuf>,
}

impl Walk<'_> {
    /// Adds the files under `dir` (index path `rel`). A missing dir is empty.
    fn dir(&mut self, dir: &Path, rel: &str, all_files: bool) -> Result<(), ConfigError> {
        let Some(resolved) = self.inside(dir)? else {
            return Ok(());
        };
        if !resolved.is_dir() || !self.visited.insert(resolved) {
            return Ok(());
        }
        let mut entries: Vec<_> = fs::read_dir(dir)
            .map_err(ConfigError::io(dir))?
            .collect::<Result<_, _>>()
            .map_err(ConfigError::io(dir))?;
        entries.sort_by_key(fs::DirEntry::file_name);

        for entry in entries {
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                warn!(path = %path.display(), "config file name isn't UTF-8, skipped");
                continue;
            };
            if is_ignored(&name) {
                continue;
            }
            // Follows symlinks; those leaving the dir are dropped below.
            let meta = match fs::metadata(&path) {
                Ok(meta) => meta,
                // A dangling symlink, or removed meanwhile.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(ConfigError::io(&path)(e)),
            };
            let rel = format!("{rel}/{name}");
            if meta.is_dir() {
                self.dir(&path, &rel, all_files)?;
            } else if meta.is_file()
                && (all_files || Path::new(&name).extension().is_some_and(|e| e == "toml"))
                && self.inside(&path)?.is_some()
            {
                self.file(&path, rel, &meta)?;
            }
        }
        Ok(())
    }

    /// `path`'s canonical form when it resolves inside the config dir.
    fn inside(&self, path: &Path) -> Result<Option<PathBuf>, ConfigError> {
        match path.canonicalize() {
            Ok(real) if real.starts_with(self.real_root) => Ok(Some(real)),
            Ok(real) => {
                debug!(path = %path.display(), target = %real.display(), "symlink leaves the config dir, skipped");
                Ok(None)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(ConfigError::io(path)(e)),
        }
    }

    /// Adds one file, hashing it unless its size and mtime are unchanged.
    fn file(&mut self, path: &Path, rel: String, meta: &fs::Metadata) -> Result<(), ConfigError> {
        let size = meta.len();
        let modified = meta.modified().ok();
        let known = self
            .previous
            .files
            .get(&rel)
            .filter(|e| e.size == size && e.modified.is_some() && e.modified == modified);
        let sha256 = match known {
            Some(e) => e.sha256.clone(),
            None => match hash_file(path) {
                Ok(sha256) => sha256,
                // Removed between listing and hashing.
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(ConfigError::io(path)(e)),
            },
        };
        self.files.insert(
            rel,
            Entry {
                sha256,
                size,
                modified,
            },
        );
        Ok(())
    }
}

/// Hidden files, editor backups and partial downloads.
fn is_ignored(name: &str) -> bool {
    const TEMP_EXTENSIONS: [&str; 8] = [
        "tmp",
        "temp",
        "swp",
        "swo",
        "swx",
        "part",
        "partial",
        "crdownload",
    ];
    name.starts_with('.')
        || name.starts_with('#')
        || name.ends_with('~')
        || Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| TEMP_EXTENSIONS.iter().any(|t| e.eq_ignore_ascii_case(t)))
}

/// SHA-256 of a file, streamed.
fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// Lowercase hex.
fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            // Writing to a String can't fail.
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// The `Content-Type` of a config file, from its extension.
pub fn content_type(path: &str) -> &'static str {
    let extension = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("toml") => "application/toml",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("txt") => "text/plain; charset=utf-8",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_relative_paths_pass() {
        assert_eq!(check_path("games/repo.toml"), Ok(()));
        assert_eq!(check_path("defaults/runners/native-linux.toml"), Ok(()));
        assert_eq!(check_path("games/a..b.toml"), Ok(()));
    }

    #[test]
    fn odd_paths_are_rejected() {
        assert_eq!(check_path(""), Err(InvalidPath::Empty));
        assert_eq!(check_path("/etc/passwd"), Err(InvalidPath::Absolute));
        assert_eq!(check_path("games\\repo.toml"), Err(InvalidPath::Backslash));
        for bad in [
            "../x",
            "games/../x",
            "games//x",
            "games/./x",
            "games/",
            "a\0b",
        ] {
            assert!(
                matches!(check_path(bad), Err(InvalidPath::Segment(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn temp_and_hidden_names_are_ignored() {
        for name in [
            ".git",
            ".repo.toml",
            "repo.toml~",
            "#repo.toml#",
            "a.swp",
            "a.TMP",
            "a.part",
        ] {
            assert!(is_ignored(name), "{name}");
        }
        for name in ["repo.toml", "cover.jpg", "SettingsData.es3"] {
            assert!(!is_ignored(name), "{name}");
        }
    }

    #[test]
    fn hex_is_lowercase_and_padded() {
        assert_eq!(hex(&[0x00, 0xab, 0x0f]), "00ab0f");
    }

    #[test]
    fn content_types_follow_extensions() {
        assert_eq!(content_type("games/repo.toml"), "application/toml");
        assert_eq!(content_type("games/art/c.JPG"), "image/jpeg");
        assert_eq!(
            content_type("games/settings/x.es3"),
            "application/octet-stream"
        );
    }
}
