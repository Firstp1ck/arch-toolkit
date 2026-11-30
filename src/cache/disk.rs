//! Disk cache implementation for persistent caching.

use super::{Cache, CacheError};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Subdirectories of the cache root, one per operation type.
const SUBDIRS: [&str; 4] = ["search", "info", "comments", "pkgbuild"];

/// Every `DISK_SWEEP_INTERVAL_WRITES` successful writes, counted from 0, sweep expired files.
/// Counting from 0 makes the first write of each process sweep, so a cache directory that is
/// only written occasionally is still cleaned up.
const DISK_SWEEP_INTERVAL_WRITES: u32 = 64;

/// Temp files older than this are leftovers of crashed writers. A live writer renames its temp
/// file within milliseconds, so the margin keeps another process's in-flight file safe.
const STALE_TEMP_AGE: Duration = Duration::from_mins(10);

/// Extension of a file the sweep has renamed aside to re-check it (`<stem>.<pid>-<n>.sweep`).
/// Such a name is never read as an entry; a leftover from a crashed sweep is removed like a
/// stale temp file.
const SWEEP_QUARANTINE_EXTENSION: &str = "sweep";

/// Encoded names longer than this are replaced by a hash so the full temp file name
/// (`<name>.<pid>-<counter>.tmp`, at most 236 bytes) stays under the 255-byte limit.
const MAX_ENCODED_NAME_LEN: usize = 200;

/// Attempts to find an unused temp file name before giving up.
const TEMP_CREATE_ATTEMPTS: u32 = 8;

/// Process-wide counter that makes temp file names unique within one process.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// What: Disk cache entry with serialized data and metadata.
///
/// Inputs: None (created internally)
///
/// Output:
/// - `DiskCacheEntry` containing cached data and expiration info
///
/// Details:
/// - Stores serialized JSON data, the full key, the cached timestamp and the TTL.
/// - A lookup returns the entry only when `key` equals the requested key, so a filename
///   collision or a hand-placed file can never answer for another key.
#[derive(Serialize, Deserialize)]
struct DiskCacheEntry {
    /// Full cache key this entry was stored under; `None` for files written before 0.4.0.
    #[serde(default)]
    key: Option<String>,
    /// Serialized cache value as JSON string.
    data: String,
    /// Unix timestamp when entry was cached (seconds since epoch).
    cached_at: u64,
    /// TTL in seconds.
    ttl_seconds: u64,
}

/// What: Metadata view of a disk cache file without its payload.
///
/// Inputs: None (deserialized from a cache file)
///
/// Output:
/// - Stored key, cached timestamp and TTL
///
/// Details:
/// - serde skips the unknown `data` field, so reading it allocates no copy of the payload.
/// - Used by the sweep and by `invalidate_matching`.
#[derive(Deserialize)]
struct DiskCacheMeta {
    /// Full cache key; `None` for files written before 0.4.0.
    #[serde(default)]
    key: Option<String>,
    /// Unix timestamp when entry was cached (seconds since epoch).
    cached_at: u64,
    /// TTL in seconds.
    ttl_seconds: u64,
}

/// What: File-based cache with one JSON file per key.
///
/// Inputs: None (created via `DiskCache::new()` or `DiskCache::with_dir()`)
///
/// Output:
/// - `DiskCache` instance ready for use
///
/// Details:
/// - Cache directory: `~/.cache/arch-toolkit/` with `search`, `info`, `comments` and
///   `pkgbuild` subdirectories.
/// - Supports TTL-based expiration; expired files are swept every
///   `DISK_SWEEP_INTERVAL_WRITES` writes.
/// - Safe for concurrent writers (threads or processes) through unique temp files and
///   atomic rename.
#[derive(Debug)]
pub struct DiskCache {
    /// Base directory for cache files.
    pub(crate) cache_dir: PathBuf,
    /// Successful writes so far; drives the sweep cadence (wraps on overflow).
    writes_since_sweep: AtomicU32,
}

impl DiskCache {
    /// What: Create a new disk cache instance.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Result<DiskCache, std::io::Error>` with cache instance, or error if directory creation fails
    ///
    /// Details:
    /// - Creates cache directory if it doesn't exist
    /// - Uses `~/.cache/arch-toolkit/` as base directory
    /// - Returns error if directory creation fails
    /// - Does no cleanup; expired files are swept by later writes
    pub fn new() -> Result<Self, std::io::Error> {
        let cache_dir = Self::get_cache_dir()?;
        fs::create_dir_all(&cache_dir)?;

        // Create subdirectories for each operation type
        for subdir in SUBDIRS {
            fs::create_dir_all(cache_dir.join(subdir))?;
        }

        Ok(Self::with_dir(cache_dir))
    }

    /// What: Create a disk cache rooted at an existing directory.
    ///
    /// Inputs:
    /// - `cache_dir`: Base directory; the four subdirectories are expected to exist or are skipped.
    ///
    /// Output:
    /// - `DiskCache` that reads and writes below `cache_dir`
    ///
    /// Details:
    /// - Creates no directories and touches no files; `new()` does the directory setup.
    /// - The sweep counter starts at 0, so the first write sweeps.
    pub(crate) const fn with_dir(cache_dir: PathBuf) -> Self {
        Self {
            cache_dir,
            writes_since_sweep: AtomicU32::new(0),
        }
    }

