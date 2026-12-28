//! Index persistence functions for loading and saving the official package index.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{ArchToolkitError, Result};
use crate::types::index::OfficialIndex;

/// What: Load an official package index from a JSON file on disk.
///
/// Inputs:
/// - `path`: File path to read the JSON index from.
///
/// Output:
/// - Returns `Ok(OfficialIndex)` with the deserialized index on success.
/// - Returns `Err(ArchToolkitError::Io)` if the file cannot be read.
/// - Returns `Err(ArchToolkitError::Json)` if the content is not valid index JSON.
///
/// Details:
/// - Rebuilds the `name_to_idx` `HashMap` after deserialization so O(1) name
///   lookups via `get()` work immediately.
/// - The name map is rebuilt with `OfficialIndex::rebuild_name_index`, so duplicate names
///   resolve last-wins; rebuild with `OfficialIndex::from_packages(loaded.pkgs)` for
///   first-wins (pacman repository order).
/// - Unlike Pacsea's original implementation, errors are propagated instead of
///   silently ignored; callers decide how to handle a missing or corrupt index.
///
/// # Errors
///
/// Returns an error if the file cannot be read or the JSON cannot be parsed.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::load_from_disk;
/// use std::path::Path;
///
/// let index = load_from_disk(Path::new("official_index.json"))?;
/// println!("Loaded {} packages", index.pkgs.len());
/// # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
/// ```
pub fn load_from_disk(path: &Path) -> Result<OfficialIndex> {
    tracing::debug!(path = %path.display(), "Loading official index from disk");
    let content = std::fs::read_to_string(path)
        .map_err(|e| ArchToolkitError::io(path.display().to_string(), e))?;
    let mut index: OfficialIndex = serde_json::from_str(&content)?;
    index.rebuild_name_index();
    tracing::debug!(
        path = %path.display(),
        package_count = index.pkgs.len(),
        "Successfully loaded official index"
    );
    Ok(index)
}

/// What: Load an official package index from disk, tolerating missing or corrupt files.
///
/// Inputs:
/// - `path`: File path to read the JSON index from.
///
/// Output:
/// - The deserialized index, or an empty `OfficialIndex` when the file is
///   missing, unreadable, or not valid index JSON.
///
/// Details:
/// - Convenience wrapper over [`load_from_disk`] for resilient startup paths
///   (Pacsea's original semantics): a corrupt cache should trigger a fresh
///   fetch, not a startup error. The failure reason is logged at debug level.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::{
///     IndexFetchOptions, detect_enabled_repos, fetch_official_index_with,
///     load_from_disk_or_default,
/// };
/// use std::path::Path;
///
/// let mut index = load_from_disk_or_default(Path::new("official_index.json"));
/// if index.pkgs.is_empty() {
///     index = fetch_official_index_with(&detect_enabled_repos(), &IndexFetchOptions::new())?.index;
/// }
/// # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
/// ```
#[must_use]
pub fn load_from_disk_or_default(path: &Path) -> OfficialIndex {
    load_from_disk(path).unwrap_or_else(|e| {
        tracing::debug!(
            path = %path.display(),
            error = %e,
            "Failed to load official index; returning empty index"
        );
        OfficialIndex::default()
    })
}

