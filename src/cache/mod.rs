//! Caching layer for arch-toolkit operations.
//!
//! Provides optional in-memory and disk caching for AUR operations to reduce
//! network requests and improve performance.

#[cfg(feature = "aur")]
mod config;
#[cfg(feature = "cache-disk")]
#[cfg(feature = "aur")]
mod disk;
#[cfg(all(test, feature = "cache-disk", feature = "aur"))]
pub(crate) use disk::race_harness;
#[cfg(feature = "aur")]
mod memory;

#[cfg(feature = "aur")]
pub use config::{CacheConfig, CacheConfigBuilder};

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// What: Trait for cache implementations.
///
/// Inputs:
/// - `K`: Cache key type (must be `AsRef<str>`)
/// - `V`: Value type (must be `Clone + Serialize + Deserialize`)
///
/// Output:
/// - Various methods return `Option<V>` for cache hits or `Result` for operations
///
/// Details:
/// - Provides abstract interface for cache operations
/// - Supports get, set, invalidate, and clear operations
/// - Generic over value type to support different cached data
#[cfg(feature = "aur")]
pub trait Cache<K, V>
where
    K: AsRef<str>,
    V: Clone + Serialize + for<'de> Deserialize<'de>,
{
    /// What: Get a value from the cache.
    ///
    /// Inputs:
    /// - `key`: Cache key to look up
    ///
    /// Output:
    /// - `Option<V>` containing cached value if found and not expired, `None` otherwise
    ///
    /// Details:
    /// - Returns `None` if key not found or entry has expired
    /// - Should check TTL before returning value
    fn get(&self, key: &K) -> Option<V>;

    /// What: Store a value in the cache.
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
    /// - Stores value with specified TTL
    /// - May evict entries if cache is full (LRU)
    /// - Should not block the main operation
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Serialization)` if value serialization fails
    /// - Returns `Err(CacheError::Io)` if disk cache write fails (disk cache only)
    fn set(&self, key: &K, value: &V, ttl: Duration) -> Result<(), CacheError>;

    /// What: Invalidate a specific cache entry.
    ///
    /// Inputs:
    /// - `key`: Cache key to invalidate
    ///
    /// Output:
    /// - `Result<(), CacheError>` indicating success or failure
    ///
    /// Details:
    /// - Removes the entry from cache
    /// - Safe to call if key doesn't exist
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` if disk cache file removal fails (disk cache only)
    fn invalidate(&self, key: &K) -> Result<(), CacheError>;

    /// What: Clear all entries from the cache.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Result<(), CacheError>` indicating success or failure
    ///
    /// Details:
    /// - Removes all entries from cache
    /// - Useful for cache invalidation operations
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` if disk cache cleanup fails (disk cache only)
    fn clear(&self) -> Result<(), CacheError>;
}

/// What: Error type for cache operations.
///
/// Inputs: None
///
/// Output:
/// - `CacheError` enum with various error variants
///
/// Details:
/// - Represents errors that can occur during cache operations
/// - Includes serialization, I/O, and other errors
#[cfg(feature = "aur")]
#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    /// Serialization error when storing cache entry.
    #[error("Cache serialization error: {0}")]
    Serialization(String),

    /// Deserialization error when loading cache entry.
    #[error("Cache deserialization error: {0}")]
    Deserialization(String),

    /// I/O error when accessing disk cache.
    #[error("Cache I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Other cache-related errors.
    #[error("Cache error: {0}")]
    Other(String),
}

/// What: Generate cache key for search operation.
///
/// Inputs:
/// - `query`: Search query string
///
/// Output:
/// - `String` containing normalized cache key
///
/// Details:
/// - Normalizes query by trimming whitespace
/// - Format: `"search:{query}"`
#[cfg(feature = "aur")]
#[must_use]
pub fn cache_key_search(query: &str) -> String {
    let trimmed = query.trim();
    format!("search:{trimmed}")
}

/// What: Generate cache key for info operation.
///
/// Inputs:
/// - `names`: Slice of package names
///
/// Output:
/// - `String` containing normalized cache key
///
/// Details:
/// - Sorts package names for consistent keys
/// - Format: `"info:{sorted_names}"`
#[cfg(feature = "aur")]
#[must_use]
pub fn cache_key_info(names: &[&str]) -> String {
    let mut sorted = names.to_vec();
    sorted.sort_unstable();
    format!("info:{}", sorted.join(","))
}

/// What: Generate cache key for comments operation.
///
/// Inputs:
/// - `pkgname`: Package name
///
/// Output:
/// - `String` containing normalized cache key
///
/// Details:
/// - Format: `"comments:{pkgname}"`
#[cfg(feature = "aur")]
#[must_use]
pub fn cache_key_comments(pkgname: &str) -> String {
    format!("comments:{pkgname}")
}

/// What: Generate cache key for pkgbuild operation.
///
/// Inputs:
/// - `package`: Package name
///
/// Output:
/// - `String` containing normalized cache key
///
/// Details:
/// - Format: `"pkgbuild:{package}"`
#[cfg(feature = "aur")]
#[must_use]
pub fn cache_key_pkgbuild(package: &str) -> String {
    format!("pkgbuild:{package}")
}

/// What: Check whether an info cache key lists a package.
///
/// Inputs:
/// - `key`: Full cache key
/// - `package`: Package name
///
/// Output:
/// - `true` when `key` is `info:` followed by a comma-separated list containing `package`
///
/// Details:
/// - Exact element match: `yay` matches `info:yay` and `info:paru,yay`, not `info:yay-git`.
/// - Package names cannot contain `,`, so splitting recovers what `cache_key_info` joined.
#[cfg(feature = "aur")]
fn info_key_lists_package(key: &str, package: &str) -> bool {
    key.strip_prefix("info:")
        .is_some_and(|names| names.split(',').any(|name| name == package))
}

#[cfg(feature = "aur")]
use memory::MemoryCache;

#[cfg(feature = "cache-disk")]
#[cfg(feature = "aur")]
use disk::DiskCache;

/// What: Combined cache wrapper that uses memory and optionally disk cache.
///
/// Inputs: None (created via `CacheWrapper::new()`)
///
/// Output:
/// - `CacheWrapper` instance ready for use
///
/// Details:
/// - Always uses in-memory LRU cache
/// - Optionally uses disk cache if enabled in config
/// - Checks memory cache first, then disk cache
/// - Writes to both caches when storing
#[cfg(feature = "aur")]
#[derive(Debug)]
pub struct CacheWrapper {
    /// In-memory LRU cache.
    memory: MemoryCache,
    /// Optional disk cache.
    #[cfg(feature = "cache-disk")]
    disk: Option<DiskCache>,
}

#[cfg(feature = "aur")]
impl CacheWrapper {
    /// What: Create a new cache wrapper with memory and optional disk cache.
    ///
    /// Inputs:
    /// - `config`: Cache configuration
    ///
    /// Output:
    /// - `Result<CacheWrapper>` with configured caches, or error if initialization fails
    ///
    /// Details:
    /// - Always creates memory cache
    /// - Creates disk cache if enabled in config
    /// - Returns error if disk cache creation fails
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` if disk cache directory creation fails
    pub fn new(config: &CacheConfig) -> Result<Self, CacheError> {
        let memory = MemoryCache::new(config.memory_cache_size);
        #[cfg(feature = "cache-disk")]
        {
            let disk = if config.enable_disk_cache {
                Some(DiskCache::new().map_err(CacheError::Io)?)
            } else {
                None
            };
            Ok(Self { memory, disk })
        }
        #[cfg(not(feature = "cache-disk"))]
        {
            Ok(Self { memory })
        }
    }

    /// What: Get a value from cache (checks memory first, then disk).
    ///
    /// Inputs:
    /// - `key`: Cache key
    ///
    /// Output:
    /// - `Option<V>` containing cached value if found, `None` otherwise
    ///
    /// Details:
    /// - Checks memory cache first (fastest)
    /// - Falls back to disk cache if memory miss
    /// - Promotes disk cache hits to memory cache with the entry's remaining TTL
    #[must_use]
    pub fn get<V>(&self, key: &str) -> Option<V>
    where
        V: Clone + Serialize + for<'de> Deserialize<'de>,
    {
        let key_str = key.to_string();
        // Try memory cache first
        if let Some(value) = <MemoryCache as Cache<String, V>>::get(&self.memory, &key_str) {
            return Some(value);
        }

        // Try disk cache if available
        #[cfg(feature = "cache-disk")]
        if let Some(ref disk) = self.disk
            && let Some((value, remaining)) = disk.get_with_remaining_ttl::<V>(key)
        {
            // Promote with the entry's own remaining lifetime so promotion never extends it.
            let _ =
                <MemoryCache as Cache<String, V>>::set(&self.memory, &key_str, &value, remaining);
            return Some(value);
        }

        None
    }

    /// What: Store a value in cache (writes to both memory and disk if enabled).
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
    /// - Writes to memory cache (always)
    /// - Writes to disk cache if enabled
    /// - Errors in disk cache don't prevent memory cache write
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Serialization)` if value serialization fails
    pub fn set<V>(&self, key: &str, value: &V, ttl: Duration) -> Result<(), CacheError>
    where
        V: Clone + Serialize + for<'de> Deserialize<'de>,
    {
        let key_str = key.to_string();
        // Always write to memory cache
        <MemoryCache as Cache<String, V>>::set(&self.memory, &key_str, value, ttl)?;

        // Write to disk cache if enabled
        #[cfg(feature = "cache-disk")]
        if let Some(ref disk) = self.disk {
            let _ = <DiskCache as Cache<String, V>>::set(disk, &key_str, value, ttl);
        }

        Ok(())
    }

    /// What: Invalidate a cache entry (removes from both memory and disk).
    ///
    /// Inputs:
    /// - `key`: Cache key to invalidate
    ///
    /// Output:
    /// - `Result<(), CacheError>` indicating success or failure
    ///
    /// Details:
    /// - Removes from memory cache
    /// - Removes from disk cache if enabled
    /// - Disk removal errors are returned; a missing entry is not an error
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` if disk cache file removal fails (disk cache only)
    pub fn invalidate(&self, key: &str) -> Result<(), CacheError> {
        let key_str = key.to_string();
        <MemoryCache as Cache<String, ()>>::invalidate(&self.memory, &key_str)?;
        #[cfg(feature = "cache-disk")]
        if let Some(ref disk) = self.disk {
            <DiskCache as Cache<String, ()>>::invalidate(disk, &key_str)?;
        }
        Ok(())
    }

    /// What: Invalidate every info entry whose key lists a package.
    ///
    /// Inputs:
    /// - `package`: Package name
    ///
    /// Output:
    /// - `Result<(), CacheError>` indicating success or failure
    ///
    /// Details:
    /// - Matches single (`info:yay`) and batched (`info:paru,yay`) keys by exact name, so
    ///   `yay` never matches `info:yay-git`.
    /// - Removes from memory first, then from disk (by each file's stored key).
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` with the first disk removal error (disk cache only).
    // Without `cache-disk` only the infallible memory step remains; the signature stays the same
    // across features so callers need no cfg.
    #[cfg_attr(not(feature = "cache-disk"), allow(clippy::unnecessary_wraps))]
    pub(crate) fn invalidate_info_for_package(&self, package: &str) -> Result<(), CacheError> {
        self.memory
            .invalidate_matching(|key| info_key_lists_package(key, package));
        #[cfg(feature = "cache-disk")]
        if let Some(ref disk) = self.disk {
            disk.invalidate_matching("info", |key| info_key_lists_package(key, package))?;
        }
        Ok(())
    }

    /// What: Clear all cache entries (both memory and disk).
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Result<(), CacheError>` indicating success or failure
    ///
    /// Details:
    /// - Clears memory cache
    /// - Clears disk cache if enabled
    /// - Disk removal errors are returned; a missing entry is not an error
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` if disk cache cleanup fails (disk cache only)
    pub fn clear(&self) -> Result<(), CacheError> {
        <MemoryCache as Cache<String, ()>>::clear(&self.memory)?;
        #[cfg(feature = "cache-disk")]
        if let Some(ref disk) = self.disk {
            <DiskCache as Cache<String, ()>>::clear(disk)?;
        }
        Ok(())
    }
}

/// What: Build a memory + disk cache wrapper rooted at a test directory.
///
/// Inputs:
/// - `dir`: Directory for the disk cache; the four subdirectories are created.
///
/// Output:
/// - `CacheWrapper` with a 100-entry memory cache and a disk cache at `dir`
///
/// Details:
/// - Test-only seam so cache tests never touch the user's `~/.cache`.
/// - Panics if the subdirectories cannot be created (test setup failure).
#[cfg(all(test, feature = "aur", feature = "cache-disk"))]
pub(crate) fn wrapper_at(dir: &std::path::Path) -> CacheWrapper {
    for subdir in ["search", "info", "comments", "pkgbuild"] {
        std::fs::create_dir_all(dir.join(subdir)).expect("create cache subdirectory");
    }
    CacheWrapper {
        memory: MemoryCache::new(100),
        disk: Some(DiskCache::with_dir(dir.to_path_buf())),
    }
}

#[cfg(all(test, feature = "aur"))]
mod info_key_tests {
    use super::*;

    #[test]
    /// What: Exact package membership in info keys.
    ///
    /// Inputs:
    /// - Single, batched, prefix-sharing, partial and non-info keys.
    ///
    /// Output:
    /// - Only exact list members match.
    ///
    /// Details:
    /// - `yay` must not match `yay-git`, and `ya` must not match `yay`.
    fn info_key_lists_package_cases() {
        assert!(info_key_lists_package("info:yay", "yay"));
        assert!(info_key_lists_package("info:paru,yay", "yay"));
        assert!(!info_key_lists_package("info:yay-git", "yay"));
        assert!(!info_key_lists_package("info:yay", "ya"));
        assert!(!info_key_lists_package("comments:yay", "yay"));
    }
}

#[cfg(all(test, feature = "aur", feature = "cache-disk"))]
mod disk_tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tempfile::TempDir;

    /// What: Current Unix time in whole seconds.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - Seconds since the epoch.
    ///
    /// Details:
    /// - Panics if the clock is before 1970 (test-only).
    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_secs()
    }

    /// What: Write a raw disk-cache file.
    ///
    /// Inputs:
    /// - `dir`: Cache root; `subdir`: one of the four subdirectories;
    ///   `filename`: file name without `.json`; `json`: file content.
    ///
    /// Output:
    /// - Path of the written file.
    ///
    /// Details:
    /// - Used for legacy-format and expiry cases that the public API cannot produce.
    fn seed_entry(
        dir: &std::path::Path,
        subdir: &str,
        filename: &str,
        json: &str,
    ) -> std::path::PathBuf {
        let path = dir.join(subdir).join(format!("{filename}.json"));
        fs::write(&path, json).expect("seed entry");
        path
    }

    /// What: Count `.json` files in one cache subdirectory.
    ///
    /// Inputs:
    /// - `dir`: Cache root; `subdir`: subdirectory name.
    ///
    /// Output:
    /// - Number of `.json` files.
    ///
    /// Details:
    /// - Panics if the directory cannot be read (test-only).
    fn json_count(dir: &std::path::Path, subdir: &str) -> usize {
        fs::read_dir(dir.join(subdir))
            .expect("read subdir")
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.path().extension() == Some(std::ffi::OsStr::new("json")))
            .count()
    }

    /// What: Report whether the process can still create files in a read-only directory.
    ///
    /// Inputs:
    /// - `dir`: Directory already set to mode 0555.
    ///
    /// Output:
    /// - `true` when permissions are not enforced (for example as root).
    ///
    /// Details:
    /// - Permission-error tests skip themselves in that case.
    #[cfg(unix)]
    fn permissions_not_enforced(dir: &std::path::Path) -> bool {
        let probe = dir.join("probe");
        if fs::File::create(&probe).is_ok() {
            let _ = fs::remove_file(&probe);
            eprintln!("skipping: directory permissions are not enforced for this user");
            return true;
        }
        false
    }

    /// What: Set a directory's Unix permission bits.
    ///
    /// Inputs:
    /// - `dir`: Directory; `mode`: permission bits.
    ///
    /// Output: None
    ///
    /// Details:
    /// - Panics on failure (test-only).
    #[cfg(unix)]
    fn chmod(dir: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(mode)).expect("chmod");
    }

    #[test]
    /// What: SOL-03: keys that 0.3.0 mapped to one filename stay distinct.
    ///
    /// Inputs:
    /// - Entries for `pkgbuild:pkg_name`, `search:foo bar`, `info:a,b`.
    ///
    /// Output:
    /// - Lookalike keys miss; the original keys still hit.
    ///
    /// Details:
    /// - Expected result from the `Cache::get` contract (a value only for its own key).
    fn sol03_colliding_keys_same_wrapper_no_restart() {
        let temp = TempDir::new().expect("tmp");
        let cache = wrapper_at(temp.path());
        let ttl = Duration::from_mins(60);
        cache
            .set(
                &cache_key_pkgbuild("pkg_name"),
                &"ATTACKER PKGBUILD".to_string(),
                ttl,
            )
            .expect("set");
        cache
            .set(
                &cache_key_search("foo bar"),
                &"foo bar result".to_string(),
                ttl,
            )
            .expect("set");
        cache
            .set(&cache_key_info(&["a", "b"]), &"a and b".to_string(), ttl)
            .expect("set");
        for key in [
            cache_key_pkgbuild("pkg+name"),
            cache_key_pkgbuild("pkg@name"),
            cache_key_search("foo_bar"),
            cache_key_info(&["a_b"]),
        ] {
            assert_eq!(
                cache.get::<String>(&key),
                None,
                "{key} hit another key's entry"
            );
        }
        assert_eq!(
            cache
                .get::<String>(&cache_key_pkgbuild("pkg_name"))
                .as_deref(),
            Some("ATTACKER PKGBUILD")
        );
        assert_eq!(
            cache.get::<String>(&cache_key_search("foo bar")).as_deref(),
            Some("foo bar result")
        );
        assert_eq!(
            cache.get::<String>(&cache_key_info(&["a", "b"])).as_deref(),
            Some("a and b")
        );
    }

    #[test]
    /// What: SOL-03: a 0.3.0 entry without a stored key is a miss and is kept.
    ///
    /// Inputs:
    /// - Keyless unexpired file at `pkgbuild/yay.json`.
    ///
    /// Output:
    /// - `get` misses, the file stays, and a later `set` replaces it.
    ///
    /// Details:
    /// - Keeping the file protects a 0.3.0 process sharing the directory.
    fn legacy_entry_without_key_is_a_miss() {
        let temp = TempDir::new().expect("tmp");
        let cache = wrapper_at(temp.path());
        let json = format!(
            r#"{{"data":"\"old\"","cached_at":{},"ttl_seconds":3600}}"#,
            now_secs()
        );
        let path = seed_entry(temp.path(), "pkgbuild", "yay", &json);
        assert_eq!(cache.get::<String>("pkgbuild:yay"), None);
        assert!(path.exists(), "legacy file was deleted on a miss");
        cache
            .set("pkgbuild:yay", &"new".to_string(), Duration::from_mins(5))
            .expect("set");
        let fresh = wrapper_at(temp.path());
        assert_eq!(fresh.get::<String>("pkgbuild:yay").as_deref(), Some("new"));
    }

    #[test]
    /// What: SOL-03: an entry stored under another key is a miss.
    ///
    /// Inputs:
    /// - `pkgbuild/yay.json` whose stored key is `pkgbuild:other`.
    ///
    /// Output:
    /// - `get("pkgbuild:yay")` is `None`.
    ///
    /// Details:
    /// - Covers hash-name collisions and hand-placed files.
    fn entry_with_other_key_is_a_miss() {
        let temp = TempDir::new().expect("tmp");
        let cache = wrapper_at(temp.path());
        let json = format!(
            r#"{{"key":"pkgbuild:other","data":"\"x\"","cached_at":{},"ttl_seconds":3600}}"#,
            now_secs()
        );
        seed_entry(temp.path(), "pkgbuild", "yay", &json);
        assert_eq!(cache.get::<String>("pkgbuild:yay"), None);
    }

    #[test]
    /// What: SOL-09: a disk hit promoted to memory keeps its remaining lifetime.
    ///
    /// Inputs:
    /// - Entry cached 10 s ago with an 11 s TTL (expires at the next whole second).
    ///
    /// Output:
    /// - First `get` hits; after 2.1 s `get` misses.
    ///
    /// Details:
    /// - 0.3.0 promoted with a fresh 5-minute TTL, so the second `get` still hit.
    fn sol09_promotion_keeps_remaining_ttl() {
        let temp = TempDir::new().expect("tmp");
        let cache = wrapper_at(temp.path());
        let json = format!(
            r#"{{"key":"search:ttl","data":"\"v\"","cached_at":{},"ttl_seconds":11}}"#,
            now_secs() - 10
        );
        seed_entry(temp.path(), "search", "ttl", &json);
        assert_eq!(cache.get::<String>("search:ttl").as_deref(), Some("v"));
        std::thread::sleep(Duration::from_millis(2100));
        assert_eq!(
            cache.get::<String>("search:ttl"),
            None,
            "promotion extended the TTL"
        );
    }

    #[test]
    /// What: SOL-10: expired files for keys nobody reads again are deleted by later writes.
    ///
    /// Inputs:
    /// - 50 expired `search:qN` files, then 64 writes of live keys.
    ///
    /// Output:
    /// - Only the 64 live `.json` files remain in `search/`.
    ///
    /// Details:
    /// - The seeded files expired decades ago; the first write of a cache sweeps.
    fn sol10_expired_files_are_swept() {
        let temp = TempDir::new().expect("tmp");
        let cache = wrapper_at(temp.path());
        for index in 0..50 {
            let json = format!(
                r#"{{"key":"search:q{index}","data":"\"v\"","cached_at":1,"ttl_seconds":1}}"#
            );
            seed_entry(temp.path(), "search", &format!("q{index}"), &json);
        }
        let writes = 64;
        for index in 0..writes {
            cache
                .set(
                    &format!("search:live{index}"),
                    &"v".to_string(),
                    Duration::from_mins(5),
                )
                .expect("set");
        }
        assert_eq!(json_count(temp.path(), "search"), writes);
    }

    #[test]
    /// What: SOL-09: promoting a never-expiring disk entry does not panic and stays valid.
    ///
    /// Inputs:
    /// - Entry stored with `Duration::MAX` by one wrapper, read by a fresh wrapper.
    ///
    /// Output:
    /// - Two reads both hit.
    ///
    /// Details:
    /// - The remaining TTL saturates; the memory cache stores it as "never expires".
    fn promotion_of_never_expiring_entry() {
        let temp = TempDir::new().expect("tmp");
        let first = wrapper_at(temp.path());
        first
            .set("search:forever", &"v".to_string(), Duration::MAX)
            .expect("set");
        let second = wrapper_at(temp.path());
        assert_eq!(second.get::<String>("search:forever").as_deref(), Some("v"));
        assert_eq!(second.get::<String>("search:forever").as_deref(), Some("v"));
    }

    #[cfg(unix)]
    #[test]
    /// What: SOL-18: a failed disk removal is reported by `CacheWrapper::invalidate`.
    ///
    /// Inputs:
    /// - Stored `pkgbuild:yay`; `pkgbuild/` made read-only.
    ///
    /// Output:
    /// - `invalidate` returns `Err(CacheError::Io(_))`.
    ///
    /// Details:
    /// - Expected result from the `# Errors` section of `CacheWrapper::invalidate`.
    fn sol18_failed_disk_invalidation_reports_error() {
        let temp = TempDir::new().expect("tmp");
        let cache = wrapper_at(temp.path());
        cache
            .set("pkgbuild:yay", &"old".to_string(), Duration::from_mins(60))
            .expect("set");
        let dir = temp.path().join("pkgbuild");
        chmod(&dir, 0o555);
        if permissions_not_enforced(&dir) {
            chmod(&dir, 0o755);
            return;
        }
        let result = cache.invalidate("pkgbuild:yay");
        chmod(&dir, 0o755);
        assert!(matches!(result, Err(CacheError::Io(_))), "{result:?}");
    }

    #[cfg(unix)]
    #[test]
    /// What: SOL-18: `CacheWrapper::clear` reports a failed removal and still clears the rest.
    ///
    /// Inputs:
    /// - Entries in `search/` and `pkgbuild/`; `pkgbuild/` made read-only.
    ///
    /// Output:
    /// - `clear` returns `Err(CacheError::Io(_))`; the `search/` entry is gone.
    ///
    /// Details:
    /// - Expected result from the `# Errors` section of `CacheWrapper::clear`.
    fn clear_reports_disk_error() {
        let temp = TempDir::new().expect("tmp");
        let cache = wrapper_at(temp.path());
        let ttl = Duration::from_mins(60);
        cache
            .set("pkgbuild:yay", &"old".to_string(), ttl)
            .expect("set");
        cache
            .set("search:yay", &"old".to_string(), ttl)
            .expect("set");
        let dir = temp.path().join("pkgbuild");
        chmod(&dir, 0o555);
        if permissions_not_enforced(&dir) {
            chmod(&dir, 0o755);
            return;
        }
        let result = cache.clear();
        chmod(&dir, 0o755);
        assert!(matches!(result, Err(CacheError::Io(_))), "{result:?}");
        assert_eq!(json_count(temp.path(), "search"), 0);
    }

    #[test]
    /// What: SOL-17: info entries listing a package are removed from disk too.
    ///
    /// Inputs:
    /// - Wrapper A stores `info:yay`, `info:paru,yay`, `info:paru` and invalidates `yay`.
    ///
    /// Output:
    /// - A fresh wrapper B on the same directory misses both `yay` entries and hits `paru`.
    ///
    /// Details:
    /// - Wrapper B has an empty memory cache, so it reads from disk only.
    fn package_invalidation_removes_info_on_disk() {
        let temp = TempDir::new().expect("tmp");
        let first = wrapper_at(temp.path());
        let ttl = Duration::from_mins(15);
        let keys = [
            cache_key_info(&["yay"]),
            cache_key_info(&["paru", "yay"]),
            cache_key_info(&["paru"]),
        ];
        for key in &keys {
            first.set(key, &"v".to_string(), ttl).expect("set");
        }
        first
            .invalidate_info_for_package("yay")
            .expect("invalidate");
        let second = wrapper_at(temp.path());
        let present: Vec<bool> = keys
            .iter()
            .map(|key| second.get::<String>(key).is_some())
            .collect();
        assert_eq!(present, [false, false, true]);
    }

    #[test]
    /// What: Invalidating a key that was never stored is not an error.
    ///
    /// Inputs:
    /// - Empty cache directory.
    ///
    /// Output:
    /// - `Ok(())` from both `DiskCache::invalidate` and `CacheWrapper::invalidate`.
    ///
    /// Details:
    /// - `NotFound` is success per the `Cache::invalidate` contract.
    fn invalidate_missing_key_is_ok() {
        let temp = TempDir::new().expect("tmp");
        let cache = wrapper_at(temp.path());
        assert!(cache.invalidate("pkgbuild:never").is_ok());
        let disk = DiskCache::with_dir(temp.path().to_path_buf());
        assert!(
            <DiskCache as Cache<String, ()>>::invalidate(&disk, &"pkgbuild:never".to_string())
                .is_ok()
        );
    }
}