    /// What: Get the cache directory path.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Result<PathBuf, std::io::Error>` with cache directory path
    ///
    /// Details:
    /// - Uses `dirs::cache_dir()` to get system cache directory
    /// - Appends `arch-toolkit` to the path
    /// - Returns error if cache directory cannot be determined
    fn get_cache_dir() -> Result<PathBuf, std::io::Error> {
        dirs::cache_dir()
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Cannot determine cache directory",
                )
            })
            .map(|dir| dir.join("arch-toolkit"))
    }

    /// What: Get file path for a cache key.
    ///
    /// Inputs:
    /// - `key`: Cache key
    ///
    /// Output:
    /// - `PathBuf` of the form `<cache_dir>/<subdir>/<filename>.json`
    ///
    /// Details:
    /// - The subdirectory comes from the key prefix (`search:`, `info:`, `comments:`,
    ///   `pkgbuild:`); keys without a known prefix go to `search/`.
    /// - See `file_stem_for_key` for the filename forms and why they never collide.
    fn get_file_path(&self, key: &str) -> PathBuf {
        let (subdir, _) = subdir_for_key(key);
        self.cache_dir
            .join(subdir)
            .join(format!("{}.json", file_stem_for_key(key)))
    }

    /// What: Look up a key and return its value with the entry's remaining lifetime.
    ///
    /// Inputs:
    /// - `key`: Full cache key
    ///
    /// Output:
    /// - `Some((value, remaining))` on a hit; `None` when the file is missing, unreadable,
    ///   stored under another key, written before 0.4.0, expired, or not a `V`.
    ///
    /// Details:
    /// - A file with a different or missing stored key is left in place: the next `set`
    ///   for this key overwrites it and the sweep removes it once expired.
    /// - An expired file for this key is removed (best effort).
    /// - `remaining` is zero at the expiry second and huge for never-expiring entries.
    pub(crate) fn get_with_remaining_ttl<V: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Option<(V, Duration)> {
        let path = self.get_file_path(key);
        let content = fs::read_to_string(&path).ok()?;
        let entry: DiskCacheEntry = serde_json::from_str(&content).ok()?;
        if entry.key.as_deref() != Some(key) {
            return None;
        }
        let now = now_since_epoch();
        if expired_at(entry.cached_at, entry.ttl_seconds, now.as_secs()) {
            let _ = fs::remove_file(&path);
            return None;
        }
        let value = serde_json::from_str(&entry.data).ok()?;
        Some((
            value,
            remaining_ttl(entry.cached_at, entry.ttl_seconds, now),
        ))
    }

    /// What: Remove expired cache files and stale temp files from every subdirectory.
    ///
    /// Inputs: None
    ///
    /// Output: None
    ///
    /// Details:
    /// - `.json`: removed when expired or unparseable; keyless (0.3.0) files are kept
    ///   until they expire. A candidate is first renamed to a sweep-owned quarantine name
    ///   and re-checked there, so a live entry another writer published at the same path
    ///   after the first check is put back instead of deleted (see `sweep_json_candidate`).
    /// - `.tmp` and `.sweep`: removed when older than `STALE_TEMP_AGE`.
    /// - Missing subdirectories are skipped; removal errors are logged at debug level and
    ///   never fail the caller.
    pub(crate) fn sweep_expired(&self) {
        let now_secs = now_since_epoch().as_secs();
        for subdir in SUBDIRS {
            self.for_each_file(
                subdir,
                &mut |path| sweep_file(path, now_secs),
                &mut |path, error| {
                    tracing::debug!(
                        path = %path.display(),
                        %error,
                        "disk cache sweep could not remove a file"
                    );
                },
            );
        }
    }

    /// What: Remove every `.json` file in one subdirectory whose stored key matches.
    ///
    /// Inputs:
    /// - `subdir`: Subdirectory name (for example `"info"`)
    /// - `matches`: Predicate over the stored full key
    ///
    /// Output:
    /// - `Ok(())` when every matching file was removed or already gone
    ///
    /// Details:
    /// - Keyless (0.3.0) and unparseable files are skipped; a 0.4.0 reader never serves them.
    /// - Also removes matching entries a concurrent sweep holds under a `.sweep` name, so the
    ///   sweep cannot put an invalidated entry back.
    /// - A missing subdirectory is `Ok`.
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` with the first listing or removal error; the
    ///   remaining files are still processed.
    pub(crate) fn invalidate_matching(
        &self,
        subdir: &str,
        matches: impl Fn(&str) -> bool,
    ) -> Result<(), CacheError> {
        let mut first_error = None;
        self.remove_files_where(
            subdir,
            |path| {
                (has_extension(path, "json") || has_extension(path, SWEEP_QUARANTINE_EXTENSION))
                    && read_meta(path)
                        .and_then(|meta| meta.key)
                        .is_some_and(|stored| matches(&stored))
            },
            &mut |_, error| {
                first_error.get_or_insert(error);
            },
        );
        first_error.map_or(Ok(()), |error| Err(CacheError::Io(error)))
    }

    /// What: Remove the files of one subdirectory that satisfy a predicate.
    ///
    /// Inputs:
    /// - `subdir`: Subdirectory name
    /// - `should_remove`: Decides per path
    /// - `on_error`: Receives each listing or removal error with the path involved
    ///
    /// Output: None (errors go to `on_error`)
    ///
    /// Details:
    /// - A missing subdirectory and files that vanish before removal are not errors.
    /// - Continues past every error so one bad file never blocks the rest.
    /// - Unlinks whatever is at the path when it is removed, so it suits explicit deletes
    ///   (`clear`, `invalidate_matching`) only; the sweep uses `sweep_file` instead.
    fn remove_files_where(
        &self,
        subdir: &str,
        should_remove: impl Fn(&Path) -> bool,
        on_error: &mut impl FnMut(&Path, std::io::Error),
    ) {
        self.for_each_file(
            subdir,
            &mut |path| {
                if should_remove(path) {
                    remove_ignoring_missing(path)
                } else {
                    Ok(())
                }
            },
            on_error,
        );
    }

    /// What: Run an action on every directory entry of one subdirectory.
    ///
    /// Inputs:
    /// - `subdir`: Subdirectory name
    /// - `action`: Called once per path; its error is passed to `on_error`
    /// - `on_error`: Receives each listing or action error with the path involved
    ///
    /// Output: None (errors go to `on_error`)
    ///
    /// Details:
    /// - A missing subdirectory is not an error.
    /// - Continues past every error so one bad file never blocks the rest.
    fn for_each_file(
        &self,
        subdir: &str,
        action: &mut impl FnMut(&Path) -> std::io::Result<()>,
        on_error: &mut impl FnMut(&Path, std::io::Error),
    ) {
        let dir = self.cache_dir.join(subdir);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return,
            Err(error) => return on_error(&dir, error),
        };
        for entry in entries {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(error) => {
                    on_error(&dir, error);
                    continue;
                }
            };
            if let Err(error) = action(&path) {
                on_error(&path, error);
            }
        }
    }

    /// What: Write a serialized entry to `path` through a unique temp file.
    ///
    /// Inputs:
    /// - `path`: Final `.json` path
    /// - `bytes`: File content
    ///
    /// Output:
    /// - `Ok(())` once the file is published by rename
    ///
    /// Details:
    /// - No `sync_all`: this is a cache, and a lost entry is only a miss.
    /// - The temp file is removed when the write or the rename fails.
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` if the temp file cannot be created or written, or
    ///   the rename fails.
    fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), CacheError> {
        let (temp_path, mut file) = create_unique_temp(path).map_err(CacheError::Io)?;
        let written = file.write_all(bytes);
        drop(file);
        if let Err(error) = written.and_then(|()| fs::rename(&temp_path, path)) {
            let _ = fs::remove_file(&temp_path);
            return Err(CacheError::Io(error));
        }
        Ok(())
    }
}

/// What: Split a cache key into its subdirectory and the part after the prefix.
///
/// Inputs:
/// - `key`: Full cache key
///
/// Output:
/// - `(subdir, Some(rest))` for the four known prefixes; `("search", None)` otherwise
///
/// Details:
/// - `rest` may be empty (for example for `"search:"`).
fn subdir_for_key(key: &str) -> (&'static str, Option<&str>) {
    for subdir in SUBDIRS {
        if let Some(rest) = key
            .strip_prefix(subdir)
            .and_then(|after| after.strip_prefix(':'))
        {
            return (subdir, Some(rest));
        }
    }
    ("search", None)
}