/// What: Persist an official package index to a JSON file on disk.
///
/// Inputs:
/// - `index`: The index to serialize and write.
/// - `path`: File path to write the JSON index to.
///
/// Output:
/// - Returns `Ok(())` on success.
/// - Returns `Err(ArchToolkitError::Io)` if the directory or file cannot be written.
/// - Returns `Err(ArchToolkitError::Json)` if serialization fails.
///
/// Details:
/// - Creates the parent directory if it does not exist.
/// - The derived `name_to_idx` field is skipped during serialization; it is
///   rebuilt on load via `load_from_disk()`.
/// - Logs a warning when saving an empty index, since that usually indicates
///   the index was never populated. Use [`save_to_disk_if_nonempty`] to keep the previous file
///   in that case.
/// - Replaces the file atomically: the JSON goes to a temporary `.{name}.tmp-{pid}-{n}` file in
///   the same directory, which is synced and renamed over the target, so readers see either the
///   old or the new index. The existing file's permissions are kept; its ownership is not (only
///   relevant when running as root). A crash can leave a `.*.tmp-*` file behind.
/// - A symlink is written through: its resolved target is replaced and the link is kept.
/// - Falls back to writing in place when no temporary file can be created (for example a
///   writable file in a read-only directory) or the symlink cannot be resolved (dangling link).
///   In-place writes do not protect the old file if the write fails.
///
/// # Errors
///
/// Returns an error if the parent directory cannot be created, serialization
/// fails, or the file cannot be written or replaced.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::{save_to_disk, OfficialIndex};
/// use std::path::Path;
///
/// let index = OfficialIndex::default();
/// save_to_disk(&index, Path::new("official_index.json"))?;
/// # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
/// ```
pub fn save_to_disk(index: &OfficialIndex, path: &Path) -> Result<()> {
    if index.pkgs.is_empty() {
        tracing::warn!(
            path = %path.display(),
            "Saving empty index to disk"
        );
    }
    let mut json = Vec::with_capacity(index.pkgs.len().saturating_mul(68).saturating_add(16));
    serde_json::to_writer(&mut json, index)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| ArchToolkitError::io(parent.display().to_string(), e))?;
    }
    write_atomically(path, &json)?;
    tracing::debug!(
        path = %path.display(),
        package_count = index.pkgs.len(),
        "Successfully saved official index to disk"
    );
    Ok(())
}

/// What: Save the index atomically unless it is empty, keeping the previous file in that case.
///
/// Inputs:
/// - `index`: Index to persist.
/// - `path`: Destination JSON path.
///
/// Output:
/// - `Ok(true)` when written, `Ok(false)` when `index.pkgs` is empty and nothing was touched.
///
/// Details:
/// - Same write path and errors as [`save_to_disk`]. Use it where an empty index means a failed
///   refresh rather than "no packages".
///
/// # Errors
///
/// Same as [`save_to_disk`].
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::{save_to_disk_if_nonempty, OfficialIndex};
/// use std::path::Path;
///
/// let written = save_to_disk_if_nonempty(&OfficialIndex::default(), Path::new("index.json"))?;
/// assert!(!written);
/// # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
/// ```
pub fn save_to_disk_if_nonempty(index: &OfficialIndex, path: &Path) -> Result<bool> {
    if index.pkgs.is_empty() {
        tracing::debug!(
            path = %path.display(),
            "not saving empty official index; previous file kept"
        );
        return Ok(false);
    }
    save_to_disk(index, path).map(|()| true)
}

/// Counter for temporary file names, unique within the process.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Temporary file names tried before falling back to an in-place write.
const MAX_TEMP_ATTEMPTS: u32 = 8;

/// What: Where a save writes.
///
/// Inputs:
/// - Derived from the caller's path by [`resolve_write_target`].
///
/// Output:
/// - The file to replace atomically, or a path to write in place.
///
/// Details:
/// - None.
#[derive(Debug, PartialEq, Eq)]
enum WriteTarget {
    /// Replace this (non-symlink) file through a temporary file and rename.
    Atomic(PathBuf),
    /// Write this path directly, following any symlink as `std::fs::write` does.
    InPlace(PathBuf),
}

/// What: Decide where a save writes.
///
/// Inputs:
/// - `path`: Caller's destination.
///
/// Output:
/// - `Atomic(resolved)` for a resolvable symlink, `InPlace(path)` for one that cannot be
///   resolved, `Atomic(path)` otherwise.
///
/// Details:
/// - Renaming over a symlink would replace the link itself, so the link's target is replaced
///   instead. A dangling link is written in place, which creates its target as 0.3.0 did.
fn resolve_write_target(path: &Path) -> WriteTarget {
    let is_symlink =
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink());
    if !is_symlink {
        return WriteTarget::Atomic(path.to_path_buf());
    }
    match std::fs::canonicalize(path) {
        Ok(resolved) => WriteTarget::Atomic(resolved),
        Err(error) => {
            tracing::debug!(
                path = %path.display(),
                "cannot resolve symlink ({error}); writing through it in place"
            );
            WriteTarget::InPlace(path.to_path_buf())
        }
    }
}

