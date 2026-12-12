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
//!
//! [`ConfigStore::write`], [`ConfigStore::delete`] and
//! [`ConfigStore::history`] edit the `*.toml` files in place (the admin
//! panel's backend): each change goes through a temp file and a rename, and
//! the previous contents are kept in a history dir, the last
//! [`HISTORY_KEEP`] per file.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::{JoinError, spawn_blocking};
use tokio::time::{MissedTickBehavior, interval};
use tracing::{debug, info, warn};

/// How often [`ConfigStore::reload_loop`] rescans the dir by default.
pub const RELOAD_EVERY: Duration = Duration::from_secs(2);

/// How many previous versions of each file the history keeps.
pub const HISTORY_KEEP: usize = 20;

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

/// A path that can't be edited: not a plain relative path, outside the
/// config roots, not a `*.toml` file, or hidden or temporary.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("`{0}` is not an editable config file")]
pub struct NotEditable(pub String);

/// Checks `path` names a config file that may be edited: it passes
/// [`check_path`], starts with `games/`, `clients/`, `defaults/` or
/// `emulators/`, ends in `.toml`, and has no hidden or temp segment.
///
/// # Examples
///
/// ```
/// use stdgames_server::config::check_editable;
///
/// assert!(check_editable("games/repo.toml").is_ok());
/// assert!(check_editable("games/art/cover.jpg").is_err());
/// assert!(check_editable("secret.toml").is_err());
/// ```
pub fn check_editable(path: &str) -> Result<(), NotEditable> {
    let editable = check_path(path).is_ok()
        && Path::new(path).extension().is_some_and(|e| e == "toml")
        && path
            .split_once('/')
            .is_some_and(|(root, _)| ROOTS.iter().any(|(r, _)| *r == root))
        && !path.split('/').any(is_ignored);
    if editable {
        Ok(())
    } else {
        Err(NotEditable(path.to_owned()))
    }
}

/// An error changing a config file.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum WriteError {
    /// The path can't be edited.
    #[error(transparent)]
    NotEditable(#[from] NotEditable),
    /// The file is not the one the caller read: it changed, appeared or was
    /// removed meanwhile.
    #[error("the file changed since it was read")]
    Conflict {
        /// SHA-256 of the file now, `None` if it doesn't exist.
        current: Option<String>,
    },
    /// The file (or a dir on its way) is a symlink, or resolves outside the
    /// config dir.
    #[error("`{0}` resolves outside the config dir or through a symlink")]
    Outside(String),
    /// No such version in the file's history.
    #[error("no version {0} in the history")]
    NoVersion(u64),
    /// Reading or writing failed.
    #[error(transparent)]
    Config(#[from] ConfigError),
}

impl From<JoinError> for WriteError {
    fn from(e: JoinError) -> Self {
        Self::Config(ConfigError::Join(e))
    }
}

/// One saved version of a file, in [`ConfigStore::history`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistoryEntry {
    /// When it was replaced, in Unix milliseconds; also its id.
    pub stamp: u64,
    /// Size in bytes.
    pub size: u64,
}