/// What: Encode a key part as a filename injectively.
///
/// Inputs:
/// - `part`: Arbitrary key text
///
/// Output:
/// - Encoded string (empty for an empty input)
///
/// Details:
/// - Bytes `a-z`, `0-9`, `-`, and `.` after the first position pass through; every other
///   byte (uppercase letters and `_` included) becomes `_` plus two uppercase hex digits.
/// - Escaping uppercase keeps names distinct on case-insensitive filesystems; escaping a
///   leading `.` keeps names from being hidden or extension-less.
/// - The output only ever contains `_` followed by `[0-9A-F]`, which leaves `_e`, `_h` and
///   `_k` free as reserved prefixes.
fn encode_key_part(part: &str) -> String {
    let mut out = String::with_capacity(part.len());
    for (index, byte) in part.bytes().enumerate() {
        let plain = matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-') || (byte == b'.' && index > 0);
        if plain {
            out.push(char::from(byte));
        } else {
            // Writing to a String cannot fail.
            let _ = write!(out, "_{byte:02X}");
        }
    }
    out
}

/// What: Build the filename (without `.json`) for a full cache key.
///
/// Inputs:
/// - `key`: Full cache key
///
/// Output:
/// - Filename stem
///
/// Details:
/// - Known prefix with empty rest: `_e`.
/// - Known prefix: `encode_key_part(rest)`.
/// - No known prefix: `_k` + `encode_key_part(key)` (so `foo` and `search:foo` differ).
/// - Encoded names over `MAX_ENCODED_NAME_LEN` bytes: `_h` + 16 hex digits of the
///   `DefaultHasher` hash of the full key. The hash may change between Rust releases; the
///   stored-key check turns that into a miss, never a wrong hit.
fn file_stem_for_key(key: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let encoded = match subdir_for_key(key) {
        (_, Some("")) => "_e".to_string(),
        (_, Some(rest)) => encode_key_part(rest),
        (_, None) => format!("_k{}", encode_key_part(key)),
    };
    if encoded.len() <= MAX_ENCODED_NAME_LEN {
        return encoded;
    }
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    format!("_h{:016x}", hasher.finish())
}

/// What: Current time since the Unix epoch.
///
/// Inputs: None
///
/// Output:
/// - Duration since the epoch, or zero if the clock is before 1970
///
/// Details:
/// - A clock before 1970 makes nothing look expired, as in 0.3.0.
fn now_since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
}

/// What: Decide whether an entry has expired.
///
/// Inputs:
/// - `cached_at`: Unix seconds when cached
/// - `ttl_seconds`: Lifetime in seconds
/// - `now_secs`: Current Unix seconds
///
/// Output:
/// - `true` when `cached_at + ttl_seconds < now_secs`
///
/// Details:
/// - Saturating addition, so a huge TTL never wraps into "expired".
const fn expired_at(cached_at: u64, ttl_seconds: u64, now_secs: u64) -> bool {
    cached_at.saturating_add(ttl_seconds) < now_secs
}

/// What: Compute how long an entry stays valid.
///
/// Inputs:
/// - `cached_at`: Unix seconds when cached
/// - `ttl_seconds`: Lifetime in seconds
/// - `now`: Current time since the epoch
///
/// Output:
/// - Remaining lifetime; zero when already at or past expiry
///
/// Details:
/// - A saturated expiry gives `Duration::from_secs(u64::MAX)`; the memory cache turns an
///   unrepresentable deadline into "never expires".
const fn remaining_ttl(cached_at: u64, ttl_seconds: u64, now: Duration) -> Duration {
    Duration::from_secs(cached_at.saturating_add(ttl_seconds)).saturating_sub(now)
}

/// What: Create a new, unique temp file next to `path`.
///
/// Inputs:
/// - `path`: Final `.json` path
///
/// Output:
/// - `(temp_path, file)` opened for writing, named `<stem>.<pid>-<n>.tmp`
///
/// Details:
/// - Uses `create_new`, so it never opens a file another writer created.
/// - Retries on `AlreadyExists` (a crashed process with a reused pid can leave one
///   behind) up to `TEMP_CREATE_ATTEMPTS` times.
///
/// # Errors
/// - Returns the last `AlreadyExists` error after all attempts, or any other open error.
fn create_unique_temp(path: &Path) -> std::io::Result<(PathBuf, File)> {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let pid = std::process::id();
    let mut last_error = std::io::Error::new(
        ErrorKind::AlreadyExists,
        "no unique cache temp file name was available",
    );
    for _ in 0..TEMP_CREATE_ATTEMPTS {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = path.with_file_name(format!("{stem}.{pid}-{counter}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => return Ok((temp_path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => last_error = error,
            Err(error) => return Err(error),
        }
    }
    Err(last_error)
}

/// What: Check a path's extension.
///
/// Inputs:
/// - `path`: File path; `extension`: Extension without the dot
///
/// Output:
/// - `true` when the extension matches exactly
///
/// Details:
/// - A name such as `.json` has no extension and never matches.
fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension() == Some(OsStr::new(extension))
}

/// What: Read the metadata of a cache file without its payload.
///
/// Inputs:
/// - `path`: Cache `.json` file
///
/// Output:
/// - Parsed metadata, or `None` if the file cannot be opened or parsed
///
/// Details:
/// - Streams the file; the `data` field is skipped, not copied.
fn read_meta(path: &Path) -> Option<DiskCacheMeta> {
    let file = File::open(path).ok()?;
    serde_json::from_reader(BufReader::new(file)).ok()
}

/// What: Decide whether the sweep removes a file.
///
/// Inputs:
/// - `path`: File in a cache subdirectory
/// - `now_secs`: Current Unix seconds
///
/// Output:
/// - `true` for expired or unparseable `.json` files and stale `.tmp` and `.sweep` files
///
/// Details:
/// - A `.json` file that cannot be opened is kept (it may be a permission problem).
/// - A `.tmp` or `.sweep` file with an unknown age is kept.
/// - This is only a pre-check for `.json` files; `sweep_json_candidate` decides again on
///   the file it has taken ownership of.
fn should_sweep(path: &Path, now_secs: u64) -> bool {
    if has_extension(path, "json") {
        return entry_is_removable(path, now_secs);
    }
    (has_extension(path, "tmp") || has_extension(path, SWEEP_QUARANTINE_EXTENSION))
        && fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > STALE_TEMP_AGE)
}

/// What: Decide whether an entry file is expired or unparseable.
///
/// Inputs:
/// - `path`: Entry file (a `.json` or `.sweep` name)
/// - `now_secs`: Current Unix seconds
///
/// Output:
/// - `true` when the file parses as expired or does not parse; `false` when it is live
///   or cannot be opened
///
/// Details:
/// - Reads metadata only; the `data` payload is skipped.
fn entry_is_removable(path: &Path, now_secs: u64) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    serde_json::from_reader::<_, DiskCacheMeta>(BufReader::new(file)).map_or(true, |meta| {
        expired_at(meta.cached_at, meta.ttl_seconds, now_secs)
    })
}

/// What: Apply the sweep to one file.
///
/// Inputs:
/// - `path`: File in a cache subdirectory
/// - `now_secs`: Current Unix seconds
///
/// Output:
/// - `Ok(())` when the file was kept or removed
///
/// Details:
/// - `.json` candidates go through `sweep_json_candidate`; stale temp files are removed.
///
/// # Errors
/// - Returns a removal error other than `NotFound`.
fn sweep_file(path: &Path, now_secs: u64) -> std::io::Result<()> {
    if !should_sweep(path, now_secs) {
        return Ok(());
    }
    if has_extension(path, "json") {
        return sweep_json_candidate(path, now_secs);
    }
    remove_ignoring_missing(path)
}