/// What: Write `bytes` to `path`, replacing the file atomically where possible.
///
/// Inputs:
/// - `path`: Destination.
/// - `bytes`: Complete file content.
///
/// Output:
/// - `Ok(())` once the content is in place.
///
/// Details:
/// - See [`save_to_disk`] for the fallback rules. After the temporary file exists, any error
///   removes it and is returned; there is no in-place retry, which could truncate the good file.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    let target = match resolve_write_target(path) {
        WriteTarget::InPlace(path) => return write_in_place(&path, bytes),
        WriteTarget::Atomic(target) => target,
    };
    let Some((temp_path, file)) = create_temp_file(&target) else {
        return write_in_place(&target, bytes);
    };
    if let Ok(metadata) = std::fs::metadata(&target)
        && let Err(error) = file.set_permissions(metadata.permissions())
    {
        tracing::debug!(
            path = %temp_path.display(),
            "cannot copy permissions to temporary index file: {error}"
        );
    }
    replace_with(file, &temp_path, &target, bytes).map_err(|error| {
        let _ = std::fs::remove_file(&temp_path);
        ArchToolkitError::io(target.display().to_string(), error)
    })
}

/// What: Fill the temporary file and rename it over the target.
///
/// Inputs:
/// - `file`: Open temporary file.
/// - `temp_path`: Its path.
/// - `target`: File to replace.
/// - `bytes`: Content.
///
/// Output:
/// - `Ok(())` after the rename.
///
/// Details:
/// - Syncs before the rename so a crash cannot leave a renamed but empty file.
fn replace_with(
    mut file: File,
    temp_path: &Path,
    target: &Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(temp_path, target)
}

/// What: Write the whole file in place (0.3.0 behavior).
///
/// Inputs:
/// - `path`: Destination; a symlink is followed.
/// - `bytes`: Content.
///
/// Output:
/// - `Ok(())` or an `Io` error naming `path`.
///
/// Details:
/// - Used only when the atomic path is unavailable.
fn write_in_place(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).map_err(|e| ArchToolkitError::io(path.display().to_string(), e))
}

/// What: Temporary file path next to `target`.
///
/// Inputs:
/// - `target`: File to replace.
/// - `counter`: Unique counter value.
///
/// Output:
/// - `<dir>/.{file name}.tmp-{pid}-{counter}`.
///
/// Details:
/// - Same directory, so the rename stays on one file system.
fn temp_path_for(target: &Path, counter: u64) -> PathBuf {
    let dir = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .map_or_else(|| "index".into(), |name| name.to_string_lossy());
    dir.join(format!(".{name}.tmp-{}-{counter}", std::process::id()))
}

/// What: Create a new temporary file next to `target`.
///
/// Inputs:
/// - `target`: File to replace.
///
/// Output:
/// - The temporary path and open file, or `None` when the caller must write in place.
///
/// Details:
/// - Retries name collisions (leftovers from a crash, PID reuse) up to [`MAX_TEMP_ATTEMPTS`]
///   times. Any other error (such as a read-only directory) gives `None` at once.
fn create_temp_file(target: &Path) -> Option<(PathBuf, File)> {
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let temp_path = temp_path_for(target, TEMP_COUNTER.fetch_add(1, Ordering::Relaxed));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => return Some((temp_path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                tracing::debug!(
                    path = %temp_path.display(),
                    "cannot create temporary index file: {error}; writing in place"
                );
                return None;
            }
        }
    }
    tracing::debug!(
        path = %target.display(),
        "{MAX_TEMP_ATTEMPTS} temporary file names already exist; writing in place"
    );
    None
}

/// What: Next temporary-file counter value (tests only).
///
/// Inputs:
/// - None.
///
/// Output:
/// - The value the next save will try first.
///
/// Details:
/// - Lets T-SON04-8 pre-create a colliding name.
#[cfg(test)]
fn next_temp_counter() -> u64 {
    TEMP_COUNTER.load(Ordering::Relaxed)
}

/// What: Load an official package index from disk asynchronously.
///
/// Inputs:
/// - `path`: File path to read the JSON index from.
///
/// Output:
/// - Returns a future resolving to `Result<OfficialIndex>` (same semantics as `load_from_disk`).
///
/// Details:
/// - Uses `tokio::task::spawn_blocking` to avoid blocking the async runtime on file I/O.
///
/// # Errors
///
/// Returns an error if the blocking task fails, the file cannot be read, or
/// the JSON cannot be parsed.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::load_from_disk_async;
/// use std::path::PathBuf;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let index = load_from_disk_async(PathBuf::from("official_index.json")).await?;
/// println!("Loaded {} packages", index.pkgs.len());
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "index")]
pub async fn load_from_disk_async(path: std::path::PathBuf) -> Result<OfficialIndex> {
    tokio::task::spawn_blocking(move || load_from_disk(&path))
        .await
        .map_err(|e| ArchToolkitError::Parse(format!("Blocking task failed: {e}")))?
}