/// The default history dir of a config dir: `config-history` next to it.
///
/// # Examples
///
/// ```
/// use std::path::Path;
/// use stdgames_server::config::default_history_dir;
///
/// assert_eq!(default_history_dir(Path::new("/data/config")), Path::new("/data/config-history"));
/// ```
pub fn default_history_dir(config_dir: &Path) -> PathBuf {
    config_dir
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join("config-history")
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
    /// Held by each write, so two edits never interleave.
    writes: Arc<AsyncMutex<()>>,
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
            writes: Arc::default(),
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

    /// Reads an editable file from disk, listed or not. `None` when it
    /// doesn't exist.
    ///
    /// # Errors
    ///
    /// [`WriteError::NotEditable`] for a path [`check_editable`] refuses,
    /// [`WriteError::Outside`] if it resolves outside the dir, else I/O errors.
    pub async fn read_editable(&self, path: &str) -> Result<Option<ConfigFile>, WriteError> {
        check_editable(path)?;
        let root = Arc::clone(&self.root);
        let path = path.to_owned();
        spawn_blocking(move || {
            let target = resolve_editable(&root, &path)?;
            Ok(read_current(&target)?.map(|bytes| {
                let sha256 = hex(&Sha256::digest(&bytes));
                ConfigFile { bytes, sha256 }
            }))
        })
        .await?
    }

    /// Replaces (or creates) an editable file, then rescans. The previous
    /// contents, if any, go to `history`. Returns the new SHA-256.
    ///
    /// `expected` is the SHA-256 the caller read, `None` to create a file
    /// that must not exist yet.
    ///
    /// # Errors
    ///
    /// [`WriteError::Conflict`] when the file isn't at `expected` anymore;
    /// see also [`ConfigStore::read_editable`].
    pub async fn write(
        &self,
        path: &str,
        contents: Vec<u8>,
        expected: Option<&str>,
        history: &Path,
    ) -> Result<String, WriteError> {
        check_editable(path)?;
        let sha256 = {
            let _write = self.writes.lock().await;
            let root = Arc::clone(&self.root);
            let path = path.to_owned();
            let expected = expected.map(str::to_owned);
            let history = history.to_owned();
            spawn_blocking(move || {
                let target = resolve_editable(&root, &path)?;
                let previous = check_expected(&target, expected.as_deref())?;
                if let Some(previous) = previous {
                    save_history(&history, &path, &previous)?;
                }
                if let Some(dir) = target.parent() {
                    fs::create_dir_all(dir).map_err(ConfigError::io(dir))?;
                }
                write_atomic(&target, &contents)?;
                Ok::<_, WriteError>(hex(&Sha256::digest(&contents)))
            })
            .await??
        };
        self.rescan().await?;
        Ok(sha256)
    }

    /// Removes an editable file, then rescans. Its contents go to `history`.
    ///
    /// # Errors
    ///
    /// [`WriteError::Conflict`] when the file is missing or isn't at
    /// `expected`; see also [`ConfigStore::read_editable`].
    pub async fn delete(
        &self,
        path: &str,
        expected: &str,
        history: &Path,
    ) -> Result<(), WriteError> {
        check_editable(path)?;
        {
            let _write = self.writes.lock().await;
            let root = Arc::clone(&self.root);
            let path = path.to_owned();
            let expected = expected.to_owned();
            let history = history.to_owned();
            spawn_blocking(move || {
                let target = resolve_editable(&root, &path)?;
                let Some(previous) = check_expected(&target, Some(&expected))? else {
                    return Err(WriteError::Conflict { current: None });
                };
                save_history(&history, &path, &previous)?;
                fs::remove_file(&target).map_err(ConfigError::io(&target))?;
                Ok(())
            })
            .await??;
        }
        self.rescan().await?;
        Ok(())
    }

    /// The saved versions of an editable file, newest first.
    ///
    /// # Errors
    ///
    /// [`WriteError::NotEditable`] for a path [`check_editable`] refuses,
    /// else I/O errors.
    pub async fn history(
        &self,
        path: &str,
        history: &Path,
    ) -> Result<Vec<HistoryEntry>, WriteError> {
        check_editable(path)?;
        let dir = history.join(path);
        Ok(spawn_blocking(move || list_history(&dir)).await??)
    }

    /// The contents of one saved version of an editable file.
    ///
    /// # Errors
    ///
    /// [`WriteError::NoVersion`] if there is no such version; see also
    /// [`ConfigStore::history`].
    pub async fn history_version(
        &self,
        path: &str,
        stamp: u64,
        history: &Path,
    ) -> Result<Vec<u8>, WriteError> {
        check_editable(path)?;
        let file = history.join(path).join(format!("{stamp}.toml"));
        spawn_blocking(move || match fs::read(&file) {
            Ok(bytes) => Ok(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(WriteError::NoVersion(stamp)),
            Err(e) => Err(ConfigError::io(&file)(e).into()),
        })
        .await?
    }
}

/// Where an editable `rel` lives under `root`, checking that no existing
/// component on the way is a symlink and that it stays inside `root`.
fn resolve_editable(root: &Path, rel: &str) -> Result<PathBuf, WriteError> {
    let real_root = root.canonicalize().map_err(ConfigError::io(root))?;
    let mut path = real_root.clone();
    for segment in rel.split('/') {
        path.push(segment);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(WriteError::Outside(rel.to_owned()));
            }
            Ok(_) => {}
            // Created on write; nothing further down exists either.
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(ConfigError::io(&path)(e).into()),
        }
    }
    let target = real_root.join(rel);
    if target.starts_with(&real_root) {
        Ok(target)
    } else {
        Err(WriteError::Outside(rel.to_owned()))
    }
}