/// What: Remove a `.json` file the sweep judged expired or unparseable, without ever
/// removing a live entry published at the same path in the meantime.
///
/// Inputs:
/// - `path`: Entry path that passed `should_sweep`
/// - `now_secs`: Current Unix seconds
///
/// Output:
/// - `Ok(())` when the file was removed, put back, or already gone
///
/// Details:
/// - The pre-check and the removal are separate steps, and another writer (in this or
///   another process) can rename a fresh entry onto `path` between them. Unlinking `path`
///   would then delete that fresh entry. Instead the file at `path` is renamed atomically
///   to a unique `.sweep` name, so the sweep owns exactly the inode it re-checks.
/// - Readers miss the entry while it is held aside; they never see stale data.
///
/// # Errors
/// - Returns a rename, restore or removal error other than `NotFound`.
fn sweep_json_candidate(path: &Path, now_secs: u64) -> std::io::Result<()> {
    quarantine_entry(path)?.map_or(Ok(()), |quarantine| {
        settle_quarantined(&quarantine, path, now_secs)
    })
}

/// What: Atomically move an entry file to a unique, sweep-owned name.
///
/// Inputs:
/// - `path`: Entry path
///
/// Output:
/// - `Some(quarantine_path)` (`<stem>.<pid>-<n>.sweep` next to `path`), or `None` when
///   `path` no longer exists
///
/// Details:
/// - Same-directory rename, so the move is atomic and keeps the file's mtime.
///
/// # Errors
/// - Returns a rename error other than `NotFound`.
fn quarantine_entry(path: &Path) -> std::io::Result<Option<PathBuf>> {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let quarantine = path.with_file_name(format!(
        "{stem}.{}-{counter}.{SWEEP_QUARANTINE_EXTENSION}",
        std::process::id()
    ));
    match fs::rename(path, &quarantine) {
        Ok(()) => Ok(Some(quarantine)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// What: Re-check a quarantined entry, put it back if it is live, then drop the quarantine name.
///
/// Inputs:
/// - `quarantine`: Sweep-owned name from `quarantine_entry`
/// - `path`: Original entry path
/// - `now_secs`: Current Unix seconds
///
/// Output:
/// - `Ok(())` when the quarantine name is gone and a live entry is back (or a newer one won)
///
/// Details:
/// - Expired or unparseable: the quarantined file is deleted.
/// - Live or unreadable: restored with `restore_without_replacing`, so an entry written
///   to `path` after the quarantine rename is never overwritten.
/// - If the restore fails, the quarantine file is kept; the stale-file cleanup removes it
///   after `STALE_TEMP_AGE`.
///
/// # Errors
/// - Returns a restore or removal error other than `NotFound`.
fn settle_quarantined(quarantine: &Path, path: &Path, now_secs: u64) -> std::io::Result<()> {
    if !entry_is_removable(quarantine, now_secs) {
        restore_without_replacing(quarantine, path)?;
    }
    remove_ignoring_missing(quarantine)
}

/// What: Make a quarantined entry visible at `path` again unless something is already there.
///
/// Inputs:
/// - `quarantine`: Sweep-owned name
/// - `path`: Original entry path
///
/// Output:
/// - `Ok(())` when the entry is back, `path` already holds a newer entry, or the quarantine
///   file is gone (an explicit `clear` or invalidation removed it)
///
/// Details:
/// - `hard_link` fails with `AlreadyExists` instead of replacing, which makes "restore
///   only if absent" atomic. The caller removes the quarantine name afterwards.
/// - On filesystems without hard links it falls back to an existence check plus rename.
///   That fallback can only replace a newer live entry with an older live one that
///   raced into the gap; it never publishes expired data.
///
/// # Errors
/// - Returns the fallback's metadata or rename error.
fn restore_without_replacing(quarantine: &Path, path: &Path) -> std::io::Result<()> {
    match fs::hard_link(quarantine, path) {
        Ok(()) => Ok(()),
        Err(error) if matches!(error.kind(), ErrorKind::AlreadyExists | ErrorKind::NotFound) => {
            Ok(())
        }
        Err(_) => match fs::symlink_metadata(path) {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => fs::rename(quarantine, path),
            Err(error) => Err(error),
        },
    }
}

/// What: Remove a file, treating "not found" as success.
///
/// Inputs:
/// - `path`: File to remove
///
/// Output:
/// - `Ok(())` when the file is gone
///
/// Details:
/// - Another process may have removed the file first.
///
/// # Errors
/// - Returns any removal error other than `NotFound`.
fn remove_ignoring_missing(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

impl<K, V> Cache<K, V> for DiskCache
where
    K: AsRef<str>,
    V: Clone + Serialize + for<'de> Deserialize<'de>,
{
    /// What: Get a value from the disk cache.
    ///
    /// Inputs:
    /// - `key`: Cache key to look up
    ///
    /// Output:
    /// - `Option<V>` containing cached value if found and not expired, `None` otherwise
    ///
    /// Details:
    /// - Returns a value only when the file's stored key equals `key`
    /// - Removes the file when it has expired
    fn get(&self, key: &K) -> Option<V> {
        self.get_with_remaining_ttl(key.as_ref())
            .map(|(value, _)| value)
    }

    /// What: Store a value in the disk cache.
    ///
    /// Inputs:
    /// - `key`: Cache key
    /// - `value`: Value to cache
    /// - `ttl`: Time-to-live duration
    ///
    /// Output:
    /// - `Result<(), CacheError>` indicating success or failure
    ///
    /// Details:
    /// - Serializes value to JSON and stores it with the full key, timestamp and TTL
    /// - Writes a unique temp file, then renames it over the entry
    /// - Every `DISK_SWEEP_INTERVAL_WRITES` successful writes (the first included) sweep
    ///   expired files
    fn set(&self, key: &K, value: &V, ttl: Duration) -> Result<(), CacheError> {
        let key = key.as_ref();
        let path = self.get_file_path(key);
        let data =
            serde_json::to_string(value).map_err(|e| CacheError::Serialization(e.to_string()))?;

        let cached_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| CacheError::Other(format!("System time error: {e}")))?;

        let entry = DiskCacheEntry {
            key: Some(key.to_owned()),
            data,
            cached_at: cached_at.as_secs(),
            ttl_seconds: ttl.as_secs(),
        };

        let json =
            serde_json::to_string(&entry).map_err(|e| CacheError::Serialization(e.to_string()))?;
        Self::write_atomically(&path, json.as_bytes())?;

        if self
            .writes_since_sweep
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(DISK_SWEEP_INTERVAL_WRITES)
        {
            self.sweep_expired();
        }
        Ok(())
    }

    /// What: Invalidate a specific cache entry.
    ///
    /// Inputs:
    /// - `key`: Cache key to invalidate
    ///
    /// Output:
    /// - `Result<(), CacheError>` indicating success or failure
    ///
    /// Details:
    /// - Removes the cache file from disk
    /// - A missing file is success
    fn invalidate(&self, key: &K) -> Result<(), CacheError> {
        remove_ignoring_missing(&self.get_file_path(key.as_ref())).map_err(CacheError::Io)
    }

    /// What: Clear all entries from the disk cache.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Result<(), CacheError>` indicating success or failure
    ///
    /// Details:
    /// - Removes all `.json`, `.tmp` and `.sweep` files from the four subdirectories,
    ///   regardless of age
    /// - Missing subdirectories are skipped; continues past errors and returns the first
    fn clear(&self) -> Result<(), CacheError> {
        let mut first_error = None;
        for subdir in SUBDIRS {
            self.remove_files_where(
                subdir,
                |path| {
                    has_extension(path, "json")
                        || has_extension(path, "tmp")
                        || has_extension(path, SWEEP_QUARANTINE_EXTENSION)
                },
                &mut |_, error| {
                    first_error.get_or_insert(error);
                },
            );
        }
        first_error.map_or(Ok(()), |error| Err(CacheError::Io(error)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    // Allow unwrap in test helper - test setup failures should panic
    #[allow(clippy::unwrap_used)]
    fn create_test_cache() -> (DiskCache, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let cache_dir = temp_dir.path().join("cache");
        fs::create_dir_all(&cache_dir).unwrap();
        for subdir in ["search", "info", "comments", "pkgbuild"] {
            fs::create_dir_all(cache_dir.join(subdir)).unwrap();
        }

        // Create a DiskCache with the test directory
        let cache = DiskCache::with_dir(cache_dir);

        (cache, temp_dir)
    }

    // Allow unwrap in tests - test failures should panic
    #[allow(clippy::unwrap_used)]
    #[test]
    fn test_disk_cache_get_set() {
        let (cache, _temp_dir) = create_test_cache();
        let key = "test_key".to_string();
        let value = "test_value".to_string();

        // Initially empty
        assert!(<DiskCache as Cache<String, String>>::get(&cache, &key).is_none());

        // Set value
        <DiskCache as Cache<String, String>>::set(&cache, &key, &value, Duration::from_mins(1))
            .unwrap();

        // Get value
        let retrieved = <DiskCache as Cache<String, String>>::get(&cache, &key);
        assert_eq!(retrieved, Some(value));
    }

    // Allow unwrap in tests - test failures should panic
    #[allow(clippy::unwrap_used)]
    #[test]
    fn test_disk_cache_invalidate() {
        let (cache, _temp_dir) = create_test_cache();
        let key = "test_key".to_string();
        let value = "test_value".to_string();

        <DiskCache as Cache<String, String>>::set(&cache, &key, &value, Duration::from_mins(1))
            .unwrap();
        assert!(<DiskCache as Cache<String, String>>::get(&cache, &key).is_some());

        <DiskCache as Cache<String, String>>::invalidate(&cache, &key).unwrap();
        assert!(<DiskCache as Cache<String, String>>::get(&cache, &key).is_none());
    }

    // Allow unwrap in tests - test failures should panic
    #[allow(clippy::unwrap_used)]
    #[test]
    fn test_disk_cache_clear() {
        let (cache, _temp_dir) = create_test_cache();
        let value = "test_value".to_string();

        <DiskCache as Cache<String, String>>::set(
            &cache,
            &"key1".to_string(),
            &value,
            Duration::from_mins(1),
        )
        .unwrap();
        <DiskCache as Cache<String, String>>::set(
            &cache,
            &"key2".to_string(),
            &value,
            Duration::from_mins(1),
        )
        .unwrap();

        <DiskCache as Cache<String, String>>::clear(&cache).unwrap();

        assert!(<DiskCache as Cache<String, String>>::get(&cache, &"key1".to_string()).is_none());
        assert!(<DiskCache as Cache<String, String>>::get(&cache, &"key2".to_string()).is_none());
    }

    #[test]
    /// What: SOL-V-01 reproduction: disk expiry does not overflow for huge TTLs.
    ///
    /// Inputs:
    /// - Entry cached now with `ttl_seconds = u64::MAX`; entry from 1970 with TTL 1 s.
    ///
    /// Output:
    /// - The huge-TTL entry is not expired; the old entry is expired.
    ///
    /// Details:
    /// - 0.3.0 computed `cached_at + ttl_seconds`, panicking in debug and wrapping
    ///   (expired immediately) in release.
    fn disk_huge_ttl_is_not_expired() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        assert!(!expired_at(now, u64::MAX, now));
        assert!(expired_at(0, 1, now));
    }
}

#[cfg(test)]
mod correctness_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tempfile::TempDir;

    /// What: Create a temp directory with the four cache subdirectories and a cache on it.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `(DiskCache, TempDir)`; keep the `TempDir` alive for the test's duration.
    ///
    /// Details:
    /// - Never touches the user's cache directory.
    fn temp_cache() -> (DiskCache, TempDir) {
        let temp = TempDir::new().expect("temp dir");
        for subdir in ["search", "info", "comments", "pkgbuild"] {
            fs::create_dir_all(temp.path().join(subdir)).expect("subdir");
        }
        (DiskCache::with_dir(temp.path().to_path_buf()), temp)
    }

    /// What: Read a string value through the `Cache` trait.
    ///
    /// Inputs:
    /// - `cache`: Disk cache; `key`: full cache key.
    ///
    /// Output:
    /// - Cached string, or `None` on a miss.
    ///
    /// Details:
    /// - Spells out the trait call once so tests stay readable.
    fn get_str(cache: &DiskCache, key: &str) -> Option<String> {
        <DiskCache as Cache<String, String>>::get(cache, &key.to_string())
    }

    /// What: Store a string value through the `Cache` trait.
    ///
    /// Inputs:
    /// - `cache`: Disk cache; `key`: full cache key; `value`: value; `ttl`: lifetime.
    ///
    /// Output:
    /// - Result of `Cache::set`.
    ///
    /// Details:
    /// - Spells out the trait call once so tests stay readable.
    fn set_str(cache: &DiskCache, key: &str, value: &str, ttl: Duration) -> Result<(), CacheError> {
        <DiskCache as Cache<String, String>>::set(cache, &key.to_string(), &value.to_string(), ttl)
    }

    #[test]
    /// What: SOL-08: `set` must not write into or rename a temp file it did not create.
    ///
    /// Inputs:
    /// - A foreign `pkgbuild/race.tmp` holding `sentinel`.
    ///
    /// Output:
    /// - The foreign temp file is untouched and the new value is readable.
    ///
    /// Details:
    /// - 0.3.0 wrote to `<name>.tmp` for every writer, so this deterministically fails there.
    fn set_does_not_consume_foreign_temp_file() {
        let (cache, temp) = temp_cache();
        let foreign = temp.path().join("pkgbuild").join("race.tmp");
        fs::write(&foreign, "sentinel").expect("seed temp");
        set_str(&cache, "pkgbuild:race", "v", Duration::from_mins(5)).expect("set");
        assert_eq!(
            fs::read_to_string(&foreign).ok().as_deref(),
            Some("sentinel")
        );
        assert_eq!(get_str(&cache, "pkgbuild:race").as_deref(), Some("v"));
    }

    #[test]
    /// What: W07-R1-1: entries for an empty key suffix use `_e.json` and are cleared and swept.
    ///
    /// Inputs:
    /// - One entry for each of `search:`, `info:`, `comments:`, `pkgbuild:`.
    ///
    /// Output:
    /// - Each path ends in `_e.json` with extension `json`; set/get round-trips; a fresh
    ///   cache misses every key after `clear()`; an expired `_e.json` is swept.
    ///
    /// Details:
    /// - 0.3.0 wrote `<subdir>/.json`, which has no extension and survived `clear()`.
    fn empty_suffix_entries_are_cleared_and_swept() {
        let (cache, temp) = temp_cache();
        for key in ["search:", "info:", "comments:", "pkgbuild:"] {
            let path = cache.get_file_path(key);
            assert!(path.ends_with("_e.json"), "{}", path.display());
            assert_eq!(path.extension(), Some(OsStr::new("json")));
            set_str(&cache, key, "v", Duration::from_mins(5)).expect("set");
            assert_eq!(get_str(&cache, key).as_deref(), Some("v"), "{key}");
        }
        <DiskCache as Cache<String, String>>::clear(&cache).expect("clear");
        let fresh = DiskCache::with_dir(temp.path().to_path_buf());
        for key in ["search:", "info:", "comments:", "pkgbuild:"] {
            assert_eq!(get_str(&fresh, key), None, "{key} survived clear()");
        }
        let expired = temp.path().join("info").join("_e.json");
        fs::write(
            &expired,
            r#"{"key":"info:","data":"\"v\"","cached_at":1,"ttl_seconds":1}"#,
        )
        .expect("seed");
        fresh.sweep_expired();
        assert!(!expired.exists(), "expired _e.json was not swept");
    }

    #[test]
    /// What: The filename encoder escapes every byte outside `[a-z0-9-]` (and a leading `.`).
    ///
    /// Inputs:
    /// - Hand-picked key parts.
    ///
    /// Output:
    /// - Hand-computed hex escapes of each UTF-8 byte.
    ///
    /// Details:
    /// - `_` = 0x5F, `+` = 0x2B, `@` = 0x40, space = 0x20, `,` = 0x2C, `Y` = 0x59,
    ///   `ü` = 0xC3 0xBC, `.` = 0x2E.
    fn encode_key_part_examples() {
        let cases = [
            ("yay", "yay"),
            ("pkg_name", "pkg_5Fname"),
            ("pkg+name", "pkg_2Bname"),
            ("pkg@name", "pkg_40name"),
            ("foo bar", "foo_20bar"),
            ("a,b", "a_2Cb"),
            ("Yay", "_59ay"),
            ("ü", "_C3_BC"),
            (".hidden", "_2Ehidden"),
            ("a.b", "a.b"),
            ("", ""),
        ];
        for (input, expected) in cases {
            assert_eq!(encode_key_part(input), expected, "{input:?}");
        }
    }

    #[test]
    /// What: Distinct keys map to distinct `.json` paths.
    ///
    /// Inputs:
    /// - Keys that collided in 0.3.0, an unprefixed key and a 300-character key.
    ///
    /// Output:
    /// - Five different paths; the unprefixed key uses `search/_kfoo.json`; the long one
    ///   uses an `_h` hash name.
    ///
    /// Details:
    /// - The stored-key check is the second line of defence; this checks the first.
    fn file_paths_are_distinct_for_distinct_keys() {
        let (cache, temp) = temp_cache();
        let long_key = format!("search:{}", "x".repeat(300));
        let keys = [
            "pkgbuild:pkg_name",
            "pkgbuild:pkg+name",
            "search:foo",
            "foo",
            long_key.as_str(),
        ];
        let paths: Vec<PathBuf> = keys.iter().map(|key| cache.get_file_path(key)).collect();
        let unique: std::collections::HashSet<&PathBuf> = paths.iter().collect();
        assert_eq!(unique.len(), keys.len(), "{paths:?}");
        assert!(paths.iter().all(|path| has_extension(path, "json")));
        assert_eq!(paths[3], temp.path().join("search").join("_kfoo.json"));
        let long_name = paths[4]
            .file_name()
            .and_then(OsStr::to_str)
            .expect("utf-8 name");
        assert!(long_name.starts_with("_h"), "{long_name}");
        assert_eq!(long_name.len(), "_h".len() + 16 + ".json".len());
    }

    #[test]
    /// What: Two temp files for the same entry get different names in the same directory.
    ///
    /// Inputs:
    /// - Two `create_unique_temp` calls for `pkgbuild/yay.json`.
    ///
    /// Output:
    /// - Different paths, both `.tmp`, both next to the entry.
    ///
    /// Details:
    /// - Same-directory placement keeps the rename atomic.
    fn unique_temp_names_differ() {
        let (_, temp) = temp_cache();
        let target = temp.path().join("pkgbuild").join("yay.json");
        let (first, _first_file) = create_unique_temp(&target).expect("first temp");
        let (second, _second_file) = create_unique_temp(&target).expect("second temp");
        assert_ne!(first, second);
        for path in [&first, &second] {
            assert!(has_extension(path, "tmp"), "{}", path.display());
            assert_eq!(path.parent(), target.parent());
        }
    }

    #[test]
    /// What: Remaining lifetime arithmetic.
    ///
    /// Inputs:
    /// - `(cached_at, ttl, now)` triples around the expiry and a saturating case.
    ///
    /// Output:
    /// - 30 s before expiry gives 30 s; at or after expiry gives zero; saturation gives
    ///   `u64::MAX` seconds.
    ///
    /// Details:
    /// - Pure function; no clock involved.
    fn remaining_ttl_cases() {
        assert_eq!(
            remaining_ttl(100, 50, Duration::from_secs(120)),
            Duration::from_secs(30)
        );
        assert_eq!(
            remaining_ttl(100, 50, Duration::from_secs(150)),
            Duration::ZERO
        );
        assert_eq!(
            remaining_ttl(100, 50, Duration::from_secs(200)),
            Duration::ZERO
        );
        assert_eq!(
            remaining_ttl(u64::MAX - 1, 10, Duration::ZERO),
            Duration::from_secs(u64::MAX)
        );
    }

    #[test]
    /// What: The sweep keeps live and unexpired legacy entries and removes unparseable ones.
    ///
    /// Inputs:
    /// - A live keyed entry, a keyless unexpired entry and a `.json` file with invalid JSON.
    ///
    /// Output:
    /// - Only the invalid file is removed.
    ///
    /// Details:
    /// - Keyless files belong to a 0.3.0 process that may share the directory.
    fn sweep_keeps_live_and_legacy_unexpired() {
        let (cache, temp) = temp_cache();
        set_str(&cache, "search:live", "v", Duration::from_mins(5)).expect("set");
        let dir = temp.path().join("search");
        let now = now_since_epoch().as_secs();
        let legacy = dir.join("legacy.json");
        fs::write(
            &legacy,
            format!(r#"{{"data":"\"v\"","cached_at":{now},"ttl_seconds":3600}}"#),
        )
        .expect("seed legacy");
        let broken = dir.join("broken.json");
        fs::write(&broken, "{not json").expect("seed broken");
        cache.sweep_expired();
        assert!(cache.get_file_path("search:live").exists());
        assert!(legacy.exists(), "unexpired legacy entry was swept");
        assert!(!broken.exists(), "unparseable entry was kept");
    }

    #[test]
    /// What: The sweep removes only temp files older than `STALE_TEMP_AGE`.
    ///
    /// Inputs:
    /// - One `.tmp` file with mtime an hour ago and one fresh `.tmp` file.
    ///
    /// Output:
    /// - The old one is removed; the fresh one (another writer's in-flight file) stays.
    ///
    /// Details:
    /// - Uses `File::set_modified`, so the test does not sleep.
    fn sweep_removes_only_stale_temp_files() {
        let (cache, temp) = temp_cache();
        let dir = temp.path().join("comments");
        let stale = dir.join("old.1-1.tmp");
        let fresh = dir.join("new.1-2.tmp");
        fs::write(&fresh, "x").expect("fresh temp");
        let file = File::create(&stale).expect("stale temp");
        let hour_ago = SystemTime::now()
            .checked_sub(Duration::from_hours(1))
            .expect("time an hour ago");
        file.set_modified(hour_ago).expect("set mtime");
        drop(file);
        cache.sweep_expired();
        assert!(!stale.exists(), "stale temp file was kept");
        assert!(fresh.exists(), "fresh temp file was removed");
    }

    #[test]
    /// What: Sweeps run once every `DISK_SWEEP_INTERVAL_WRITES` writes.
    ///
    /// Inputs:
    /// - An expired file seeded after the first (sweeping) write.
    ///
    /// Output:
    /// - The file survives the next `interval - 1` writes and is gone after one more.
    ///
    /// Details:
    /// - Asserts the cadence, not timing.
    fn sweep_runs_every_interval() {
        let (cache, temp) = temp_cache();
        set_str(&cache, "search:first", "v", Duration::from_mins(5)).expect("set");
        let expired = temp.path().join("pkgbuild").join("gone.json");
        fs::write(
            &expired,
            r#"{"key":"pkgbuild:gone","data":"\"v\"","cached_at":1,"ttl_seconds":1}"#,
        )
        .expect("seed");
        for index in 1..DISK_SWEEP_INTERVAL_WRITES {
            set_str(
                &cache,
                &format!("search:k{index}"),
                "v",
                Duration::from_mins(5),
            )
            .expect("set");
        }
        assert!(expired.exists(), "swept before the interval elapsed");
        set_str(&cache, "search:last", "v", Duration::from_mins(5)).expect("set");
        assert!(!expired.exists(), "not swept at the interval");
    }

    #[test]
    /// What: SOL-08 regression guard: concurrent writers of one key never publish a mixed file.
    ///
    /// Inputs:
    /// - Two writers (64-byte and 200 000-byte values), 300 writes each, one reader.
    ///
    /// Output:
    /// - No write errors and no corrupt reads.
    ///
    /// Details:
    /// - Race test; may pass on the old code at these counts. The deterministic
    ///   failing-first test is `set_does_not_consume_foreign_temp_file`.
    fn sol08_concurrent_writers_same_key() {
        let (_, temp) = temp_cache();
        let dir = temp.path().to_path_buf();
        let stop = Arc::new(AtomicBool::new(false));
        let write_errors = Arc::new(AtomicUsize::new(0));
        let corrupt_reads = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for (writer, size) in [(0usize, 64usize), (1, 200_000)] {
            let cache = DiskCache::with_dir(dir.clone());
            let write_errors = Arc::clone(&write_errors);
            handles.push(std::thread::spawn(move || {
                let value = format!("{writer}").repeat(size);
                for _ in 0..300 {
                    if set_str(&cache, "pkgbuild:race", &value, Duration::from_mins(5)).is_err() {
                        write_errors.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }));
        }
        let reader = {
            let stop = Arc::clone(&stop);
            let corrupt = Arc::clone(&corrupt_reads);
            let path = dir.join("pkgbuild").join("race.json");
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    if let Ok(content) = fs::read_to_string(&path) {
                        let ok = serde_json::from_str::<DiskCacheEntry>(&content)
                            .ok()
                            .and_then(|e| serde_json::from_str::<String>(&e.data).ok())
                            .is_some_and(|v| {
                                v.chars().all(|c| c == '0') || v.chars().all(|c| c == '1')
                            });
                        if !ok {
                            corrupt.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            })
        };
        for handle in handles {
            handle.join().expect("writer");
        }
        stop.store(true, Ordering::Relaxed);
        reader.join().expect("reader");
        assert_eq!(
            (
                write_errors.load(Ordering::Relaxed),
                corrupt_reads.load(Ordering::Relaxed)
            ),
            (0, 0)
        );
    }
    #[test]
    /// What: W07-I1-1: a sweep must not delete a live entry published after its expiry check.
    ///
    /// Inputs:
    /// - An expired `search/refresh.json`; the sweep's check runs, then a real
    ///   `DiskCache::set` publishes a fresh value, then the sweep acts on its decision.
    ///
    /// Output:
    /// - The fresh value is still readable afterwards.
    ///
    /// Details:
    /// - Deterministic port of the reviewer's interleaving: the check and the action are
    ///   called in sequence with the write in between.
    fn sweep_keeps_live_replacement_published_after_check() {
        let (cache, temp) = temp_cache();
        let path = cache.get_file_path("search:refresh");
        fs::write(
            &path,
            r#"{"key":"search:refresh","data":"\"old\"","cached_at":1,"ttl_seconds":1}"#,
        )
        .expect("seed");
        let now = now_since_epoch().as_secs();
        assert!(should_sweep(&path, now), "seed must be a sweep candidate");
        let writer = DiskCache::with_dir(temp.path().to_path_buf());
        set_str(&writer, "search:refresh", "fresh", Duration::from_hours(1)).expect("set");
        sweep_json_candidate(&path, now).expect("sweep action");
        assert_eq!(
            get_str(&cache, "search:refresh").as_deref(),
            Some("fresh"),
            "sweep deleted an unexpired replacement"
        );
    }
    /// What: List the `.sweep` quarantine files left in one subdirectory.
    ///
    /// Inputs:
    /// - `dir`: Subdirectory path
    ///
    /// Output:
    /// - Paths with the quarantine extension
    ///
    /// Details:
    /// - Lets the sweep tests assert that no quarantine name is left behind.
    fn quarantine_files(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| entry.expect("dir entry").path())
            .filter(|path| has_extension(path, SWEEP_QUARANTINE_EXTENSION))
            .collect()
    }

    /// What: Publish raw entry text at `path` the way a writer does, by rename.
    ///
    /// Inputs:
    /// - `path`: Entry path; `content`: file text
    ///
    /// Output: None
    ///
    /// Details:
    /// - A rename gives `path` a new inode, like `DiskCache::set`.
    fn publish_raw(path: &Path, content: &str) {
        let (temp_path, mut file) = create_unique_temp(path).expect("temp");
        file.write_all(content.as_bytes()).expect("write");
        drop(file);
        fs::rename(temp_path, path).expect("rename");
    }

    #[test]
    /// What: W07-I1-1: a replacement that is itself expired is still removed.
    ///
    /// Inputs:
    /// - Expired entry; after the pre-check another expired entry is renamed onto the path.
    ///
    /// Output:
    /// - The path is gone and no quarantine file remains.
    ///
    /// Details:
    /// - The re-check on the quarantined inode decides, not the stale pre-check.
    fn sweep_removes_expired_replacement() {
        let (_, temp) = temp_cache();
        let path = temp.path().join("search").join("refresh.json");
        publish_raw(
            &path,
            r#"{"key":"search:refresh","data":"\"old\"","cached_at":1,"ttl_seconds":1}"#,
        );
        let now = now_since_epoch().as_secs();
        assert!(should_sweep(&path, now));
        publish_raw(
            &path,
            r#"{"key":"search:refresh","data":"\"also old\"","cached_at":2,"ttl_seconds":1}"#,
        );
        sweep_json_candidate(&path, now).expect("sweep action");
        assert!(!path.exists(), "expired replacement was kept");
        assert_eq!(
            quarantine_files(&temp.path().join("search")),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    /// What: W07-I1-1: an unparseable entry is removed through the quarantine path.
    ///
    /// Inputs:
    /// - A `.json` file holding invalid JSON.
    ///
    /// Output:
    /// - The file is gone and no quarantine file remains.
    ///
    /// Details:
    /// - Unparseable files can never be served, so they are not restored.
    fn sweep_removes_unparseable_candidate() {
        let (_, temp) = temp_cache();
        let path = temp.path().join("info").join("broken.json");
        fs::write(&path, "{not json").expect("seed");
        let now = now_since_epoch().as_secs();
        assert!(should_sweep(&path, now));
        sweep_json_candidate(&path, now).expect("sweep action");
        assert!(!path.exists(), "unparseable entry was kept");
        assert_eq!(
            quarantine_files(&temp.path().join("info")),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    /// What: W07-I1-1: an entry published after the quarantine rename wins over the restore.
    ///
    /// Inputs:
    /// - A live `older` entry held aside under a quarantine name, then a `newer` value
    ///   written with `DiskCache::set` before the sweep settles.
    ///
    /// Output:
    /// - Readers get `newer`; the quarantine file is gone.
    ///
    /// Details:
    /// - Calls `quarantine_entry` and `settle_quarantined` separately to force the order.
    fn sweep_restore_never_overwrites_newer_entry() {
        let (cache, temp) = temp_cache();
        set_str(&cache, "search:refresh", "older", Duration::from_hours(1)).expect("set");
        let path = cache.get_file_path("search:refresh");
        let quarantine = quarantine_entry(&path)
            .expect("quarantine")
            .expect("entry existed");
        assert_eq!(get_str(&cache, "search:refresh"), None);
        set_str(&cache, "search:refresh", "newer", Duration::from_hours(1)).expect("set");
        settle_quarantined(&quarantine, &path, now_since_epoch().as_secs()).expect("settle");
        assert_eq!(get_str(&cache, "search:refresh").as_deref(), Some("newer"));
        assert_eq!(
            quarantine_files(&temp.path().join("search")),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    /// What: W07-I1-1: a live quarantined entry with nothing at its path is put back.
    ///
    /// Inputs:
    /// - A live entry moved to its quarantine name.
    ///
    /// Output:
    /// - The value is readable again and the quarantine file is gone.
    ///
    /// Details:
    /// - Covers the restore branch without a competing writer.
    fn sweep_restores_live_quarantined_entry() {
        let (cache, temp) = temp_cache();
        set_str(&cache, "info:yay", "v", Duration::from_hours(1)).expect("set");
        let path = cache.get_file_path("info:yay");
        let quarantine = quarantine_entry(&path)
            .expect("quarantine")
            .expect("entry existed");
        settle_quarantined(&quarantine, &path, now_since_epoch().as_secs()).expect("settle");
        assert_eq!(get_str(&cache, "info:yay").as_deref(), Some("v"));
        assert_eq!(
            quarantine_files(&temp.path().join("info")),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    /// What: W07-I1-1: quarantine files left by a crashed sweep are removed after `STALE_TEMP_AGE`.
    ///
    /// Inputs:
    /// - A live-content `.sweep` file with mtime an hour ago and a fresh one.
    ///
    /// Output:
    /// - The old one is removed and not restored; the fresh one (another sweep's
    ///   in-flight file) stays.
    ///
    /// Details:
    /// - Age decides, as for `.tmp`, so a leftover never resurrects an entry.
    fn sweep_removes_only_stale_quarantine_files() {
        let (cache, temp) = temp_cache();
        let dir = temp.path().join("search");
        let now = now_since_epoch().as_secs();
        let content =
            format!(r#"{{"key":"search:x","data":"\"v\"","cached_at":{now},"ttl_seconds":3600}}"#);
        let stale = dir.join("x.1-1.sweep");
        let fresh = dir.join("x.1-2.sweep");
        fs::write(&stale, &content).expect("stale");
        fs::write(&fresh, &content).expect("fresh");
        let hour_ago = SystemTime::now()
            .checked_sub(Duration::from_hours(1))
            .expect("time an hour ago");
        let file = OpenOptions::new().write(true).open(&stale).expect("open");
        file.set_modified(hour_ago).expect("set mtime");
        drop(file);
        cache.sweep_expired();
        assert!(!stale.exists(), "stale quarantine file was kept");
        assert!(fresh.exists(), "fresh quarantine file was removed");
        assert!(!dir.join("x.json").exists(), "quarantine file was restored");
    }

    #[test]
    /// What: Explicit deletes also reach entries a sweep holds under a quarantine name.
    ///
    /// Inputs:
    /// - Two quarantined entries; `invalidate_matching` for one key, then `clear`.
    ///
    /// Output:
    /// - The matching one goes first, the other with `clear`; settling a removed one
    ///   restores nothing.
    ///
    /// Details:
    /// - Keeps an invalidated entry from being put back by a concurrent sweep.
    fn explicit_deletes_remove_quarantined_entries() {
        let (cache, temp) = temp_cache();
        set_str(&cache, "info:yay", "v", Duration::from_hours(1)).expect("set");
        set_str(&cache, "info:paru", "v", Duration::from_hours(1)).expect("set");
        let yay = cache.get_file_path("info:yay");
        let paru = cache.get_file_path("info:paru");
        let yay_q = quarantine_entry(&yay).expect("q").expect("existed");
        let paru_q = quarantine_entry(&paru).expect("q").expect("existed");
        cache
            .invalidate_matching("info", |key| key == "info:yay")
            .expect("invalidate");
        assert!(!yay_q.exists());
        assert!(paru_q.exists());
        settle_quarantined(&yay_q, &yay, now_since_epoch().as_secs()).expect("settle");
        assert_eq!(
            get_str(&cache, "info:yay"),
            None,
            "invalidated entry came back"
        );
        <DiskCache as Cache<String, String>>::clear(&cache).expect("clear");
        assert_eq!(
            quarantine_files(&temp.path().join("info")),
            Vec::<PathBuf>::new()
        );
    }
}