/// What: Persist an official package index to disk asynchronously.
///
/// Inputs:
/// - `index`: The index to serialize and write (moved into the blocking task).
/// - `path`: File path to write the JSON index to.
///
/// Output:
/// - Returns a future resolving to `Result<()>` (same semantics as `save_to_disk`).
///
/// Details:
/// - Uses `tokio::task::spawn_blocking` to avoid blocking the async runtime on file I/O.
/// - Takes the index by value because the blocking task requires `'static` data;
///   clone before calling if the index is still needed.
///
/// # Errors
///
/// Returns an error if the blocking task fails, the parent directory cannot be
/// created, serialization fails, or the file cannot be written.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::{save_to_disk_async, OfficialIndex};
/// use std::path::PathBuf;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let index = OfficialIndex::default();
/// save_to_disk_async(index, PathBuf::from("official_index.json")).await?;
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "index")]
pub async fn save_to_disk_async(index: OfficialIndex, path: std::path::PathBuf) -> Result<()> {
    tokio::task::spawn_blocking(move || save_to_disk(&index, &path))
        .await
        .map_err(|e| ArchToolkitError::Parse(format!("Blocking task failed: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::index::OfficialPackage;

    fn sample_index() -> OfficialIndex {
        let mut index = OfficialIndex {
            pkgs: vec![
                OfficialPackage {
                    name: "ripgrep".to_string(),
                    repo: "extra".to_string(),
                    arch: "x86_64".to_string(),
                    version: "14.0.0".to_string(),
                    description: "Fast grep".to_string(),
                },
                OfficialPackage {
                    name: "vim".to_string(),
                    repo: "extra".to_string(),
                    arch: "x86_64".to_string(),
                    version: "9.0".to_string(),
                    description: "Text editor".to_string(),
                },
            ],
            name_to_idx: std::collections::HashMap::new(),
        };
        index.rebuild_name_index();
        index
    }

    fn temp_path(tag: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "arch_toolkit_persist_{tag}_{}_{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("System time is before UNIX epoch")
                .as_nanos()
        ));
        path
    }

    #[test]
    /// What: Verify a saved index round-trips through disk unchanged.
    ///
    /// Inputs:
    /// - Sample index with two packages saved to a temp file.
    ///
    /// Output:
    /// - Loaded index has the same packages and a rebuilt name index.
    ///
    /// Details:
    /// - Confirms `name_to_idx` is rebuilt on load so O(1) lookups work.
    fn save_and_load_roundtrip() {
        let index = sample_index();
        let path = temp_path("roundtrip");

        save_to_disk(&index, &path).expect("save should succeed");
        let loaded = load_from_disk(&path).expect("load should succeed");

        assert_eq!(loaded.pkgs, index.pkgs);
        assert_eq!(loaded.name_to_idx.len(), 2);
        let found = loaded.get("RIPGREP");
        assert_eq!(found.map(|p| p.name.as_str()), Some("ripgrep"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    /// What: Verify loading a missing file returns an `Io` error.
    ///
    /// Inputs:
    /// - Path that does not exist on disk.
    ///
    /// Output:
    /// - `Err(ArchToolkitError::Io)` with the path in the message.
    ///
    /// Details:
    /// - Errors are propagated (not silently ignored) so callers can fall back to fetching.
    fn load_missing_file_returns_io_error() {
        let path = temp_path("missing");
        let result = load_from_disk(&path);
        match result {
            Err(ArchToolkitError::Io { path: p, .. }) => {
                assert!(p.contains("arch_toolkit_persist_missing"));
            }
            other => panic!("Expected Io error, got {other:?}"),
        }
    }

    #[test]
    /// What: Verify loading invalid JSON returns a `Json` error.
    ///
    /// Inputs:
    /// - Temp file containing invalid JSON content.
    ///
    /// Output:
    /// - `Err(ArchToolkitError::Json)`.
    ///
    /// Details:
    /// - Corrupt cache files must surface as errors instead of empty indices.
    fn load_invalid_json_returns_json_error() {
        let path = temp_path("invalid");
        std::fs::write(&path, "not valid json {").expect("write should succeed");

        let result = load_from_disk(&path);
        assert!(matches!(result, Err(ArchToolkitError::Json(_))));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    /// What: Verify saving creates missing parent directories.
    ///
    /// Inputs:
    /// - Path with a non-existent parent directory.
    ///
    /// Output:
    /// - Save succeeds and the file exists.
    ///
    /// Details:
    /// - Matches Pacsea behavior of creating parent directories before writing.
    fn save_creates_parent_directories() {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "arch_toolkit_persist_dir_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("System time is before UNIX epoch")
                .as_nanos()
        ));
        let path = dir.join("nested").join("index.json");

        let index = sample_index();
        save_to_disk(&index, &path).expect("save should create parent dirs");
        assert!(path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    /// What: Verify saving an empty index succeeds (with a warning logged).
    ///
    /// Inputs:
    /// - Default (empty) `OfficialIndex`.
    ///
    /// Output:
    /// - Save succeeds and the loaded index is empty.
    ///
    /// Details:
    /// - Empty indices are legal but unusual; they warn rather than fail.
    fn save_empty_index_succeeds() {
        let index = OfficialIndex::default();
        let path = temp_path("empty");

        save_to_disk(&index, &path).expect("save should succeed");
        let loaded = load_from_disk(&path).expect("load should succeed");
        assert!(
            loaded.pkgs.is_empty(),
            "pkgs should be empty, got {:?}",
            loaded.pkgs
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    /// What: Verify the serialized file does not contain the derived name index.
    ///
    /// Inputs:
    /// - Sample index with populated `name_to_idx` saved to disk.
    ///
    /// Output:
    /// - File content lacks the `name_to_idx` key.
    ///
    /// Details:
    /// - The lookup map is derived data and must be rebuilt on load, not persisted.
    fn saved_file_skips_name_index() {
        let index = sample_index();
        let path = temp_path("skipidx");

        save_to_disk(&index, &path).expect("save should succeed");
        let content = std::fs::read_to_string(&path).expect("read should succeed");
        assert!(!content.contains("name_to_idx"));

        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "index")]
    #[tokio::test]
    /// What: Verify the async save/load variants round-trip correctly.
    ///
    /// Inputs:
    /// - Sample index saved and loaded via the async functions.
    ///
    /// Output:
    /// - Loaded index matches the original.
    ///
    /// Details:
    /// - Exercises the `spawn_blocking` wrappers end to end.
    async fn async_save_and_load_roundtrip() {
        let index = sample_index();
        let path = temp_path("async");

        save_to_disk_async(index.clone(), path.clone())
            .await
            .expect("async save should succeed");
        let loaded = load_from_disk_async(path.clone())
            .await
            .expect("async load should succeed");

        assert_eq!(loaded.pkgs, index.pkgs);
        assert_eq!(loaded.name_to_idx.len(), 2);

        let _ = std::fs::remove_file(&path);
    }
    /// What: Atomic save tests (SON-04).
    #[cfg(unix)]
    mod atomic_tests {
        use super::super::{next_temp_counter, save_to_disk_if_nonempty, temp_path_for};
        use super::{load_from_disk, sample_index, save_to_disk};
        use crate::error::ArchToolkitError;
        use crate::types::index::OfficialIndex;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::path::Path;

        /// What: Sorted file names in a directory.
        ///
        /// Inputs:
        /// - `dir`: Directory.
        ///
        /// Output:
        /// - File names.
        ///
        /// Details:
        /// - Unreadable entries are skipped.
        fn listing(dir: &Path) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .expect("read dir")
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }

        /// What: The sample index reduced to its first package.
        ///
        /// Inputs:
        /// - None.
        ///
        /// Output:
        /// - One-package index.
        ///
        /// Details:
        /// - None.
        fn one_package() -> OfficialIndex {
            let mut index = sample_index();
            index.pkgs.truncate(1);
            index.rebuild_name_index();
            index
        }

        /// What: T-SON04-1, a save replaces the file and leaves no temp file.
        ///
        /// Inputs:
        /// - Save two packages, then one.
        ///
        /// Output:
        /// - Loads one package; the directory holds only the index.
        ///
        /// Details:
        /// - None.
        #[test]
        fn save_replaces_and_leaves_no_temp() {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("official_index.json");
            save_to_disk(&sample_index(), &path).expect("first save");
            save_to_disk(&one_package(), &path).expect("second save");
            assert_eq!(load_from_disk(&path).expect("load").pkgs.len(), 1);
            assert_eq!(listing(dir.path()), ["official_index.json"]);
        }

        /// What: T-SON04-2, a failed replace keeps the previous target and removes the temp file.
        ///
        /// Inputs:
        /// - Target path is an existing non-empty directory.
        ///
        /// Output:
        /// - `Err(Io)`; the directory and its content unchanged; no temp file left.
        ///
        /// Details:
        /// - None.
        #[test]
        fn failed_rename_keeps_previous_and_removes_temp() {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("official_index.json");
            std::fs::create_dir(&path).expect("mkdir");
            std::fs::write(path.join("keep"), "x").expect("write keep");
            let result = save_to_disk(&sample_index(), &path);
            assert!(
                matches!(result, Err(ArchToolkitError::Io { .. })),
                "{result:?}"
            );
            assert_eq!(
                std::fs::read_to_string(path.join("keep")).expect("keep"),
                "x"
            );
            assert_eq!(listing(dir.path()), ["official_index.json"]);
        }

        /// What: T-SON04-3, saving through a symlink keeps the link.
        ///
        /// Inputs:
        /// - `link.json -> real.json`.
        ///
        /// Output:
        /// - `link.json` still a symlink; `real.json` holds the new index.
        ///
        /// Details:
        /// - None.
        #[test]
        fn save_through_symlink_keeps_link() {
            let dir = tempfile::tempdir().expect("tempdir");
            let real = dir.path().join("real.json");
            let link = dir.path().join("link.json");
            save_to_disk(&sample_index(), &real).expect("seed");
            std::os::unix::fs::symlink("real.json", &link).expect("symlink");
            save_to_disk(&one_package(), &link).expect("save via link");
            assert!(
                link.symlink_metadata()
                    .expect("link meta")
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(load_from_disk(&real).expect("load").pkgs.len(), 1);
        }

        /// What: T-SON04-3b, saving through a dangling symlink creates its target.
        ///
        /// Inputs:
        /// - `link.json -> real.json`, `real.json` absent.
        ///
        /// Output:
        /// - `Ok`; link kept; `real.json` holds the index.
        ///
        /// Details:
        /// - A plain temp-and-rename would replace the link itself.
        #[test]
        fn save_through_dangling_symlink_creates_target() {
            let dir = tempfile::tempdir().expect("tempdir");
            let real = dir.path().join("real.json");
            let link = dir.path().join("link.json");
            std::os::unix::fs::symlink("real.json", &link).expect("symlink");
            save_to_disk(&sample_index(), &link).expect("save via dangling link");
            assert!(
                link.symlink_metadata()
                    .expect("link meta")
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(load_from_disk(&real).expect("load").pkgs.len(), 2);
        }

        /// What: T-SON04-4, a writable file in a read-only directory is still updated.
        ///
        /// Inputs:
        /// - Existing file in a `0o555` directory.
        ///
        /// Output:
        /// - `Ok` with the new content.
        ///
        /// Details:
        /// - Skipped when the process can create files there anyway (root).
        #[test]
        fn save_falls_back_in_read_only_dir() {
            let dir = tempfile::tempdir().expect("tempdir");
            let sub = dir.path().join("ro");
            std::fs::create_dir(&sub).expect("mkdir");
            let path = sub.join("official_index.json");
            save_to_disk(&sample_index(), &path).expect("seed");
            std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).expect("chmod");
            let probe = sub.join("probe");
            if std::fs::write(&probe, "x").is_ok() {
                let _ = std::fs::remove_file(&probe);
                std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755))
                    .expect("chmod");
                return;
            }
            let result = save_to_disk(&one_package(), &path);
            std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).expect("chmod");
            result.expect("save in read-only dir");
            assert_eq!(load_from_disk(&path).expect("load").pkgs.len(), 1);
        }

        /// What: T-SON04-5, a save keeps the file's permissions.
        ///
        /// Inputs:
        /// - Existing file with mode `0o600`.
        ///
        /// Output:
        /// - Still `0o600` after the save.
        ///
        /// Details:
        /// - None.
        #[test]
        fn save_keeps_permissions() {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("official_index.json");
            save_to_disk(&sample_index(), &path).expect("seed");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
            save_to_disk(&one_package(), &path).expect("save");
            let mode = std::fs::metadata(&path).expect("meta").mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        /// What: T-SON04-7, concurrent saves leave one complete index and readers never see a
        /// partial file.
        ///
        /// Inputs:
        /// - Two threads saving different indexes 40 times each while a third thread loads.
        ///
        /// Output:
        /// - Every load parses; the final file equals one of the two indexes.
        ///
        /// Details:
        /// - An in-place write truncates first, so a concurrent reader can see an empty or torn
        ///   file (0.3.0: several hundred partial reads per run). 40 saves keep the fsync cost low.
        #[test]
        fn concurrent_saves_leave_complete_index() {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("official_index.json");
            let first = sample_index();
            let second = one_package();
            save_to_disk(&first, &path).expect("seed");
            let done = std::sync::atomic::AtomicBool::new(false);
            let torn = std::thread::scope(|scope| {
                let reader = scope.spawn(|| {
                    let mut torn = 0_usize;
                    while !done.load(std::sync::atomic::Ordering::Relaxed) {
                        if load_from_disk(&path).is_err() {
                            torn += 1;
                        }
                    }
                    torn
                });
                let writers: Vec<_> = [&first, &second]
                    .into_iter()
                    .map(|index| {
                        let path = &path;
                        scope.spawn(move || {
                            for _ in 0..40 {
                                save_to_disk(index, path).expect("save");
                            }
                        })
                    })
                    .collect();
                for writer in writers {
                    writer.join().expect("writer");
                }
                done.store(true, std::sync::atomic::Ordering::Relaxed);
                reader.join().expect("reader")
            });
            assert_eq!(torn, 0, "reader saw {torn} partial files");
            let loaded = load_from_disk(&path).expect("load");
            assert!(loaded.pkgs == first.pkgs || loaded.pkgs == second.pkgs);
        }

        /// What: Inode number of a file.
        ///
        /// Inputs:
        /// - `path`: File.
        ///
        /// Output:
        /// - Inode.
        ///
        /// Details:
        /// - Used to tell a replaced file from one rewritten in place.
        fn inode(path: &Path) -> u64 {
            std::fs::metadata(path).expect("meta").ino()
        }

        /// What: T-SON04-6, `save_to_disk_if_nonempty` keeps the file for an empty index.
        ///
        /// Inputs:
        /// - A two-package file; an empty and a non-empty index.
        ///
        /// Output:
        /// - `Ok(false)` with unchanged bytes, then `Ok(true)`; plain `save_to_disk` still
        ///   writes an empty index.
        ///
        /// Details:
        /// - None.
        #[test]
        fn save_if_nonempty_refuses_empty() {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("official_index.json");
            save_to_disk(&sample_index(), &path).expect("seed");
            let before = std::fs::read(&path).expect("read");
            assert!(!save_to_disk_if_nonempty(&OfficialIndex::default(), &path).expect("empty"));
            assert_eq!(std::fs::read(&path).expect("read"), before);
            assert!(save_to_disk_if_nonempty(&one_package(), &path).expect("non-empty"));
            assert_eq!(load_from_disk(&path).expect("load").pkgs.len(), 1);
            save_to_disk(&OfficialIndex::default(), &path).expect("plain empty save");
            assert_eq!(load_from_disk(&path).expect("load").pkgs.len(), 0);
        }

        /// What: T-SON04-8, a temporary name collision is retried atomically.
        ///
        /// Inputs:
        /// - A file pre-created at the next temporary name.
        ///
        /// Output:
        /// - `Ok`; the target inode changes (replaced, not rewritten); the pre-created file is
        ///   untouched.
        ///
        /// Details:
        /// - Another test saving in parallel only moves the counter further; the assertions hold.
        #[test]
        fn save_retries_temp_name_collision() {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("official_index.json");
            save_to_disk(&sample_index(), &path).expect("seed");
            let before = inode(&path);
            let blocker = temp_path_for(&path, next_temp_counter());
            std::fs::write(&blocker, "leftover").expect("blocker");
            save_to_disk(&one_package(), &path).expect("save");
            assert_ne!(inode(&path), before);
            assert_eq!(
                std::fs::read_to_string(&blocker).expect("blocker"),
                "leftover"
            );
            assert_eq!(load_from_disk(&path).expect("load").pkgs.len(), 1);
        }
    }
}