/// The file's bytes, `None` if it doesn't exist.
fn read_current(path: &Path) -> Result<Option<Vec<u8>>, ConfigError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ConfigError::io(path)(e)),
    }
}

/// Reads the file and checks it is at `expected` (`None` = absent).
/// Returns its current bytes.
fn check_expected(path: &Path, expected: Option<&str>) -> Result<Option<Vec<u8>>, WriteError> {
    let current = read_current(path)?;
    let current_sha = current.as_deref().map(|b| hex(&Sha256::digest(b)));
    if current_sha.as_deref() == expected {
        Ok(current)
    } else {
        Err(WriteError::Conflict {
            current: current_sha,
        })
    }
}

/// Writes `path` through a hidden temp file in the same dir and a rename.
/// The temp name is one the scan ignores.
fn write_atomic(path: &Path, contents: &[u8]) -> Result<(), ConfigError> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| {
        let mut file = File::create(&tmp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if let Err(e) = written {
        // Best effort: the temp file is hidden from the index anyway.
        let _ = fs::remove_file(&tmp);
        return Err(ConfigError::io(path)(e));
    }
    Ok(())
}

/// Saves `contents` as the newest version of `rel` and drops the oldest
/// beyond [`HISTORY_KEEP`].
fn save_history(history: &Path, rel: &str, contents: &[u8]) -> Result<(), ConfigError> {
    let dir = history.join(rel);
    fs::create_dir_all(&dir).map_err(ConfigError::io(&dir))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    // Two saves in the same millisecond get consecutive stamps.
    let newest = list_history(&dir)?.first().map_or(0, |e| e.stamp);
    let stamp = now.max(newest.saturating_add(1));
    write_atomic(&dir.join(format!("{stamp}.toml")), contents)?;
    for old in list_history(&dir)?.iter().skip(HISTORY_KEEP) {
        let file = dir.join(format!("{}.toml", old.stamp));
        fs::remove_file(&file).map_err(ConfigError::io(&file))?;
    }
    Ok(())
}

/// The versions in a file's history dir, newest first. A missing dir is
/// an empty history.
fn list_history(dir: &Path) -> Result<Vec<HistoryEntry>, ConfigError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(ConfigError::io(dir)(e)),
    };
    let mut versions = Vec::new();
    for entry in entries {
        let entry = entry.map_err(ConfigError::io(dir))?;
        let name = entry.file_name();
        let Some(stamp) = name
            .to_str()
            .and_then(|n| n.strip_suffix(".toml"))
            .and_then(|n| n.parse().ok())
        else {
            continue;
        };
        let size = entry
            .metadata()
            .map_err(ConfigError::io(&entry.path()))?
            .len();
        versions.push(HistoryEntry { stamp, size });
    }
    versions.sort_by_key(|v| std::cmp::Reverse(v.stamp));
    Ok(versions)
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
