# Wave 7: cache correctness (opt-in cache features)

Status: planned. Base: `main` at `1880a32`, plus waves 0 and 1 (and preferably 3 and 6) already merged into `release/0.4.0`.

## 1. Goal

With caching enabled and the `cache-disk` feature compiled in, the disk cache can return another key's data. `pkgbuild:pkg+name` reads the PKGBUILD stored for `pkg_name`, and `search:foo_bar` returns the results for `foo bar`, because filenames are built lossily and entries do not record their key. `invalidate_cache().package("yay")` promises to drop the package's info entries but leaves them cached. Two processes writing the same key share one temp file and can publish a mixed or corrupt file. A disk hit is promoted to memory with a fresh 5-minute TTL, regardless of how long the entry had left. Expired files for keys nobody reads again are never deleted, so the cache directory grows without bound. A failed disk invalidation reports `Ok(())` and the stale entry stays served. After this wave every disk entry is checked against its full key, filenames are injective, writes use unique temp files, promotion keeps the entry's real expiry, expired files are swept periodically, invalidation errors reach `CacheWrapper` callers, and the archlinux.org request permit is released before any cache write. Caching is opt-in; Pacsea does not enable it (section 10.3), so Pacsea sees no change beyond the earlier permit release.

## 2. Scope

| ID | Severity | Change |
| --- | --- | --- |
| SOL-03 | medium | `cache/disk.rs`: store the full key in the private `DiskCacheEntry`; a missing or different key is a miss. Injective filename encoding (`_XX` escapes, `_` included). Keep `.json` and the four subdirectories. |
| SOL-17 | medium | `client.rs` `CacheInvalidator::package`: also remove every `info:` key (single or batched) that lists the package, in memory (exact key parse) and on disk (stored key). |
| SOL-08 | low | `cache/disk.rs` `set`: unique temp file per write via `OpenOptions::create_new` (pid + process counter), extension stays `.tmp`. |
| SOL-09 | low | `cache/mod.rs` `CacheWrapper::get`: promote a disk hit with the entry's remaining TTL from a private disk lookup. |
| SOL-10 | medium | `cache/disk.rs`: sweep expired `.json` files and stale `.tmp` files every N disk writes; metadata-only parse; no work in `ArchClient::build()`. |
| SOL-18 | low | `cache/mod.rs`/`disk.rs`: `CacheWrapper::invalidate`/`clear` return disk errors (`NotFound` is success). Additive `try_*` methods on `CacheInvalidator`; the chainable methods stay best-effort. |
| SOL-11 | low (deferred) | `aur/{search,info,comments,pkgbuild}.rs`: drop the request permit before the cache write (and, for comments, before HTML parsing). Moving disk I/O to `spawn_blocking` is deferred. |

**Non-goals**

- No change to `CacheConfig`, `CacheConfigBuilder`, the `Cache` trait, `CacheError`, the key format produced by `cache_key_*`, or memory-cache eviction.
- No configurable disk budget or size limit in 0.4.0 (OPEN-1). No new dependency; `tempfile` stays a dev-dependency.
- No `spawn_blocking` for cache I/O (the full SOL-11 fix); no change to `ArchClient.cache` ownership.
- No migration of 0.3.0 cache files: they become misses once and are overwritten or swept.
- Memory TTL arithmetic (SOL-V-01) belongs to wave 1; this wave only calls it.

## 3. Decisions applied

- **D6 (one 0.4.0 release):** the only new public items are the `CacheInvalidator::try_*` methods, marked as added in 0.4.0. Nothing is deprecated: the chainable methods remain the documented best-effort API (verify note on SOL-18).
- **Public API stability (AGENTS.md):** checked which cache types are public.
  - `DiskCacheEntry` is **private** (`struct DiskCacheEntry` without `pub`, `src/cache/disk.rs:19-27`) inside the private module `disk` (`src/cache/mod.rs:8-10`, `mod disk;`). Adding the `key` field is not an API change. No separate serde type is needed.
  - `DiskCache` and `MemoryCache` are `pub struct`s in private modules and are not re-exported (`src/lib.rs:262`, `src/prelude.rs:96` export only `CacheConfig`, `CacheConfigBuilder`). Not reachable; new fields and methods are internal.
  - Reachable and unchanged in signature: `cache::Cache`, `cache::CacheError`, `cache::CacheWrapper` (`new`, `get`, `set`, `invalidate`, `clear`), `cache::cache_key_*`, `client::CacheInvalidator` and its six methods.
  - `CacheConfig` is an exhaustive struct with public fields (`src/cache/config.rs:18-39`); it cannot gain a field. That is why OPEN-1 defaults to constants.
- **Settled sub-decisions:**
  - Filename alphabet: bytes `a-z`, `0-9`, `-` and `.` (except a leading `.`) pass through; every other byte becomes `_` plus two **uppercase** hex digits. Uppercase letters are escaped too, so names stay distinct on case-insensitive filesystems. A leading `.` is escaped so a filename never starts with a dot: an empty key part would otherwise produce `.json`, whose `Path::extension()` is `None`, and `clear()` would skip it.
  - Empty suffix (W07-R1-1): a known prefix with an empty rest (`search:`, `info:`, `comments:`, `pkgbuild:`) uses the reserved filename `_e`, so the file is `<subdir>/_e.json` (never `.json`, which `clear()` and the sweep would skip). `_e` is outside the encoder's output (`_` is only ever followed by `[0-9A-F]`), like `_k`/`_h`.
  - Long names: if the encoded part exceeds 200 bytes, the filename is `_h` + 16 hex digits of the existing `DefaultHasher` hash of the full key. The encoder only ever emits `_` followed by `[0-9A-F]`, so `_h…` cannot equal an encoded name. The hash is not stable across Rust releases; with the stored-key check that only causes misses.
  - Keys without a known prefix (reachable through the public `CacheWrapper`) still go to `search/`, but as `_k` + encoding of the **whole** key, so `foo` no longer shares `search/foo.json` with `search:foo`.
  - A key mismatch or a missing `key` field is a miss and the file is **left in place**: the next `set` for that key overwrites it, and the sweep removes it once expired. Deleting it could destroy a file a 0.3.0 process sharing the directory still uses.
  - Promotion TTL: `remaining = Duration::from_secs(cached_at.saturating_add(ttl_seconds)).saturating_sub(now_since_epoch)`. A saturated expiry gives a huge `Duration`; wave 1's `Instant::now().checked_add(ttl)` turns it into `expires_at: None` (never expires), matching the disk entry. Wave 7 does no `Instant` arithmetic.
  - Sweep cadence: every `DISK_SWEEP_INTERVAL_WRITES = 64` successful disk writes per `DiskCache`, counted from 0, so the **first** write of a process sweeps. All four subdirectories. `.tmp` files are removed only when their mtime is older than `STALE_TEMP_AGE = 10 min`, so a concurrent writer's in-flight temp survives.
  - `try_*` methods return `Result<&Self, CacheError>`, so they chain with `?`. Multi-step operations (`try_package`) attempt every step and return the first error.
- **OPEN-1 (configurable disk budget):** recommended default: **none in 0.4.0**; use the private constants above. If a budget is wanted later, add a new `#[non_exhaustive] pub struct DiskCacheOptions` with a builder and an `ArchClientBuilder::disk_cache_options(...)` method; `CacheConfig` stays as it is.
- **OPEN-2 (`try_*` methods on `CacheInvalidator`):** the findings list them as optional. Recommended default: **add them** (six small methods, purely additive, and the only way a caller of the chainable API can learn about a failed disk removal). If the reviewer rejects them, drop step 7b and its tests; nothing else depends on them.

## 4. Public API changes

All in `src/client.rs`, inside the existing `#[cfg(feature = "aur")] impl<'a> CacheInvalidator<'a>`. No new re-exports: `CacheInvalidator` is reached through `ArchClient::invalidate_cache()`, and `CacheError` is already public as `arch_toolkit::cache::CacheError`. Use the full path `crate::cache::CacheError` in signatures or add it to the existing `use crate::cache::{CacheConfig, CacheWrapper};` (`src/client.rs:16`).

```rust
/// # Errors
/// - Returns `Err(CacheError::Io)` if removing the disk entry fails for a reason other than "not found".
pub fn try_search(&self, query: &str) -> Result<&Self, CacheError>;
pub fn try_info(&self, names: &[&str]) -> Result<&Self, CacheError>;
pub fn try_comments(&self, pkgname: &str) -> Result<&Self, CacheError>;
pub fn try_pkgbuild(&self, package: &str) -> Result<&Self, CacheError>;
/// Removes comments, PKGBUILD and every info entry whose key lists `package`; attempts all three, returns the first error.
pub fn try_package(&self, package: &str) -> Result<&Self, CacheError>;
pub fn try_all(&self) -> Result<&Self, CacheError>;
```

Each is `Ok(self)` when caching is not enabled. Rustdoc uses What/Inputs/Output/Details plus `# Errors`, and states "Added in 0.4.0". No `#[must_use]` attribute (the `Result` already carries it; clippy `double_must_use` would fire).

Deprecations: **none**.

Crate-private additions (not API, listed so the implementer uses these names):

- `cache/disk.rs`: `DiskCache::with_dir(cache_dir: PathBuf) -> Self` (`pub(crate)`), `DiskCache::get_with_remaining_ttl<V>(&self, key: &str) -> Option<(V, Duration)>` (`pub(crate)`), `DiskCache::invalidate_matching(&self, subdir: &str, matches: impl Fn(&str) -> bool) -> Result<(), CacheError>` (`pub(crate)`), `DiskCache::sweep_expired(&self)` (replaces `cleanup_expired`), private `encode_key_part`, `subdir_for_key`, `remaining_ttl`, `unique_temp_path`, `DiskCacheMeta`.
- `cache/memory.rs`: `MemoryCache::invalidate_matching(&self, matches: impl Fn(&str) -> bool)` (`pub(crate)`).
- `cache/mod.rs`: `CacheWrapper::invalidate_info_for_package(&self, package: &str) -> Result<(), CacheError>` (`pub(crate)`), private `info_key_lists_package(key: &str, package: &str) -> bool`.

## 5. Behavior changes without compiler signal

| Change | Who sees it | CHANGELOG |
| --- | --- | --- |
| Disk entries written by 0.3.x have no stored key and are misses once; the next write replaces them. Filenames for keys with `_`, uppercase letters or other escaped bytes change. | Users of `cache-disk` with `enable_disk_cache` (no known consumer). | Changed |
| A disk entry is returned only for its exact key (no more cross-key hits). | Same. | Fixed |
| `invalidate_cache().package(name)` also removes info entries for that package, including batched `info:a,name` keys. | Any `ArchClient` with info caching. | Fixed |
| Disk hits promoted to memory keep their remaining TTL instead of a fresh 5 minutes. | Disk-cache users. | Fixed |
| Expired disk files and temp files older than 10 minutes are deleted every 64 disk writes (the first write of a process included). | Disk-cache users; a small extra directory scan on those writes. | Fixed |
| `CacheWrapper::invalidate` and `CacheWrapper::clear` return `Err(CacheError::Io)` when a disk removal fails (removing a missing file is still `Ok`). They always returned `Ok` before, contrary to their docs. | Direct `CacheWrapper` users. The chainable `CacheInvalidator` methods still ignore errors. | Changed |
| The archlinux.org request permit is released right after the HTTP response is read, before the cache write (and before comment HTML parsing). The next queued request can start a little earlier; spacing between request starts is unchanged. | All `aur` callers, Pacsea included; timing only. | Changed |

## 6. Implementation steps

Line numbers are from `1880a32`; after waves 1, 3 and 6 they shift a little. Every new function gets rustdoc with What/Inputs/Output/Details (and `# Errors` where it returns `Result`), stays under cyclomatic and data-flow complexity 25 and under 150 lines, and uses no `unwrap`/`expect` outside tests.

### Step 1: `DiskCache` construction (`src/cache/disk.rs`)

1. Add a field `writes_since_sweep: AtomicU32` (`std::sync::atomic`) to `DiskCache` (`:41-45`). `DiskCache` is not reachable from outside the crate, so this is internal.
2. Add `pub(crate) fn with_dir(cache_dir: PathBuf) -> Self` that sets the counter to 0. `new()` (`:59-69`) keeps creating the directories and ends with `Ok(Self::with_dir(cache_dir))`.
3. Replace every struct literal `DiskCache { cache_dir }` in tests (`create_test_cache`, `:315-327`) with `DiskCache::with_dir(cache_dir)`.
4. Fix the struct doc (`:29-40`): it says "In-memory disk cache" and "Thread-safe via internal synchronization". Say "File-based cache; one JSON file per key; safe for concurrent writers through unique temp files and atomic rename".

### Step 2: injective filenames (SOL-03, `get_file_path`, `:104-137`)

Split into three private helpers so each stays small:

1. `fn subdir_for_key(key: &str) -> (&'static str, Option<&str>)`: for the four known prefixes return `(subdir, Some(rest))`; otherwise `("search", None)`.
2. `fn encode_key_part(part: &str) -> String`: iterate over `part.as_bytes()` with the index. Push the byte as a char when it is `b'a'..=b'z' | b'0'..=b'9' | b'-'`, or `b'.'` with index > 0. Otherwise push `_` and two uppercase hex digits (`write!(out, "_{byte:02X}")`, via `std::fmt::Write`; ignore the infallible `fmt::Result` with `let _ =` or use a small lookup table, whichever passes clippy).
3. `get_file_path`:
   - `let (subdir, part) = subdir_for_key(key);`
   - `let encoded = match part { Some("") => "_e".to_string(), Some(rest) => encode_key_part(rest), None => format!("_k{}", encode_key_part(key)) };`
   - If `encoded.len() > 200`: `format!("_h{:016x}", hasher.finish())` with the existing `DefaultHasher` over the full `key`; else `encoded`.
   - Return `self.cache_dir.join(subdir).join(format!("{filename}.json"))`.
4. Rustdoc of `get_file_path`: state the alphabet, the `_XX`/`_e`/`_k`/`_h` forms and why they cannot collide (the encoder only emits `_` followed by `[0-9A-F]`).

### Step 3: stored key (SOL-03, `DiskCacheEntry`, `:19-27`; `get`, `:204-217`; `set`, `:232-257`)

1. Add as the first field:
   ```rust
   /// Full cache key this entry was stored under; `None` for files written before 0.4.0.
   #[serde(default)]
   key: Option<String>,
   ```
2. Add `#[derive(Deserialize)] struct DiskCacheMeta { #[serde(default)] key: Option<String>, cached_at: u64, ttl_seconds: u64 }`. serde ignores the unknown `data` field, so reading it allocates no copy of the payload. It is used by the sweep (step 6) and by `invalidate_matching` (step 8).
3. Make `is_expired` (wave 1 form: `entry.cached_at.saturating_add(entry.ttl_seconds) < now`) take `(cached_at, ttl_seconds)` or a small trait-free helper `fn expired_at(cached_at: u64, ttl_seconds: u64, now_secs: u64) -> bool`, so `DiskCacheEntry` and `DiskCacheMeta` share it. Keep the `<` boundary.
4. `set`: fill `key: Some(key.as_ref().to_owned())`.
5. Replace the body of `get` with the shared lookup from step 4 (`get_with_remaining_ttl(...).map(|(value, _)| value)`).

### Step 4: remaining TTL lookup (SOL-09)

1. `fn remaining_ttl(cached_at: u64, ttl_seconds: u64, now: Duration) -> Duration`: `Duration::from_secs(cached_at.saturating_add(ttl_seconds)).saturating_sub(now)`.
2. `pub(crate) fn get_with_remaining_ttl<V: DeserializeOwned>(&self, key: &str) -> Option<(V, Duration)>`:
   - read the file (`fs::read_to_string`, missing → `None`), parse `DiskCacheEntry` (`None` on error);
   - `if entry.key.as_deref() != Some(key) { return None; }` (mismatch or legacy file: miss, file kept);
   - `now = SystemTime::now().duration_since(UNIX_EPOCH)` (`map_or(Duration::ZERO, …)`, as today); if expired, remove the file (ignore the result, as today) and return `None`;
   - parse `entry.data` into `V` and return it with `remaining_ttl(entry.cached_at, entry.ttl_seconds, now)`.
3. In `CacheWrapper::get` (`src/cache/mod.rs:290-302`) call `disk.get_with_remaining_ttl::<V>(key)` and promote with that duration instead of `Duration::from_mins(5)`. A zero remaining TTL is fine: the memory entry is already expired on the next read, which then asks the disk again.
4. Do not touch `memory.rs` TTL handling: wave 1 turns an unrepresentable `Instant` into `expires_at: None`.

### Step 5: unique temp files (SOL-08, `set`, `:250-254`)

1. Add `static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);` in `disk.rs`.
2. `fn create_unique_temp(path: &Path) -> std::io::Result<(PathBuf, File)>`: up to 8 attempts, each builds `<file stem>.<pid>-<n>.tmp` next to `path` (`std::process::id()`, `n = TEMP_COUNTER.fetch_add(1, Relaxed)`) and opens it with `OpenOptions::new().write(true).create_new(true)`. On `AlreadyExists` try again (a crashed process with a reused pid can leave one behind); return any other error. After 8 attempts return the last `AlreadyExists` error. Name length: at most 200 + 1 + 10 + 1 + 20 + 4 = 236 bytes, under the 255-byte limit.
3. In `set`: create the temp file, `write_all` the JSON, drop the file, then `fs::rename(&temp_path, &path)`. If the write or the rename fails, `let _ = fs::remove_file(&temp_path);` and return `CacheError::Io`. Do not add `sync_all`: this is a cache and a lost entry is a miss.
4. The extension stays `.tmp`, so `clear()` and the sweep find leftovers.

### Step 6: periodic sweep (SOL-10)

1. Constants: `const DISK_SWEEP_INTERVAL_WRITES: u32 = 64;` and `const STALE_TEMP_AGE: Duration = Duration::from_mins(10);` with a comment saying why (first write of each process sweeps; in-flight temps of other writers are younger than 10 min).
2. Rename `cleanup_expired` (`:156-184`) to `pub(crate) fn sweep_expired(&self)` and remove `#[allow(dead_code)]`. For each of the four subdirectories (missing directory: skip), for each entry:
   - `.json`: open, `serde_json::from_reader::<_, DiskCacheMeta>(BufReader::new(file))`. Remove the file when it is expired, or when it fails to parse (a `.json` that does not parse can never hit). Keep keyless (0.3.0) entries until they expire.
   - `.tmp`: remove when `metadata().modified()` is older than `STALE_TEMP_AGE` (`SystemTime::elapsed`, unknown → keep).
   - Removal errors: `tracing::debug!` with the path; never fail.
   Split the per-file decision into `fn should_sweep(path: &Path, now_secs: u64) -> bool` to keep complexity low.
3. In `set`, after a successful rename: `if self.writes_since_sweep.fetch_add(1, Relaxed) % DISK_SWEEP_INTERVAL_WRITES == 0 { self.sweep_expired(); }`. `fetch_add` wraps on overflow, which only shifts the cadence. Nothing runs in `DiskCache::new()` or `ArchClient::build()`.

### Step 7: error propagation (SOL-18)

a. Cache layer:

1. `disk.rs` `invalidate` (`:270-276`): drop the `path.exists()` pre-check; `match fs::remove_file(&path) { Ok(()) => Ok(()), Err(e) if e.kind() == NotFound => Ok(()), Err(e) => Err(CacheError::Io(e)) }`.
2. `disk.rs` `clear` (`:288-303`): a missing subdirectory is skipped; a `read_dir` or entry error is remembered; every `remove_file` error other than `NotFound` is remembered. Continue with the remaining files and return the first remembered error at the end. Keep removing `.json` and `.tmp` (all temps, regardless of age: `clear` is explicit).
3. `mod.rs` `CacheWrapper::invalidate` (`:355-363`) and `clear` (`:378-385`): memory first (unchanged), then `disk.invalidate(…)?` / `disk.clear()?` instead of `let _ =`. Update both "Details" sections: "Disk removal errors are returned; a missing entry is not an error."

b. `CacheInvalidator` (`src/client.rs:741-855`):

1. Add the six `try_*` methods from section 4 next to their chainable counterparts. `try_search`: `if let Some(cache) = self.client.cache() { cache.invalidate(&crate::cache::cache_key_search(query))?; } Ok(self)`; the others alike. `try_all` calls `cache.clear()`. `try_package` is in step 8.
2. Rewrite each chainable method as `let _ = self.try_x(arg); self`, so there is one code path. Add to each chainable doc: "Errors are ignored; use `try_x` to observe them."

### Step 8: package invalidation includes info (SOL-17)

1. `mod.rs`: `fn info_key_lists_package(key: &str, package: &str) -> bool { key.strip_prefix("info:").is_some_and(|names| names.split(',').any(|name| name == package)) }`. Exact element match: `yay` matches `info:yay` and `info:paru,yay`, but not `info:yay-git`. Package names cannot contain `,` (`src/aur/validation.rs:102-105` allows only `a-z0-9@._+-`), so the split recovers the names that `cache_key_info` (`mod.rs:165-169`) joined.
2. `memory.rs`: `pub(crate) fn invalidate_matching(&self, matches: impl Fn(&str) -> bool)`: lock (poison-tolerant like the rest of the file), collect matching keys from `cache.iter()`, `pop` each. Same pattern as `cleanup_expired` (`:75-91`).
3. `disk.rs`: `pub(crate) fn invalidate_matching(&self, subdir: &str, matches: impl Fn(&str) -> bool) -> Result<(), CacheError>`: for each `.json` in `cache_dir/subdir` (missing directory: `Ok`), read `DiskCacheMeta`; if `key` is `Some(k)` and `matches(&k)`, remove the file (`NotFound` ignored, other errors remembered, first returned at the end). Unparseable or keyless files are skipped: a 0.4.0 reader never serves them.
4. `CacheWrapper::invalidate_info_for_package(&self, package) -> Result<(), CacheError>` (`pub(crate)`): memory `invalidate_matching(|k| info_key_lists_package(k, package))`, then (under `cache-disk`, if `self.disk` is `Some`) disk `invalidate_matching("info", …)`.
5. `CacheInvalidator::try_package`: run `try_comments`, `try_pkgbuild` and `cache.invalidate_info_for_package(package)` in that order, keep the first error, return it after all three; `Ok(self)` if none. `package` becomes `let _ = self.try_package(package); self`. Remove the comment "info cache uses multiple packages, so we can't easily invalidate by single package" (`client.rs:835`). The rustdoc already promises info; add "including batched info entries that list the package".

### Step 9: release the permit before the cache write (SOL-11, minimal)

In `search` (`src/aur/search.rs:74`), `info` (`src/aur/info.rs:80`), `comments` (`src/aur/comments.rs:82`) and `pkgbuild` (`src/aur/pkgbuild.rs:106`): rename `_permit` to `permit` and add `drop(permit);` immediately after the request expression that ends with `?` (the `let result = …?;` / `let html_text = …?;` / `let text = …?;` statements). For `comments` that is before `parse_comments_html`. Add one comment line at each site: "The permit only serializes HTTP requests; release it before parsing and cache I/O." On the error path the `?` returns and drops the permit as before. Wave 6 replaces the `retry_with_policy` call in this same request expression with `retry_archlinux_with_policy`; keep its hunks intact when rebasing. Drop the permit only after the whole expression has returned, so it is still held across every retry attempt and cooldown wait.

## 7. Tests

All cache tests use `tempfile::TempDir` (dev-dependency) and `DiskCache::with_dir`, never `dirs::cache_dir()` or a fixed path, no network, and run under `--test-threads=1`. Disk tests are gated `#[cfg(all(test, feature = "cache-disk"))]` (the `disk` module already requires `aur`). Port the helper `wrapper_at(dir)` from `repro/sol/verify-sol-tests.diff` (`src/cache/mod.rs` hunk) into a `#[cfg(all(test, feature = "aur", feature = "cache-disk"))] mod disk_tests` in `src/cache/mod.rs`, building the wrapper with `DiskCache::with_dir`. A small test helper `seed_entry(dir, subdir, filename, json)` writes raw JSON files for the old-format and expiry cases.

**Failing-first procedure (W07-R1-2).** Commit 1 is behavior-preserving: it adds `DiskCache::with_dir`, the `wrapper_at`/`seed_entry` test helpers and the ported repro tests that use only existing APIs (`sol03_*`, `sol17_*`, `sol09_*`, `sol18_*` on `CacheWrapper`, `set_does_not_consume_foreign_temp_file`, `empty_suffix_*` clear part). Run them and record the assertion failures in the PR file. Tests of new helpers (`encode_key_part_examples`, sweep scheduling) and of the `try_*` methods are added in the commits that introduce those items. For later mutation spot checks, restore only the named old algorithm (`get_file_path`'s 0.3.0 sanitizer for SOL-03, the `info` skip in `package()` for SOL-17, the `build()`-only cleanup for SOL-10) while keeping constructors, tests and additive API; never stash the whole source change.

Expected results come from the cache contract (`Cache::get` rustdoc: "Returns `None` if key not found or entry has expired"; `CacheInvalidator::package` rustdoc: "Removes all cache entries (info, comments, pkgbuild)"; `CacheWrapper::invalidate`/`clear` `# Errors`), from the escaping rule fixed in section 3 (hex of UTF-8 bytes, worked by hand), and from the repro outputs in `repro/sol/run1.log`.

### 7.1 SOL-03

- `sol03_colliding_keys_same_wrapper_no_restart` (port, `cache/mod.rs` disk tests): store `pkgbuild:pkg_name`, `search:foo bar`, `info:a,b`; assert `get` of `pkgbuild:pkg+name`, `pkgbuild:pkg@name`, `search:foo_bar`, `info:a_b` are all `None`, and each original key still returns its value. **Fails on baseline** (`Some("ATTACKER PKGBUILD")`, run1.log:225-228).
- `encode_key_part_examples` (`disk.rs` tests): `yay` → `yay`; `pkg_name` → `pkg_5Fname`; `pkg+name` → `pkg_2Bname`; `pkg@name` → `pkg_40name`; `foo bar` → `foo_20bar`; `a,b` → `a_2Cb`; `Yay` → `_59ay`; `ü` → `_C3_BC`; `.hidden` → `_2Ehidden`; `a.b` → `a.b`; empty → empty. Values are the hand-computed hex of each byte.
- `file_paths_are_distinct_for_distinct_keys`: `get_file_path` of `pkgbuild:pkg_name`, `pkgbuild:pkg+name`, `search:foo`, `foo` (no prefix) and a 300-character `search:` key gives five different paths; the last one's filename starts with `_h`; the unprefixed one is `search/_kfoo.json`; all end in `.json`.
- `empty_suffix_entries_are_cleared_and_swept` (W07-R1-1): for each of `search:`, `info:`, `comments:`, `pkgbuild:`, `get_file_path` ends in `_e.json` and `Path::extension() == Some("json")`; `set`/`get` round-trips; after `clear()` a fresh `DiskCache::with_dir` on the same directory returns `None`; a seeded expired `_e.json` is removed by the sweep. **Fails on baseline** for `clear` (0.3.0 writes `search/.json`, which `clear()` skips).
- `legacy_entry_without_key_is_a_miss`: `seed_entry` a 0.3.0-format file `{"data":"\"old\"","cached_at":<now>,"ttl_seconds":3600}` at `pkgbuild/yay.json`; `get::<String>("pkgbuild:yay")` is `None` and the file still exists; after `set("pkgbuild:yay", "new")`, `get` returns `"new"`.
- `entry_with_other_key_is_a_miss`: seed `pkgbuild/yay.json` with `"key":"pkgbuild:other"`; `get("pkgbuild:yay")` is `None`.
- Regression: existing `test_disk_cache_get_set`, `_invalidate`, `_clear` pass unchanged apart from the constructor.

### 7.2 SOL-17

- `sol17_package_invalidation_removes_info` (port, `client.rs` tests, memory-only client from the repro): add `info:paru` and `info:yay-git` entries that must survive. After `invalidate_cache().package("yay")`: `info:yay`, `info:paru,yay` and `comments:yay` are `None`; `info:paru` and `info:yay-git` are `Some`. **Fails on baseline** (run1.log:269).
- `info_key_lists_package_cases` (`cache/mod.rs`): `("info:yay","yay")` true; `("info:paru,yay","yay")` true; `("info:yay-git","yay")` false; `("info:yay","ya")` false; `("comments:yay","yay")` false; `("info:","")` true is acceptable but not asserted (empty names are never cached).
- `package_invalidation_removes_info_on_disk` (`cache/mod.rs` disk tests): wrapper A at a temp dir stores `info:yay`, `info:paru,yay`, `info:paru`; `A.invalidate_info_for_package("yay")`; wrapper B (fresh memory, same dir) reads `None`, `None`, `Some`.
- `try_package_reports_ok_without_cache`: client without cache config; `try_package("yay")` is `Ok`.

### 7.3 SOL-08

- `set_does_not_consume_foreign_temp_file` (`disk.rs` tests): create `pkgbuild/race.tmp` with content `sentinel`, then `set("pkgbuild:race", "v")`; assert `race.tmp` still contains `sentinel` and `get` returns `"v"`. **Fails on baseline**: the old code writes and renames exactly `race.tmp`. Deterministic.
- `unique_temp_names_differ`: two `create_unique_temp` calls for the same path give different paths, both ending in `.tmp`, both in the same directory.
- `sol08_concurrent_writers_same_key` (port from the `disk.rs` hunk) with the counts reduced to 300 writes per writer and the 200 000-byte value: assert `(write_errors, corrupt_reads) == (0, 0)`. It is a race test and may pass on baseline at low counts; it is a regression guard, the deterministic test above is the failing-first one. Keep it under 2 s.

### 7.4 SOL-09

- `sol09_promotion_keeps_remaining_ttl` (`cache/mod.rs` disk tests): seed `search/ttl.json` with `key: "search:ttl"`, `cached_at = now_secs - 10`, `ttl_seconds = 11` (expires at the next whole second). `get` returns `Some`; sleep 2.1 s; `get` returns `None`. **Fails on baseline** (promotion grants 5 min; repro run1.log:235 with a slower 3.1 s variant). The only wall-clock wait in this wave; bounded and with a full second of margin on both sides.
- `remaining_ttl_cases` (`disk.rs`, pure): `(100, 50, 120 s)` → 30 s; `(100, 50, 150 s)` → 0; `(100, 50, 200 s)` → 0; `(u64::MAX - 1, 10, 0)` → `Duration::from_secs(u64::MAX)`.
- `promotion_of_never_expiring_entry` (needs wave 1): `set` with `Duration::MAX` through wrapper A; wrapper B `get` returns `Some` twice (promotion with a huge TTL does not panic and stays valid).

### 7.5 SOL-10

- `sol10_expired_files_are_swept` (port, rewritten without the sleep): seed 50 expired files in `search/` (`key: "search:qN"`, `cached_at: 1`, `ttl_seconds: 1`), then perform `DISK_SWEEP_INTERVAL_WRITES` `set`s on `search:live{N}` keys with a 5-minute TTL. Assert the `.json` count in `search/` equals the number of live keys. **Fails on baseline** (60 files remain, run1.log:242). Deterministic: the first write already sweeps, and the seeded files are expired by about 56 years.
- `sweep_keeps_live_and_legacy_unexpired`: a live keyed entry and a keyless unexpired entry survive a sweep; a `.json` with invalid JSON is removed.
- `sweep_removes_only_stale_temp_files`: two `.tmp` files, one with mtime set 1 hour back via `File::set_modified` (stable since Rust 1.75), one fresh; after `sweep_expired`, only the fresh one remains.
- `sweep_runs_every_interval`: after a sweep, seed an expired file, do `DISK_SWEEP_INTERVAL_WRITES - 1` writes (file still present), then one more (file gone). Asserts the cadence, not timing.

### 7.6 SOL-18

- `sol18_failed_disk_invalidation_reports_error` (port, `#[cfg(unix)]`): set `pkgbuild:yay`, `chmod 0555` on `pkgbuild/`, `invalidate` → `Err(CacheError::Io(_))`; restore `0755` before asserting so the `TempDir` can be removed. Skip when the process can still create a file in the read-only directory (running as root): probe with `fs::File::create(dir.join("probe"))` and return early with an `eprintln!` if it succeeds. **Fails on baseline** (`Ok(())`, run1.log:247).
- `clear_reports_disk_error` (same setup): `clear()` → `Err`; the other subdirectories are still emptied (seed one entry in `search/` and check it is gone).
- `invalidate_missing_key_is_ok`: `invalidate("pkgbuild:never")` → `Ok(())`, on both `DiskCache` and `CacheWrapper`.
- Client-level `try_*` tests (W07-R1-3, `client.rs` tests, `#[cfg(all(feature = "cache-disk", unix))]`): expose the temp-directory constructor as `#[cfg(test)] pub(crate) fn wrapper_at(dir: &Path) -> CacheWrapper` in `cache`, build a client with disk caching disabled and assign `client.cache = Some(wrapper_at(tmp))` (the field is visible to descendant `client` tests, `client.rs:526`). No real `~/.cache` is touched.
  - `try_pkgbuild_propagates_disk_error`: set `pkgbuild:yay`, `chmod 0555` on `pkgbuild/` → `invalidate_cache().try_pkgbuild("yay")` is `Err(CacheError::Io(_))`.
  - `try_package_returns_first_error_and_continues`: set `comments:yay`, `pkgbuild:yay`, `info:yay`; make `comments/` read-only → `try_package("yay")` returns the comments error, and `pkgbuild:yay` and `info:yay` are gone afterwards.
  - Both restore `0755` before asserting and use the same root probe (skip with `eprintln!` when a file can still be created).

### 7.7 SOL-11

No automated test: proving that the permit is free during the cache write needs an injectable cache backend, which does not exist (verify note). The change is four `drop(permit)` lines; the reviewer checks them by reading. The existing `aur` tests (wiremock-free paths) and `tests/cache_integration.rs` (network, not part of the hermetic suite) still compile.

## 8. Verification

All heavy cargo runs through the shared lock and launcher, serially:

```sh
L='flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build'
cargo fmt --all -- --check
$L cargo clippy --all-targets --all-features -- -D warnings
$L cargo clippy --all-targets --no-default-features --features aur -- -D warnings
$L cargo check
$L cargo test --all-features -- --test-threads=1
$L bash -c 'set -e; for f in aur "aur,cache-disk" cache-disk ""; do cargo test --no-default-features ${f:+--features "$f"} -- --test-threads=1; done'
RUSTDOCFLAGS="-D warnings" $L cargo doc --no-deps --all-features
$L cargo semver-checks check-release --release-type minor --all-features
$L cargo semver-checks check-release --release-type minor --default-features
```

Expected: fmt clean; clippy clean in both feature sets (no `allow(dead_code)` left in `disk.rs`); all tests pass, the failing-first tests listed in section 7 failed on the commit-1 baseline (recorded), and the SOL-03, SOL-10 and SOL-17 mutation spot checks from the section 7 procedure fail as expected; `cache-disk` alone compiles (all disk code is behind `aur`); semver-checks reports only minor additions (the six `try_*` methods) and no major change. No dependency changes, so no MSRV run is needed beyond wave 0's `cargo +1.91 check --locked --all-features`, which should still pass. Also run wave 0's `dev/scripts/complexity_report.sh --quiet` and confirm no new function crosses 25.

## 9. CHANGELOG and PR file

Under the `[Unreleased]` skeleton from wave 0 (renamed `[0.4.0]` at release):

```markdown
### Added
- `CacheInvalidator::try_search`, `try_info`, `try_comments`, `try_pkgbuild`, `try_package` and `try_all` return disk-cache removal errors instead of ignoring them. The existing chainable methods are unchanged and remain best-effort.

### Changed
- Disk cache: each entry now records its full key and filenames use an injective `_XX` escape. Cache files written by 0.3.x are treated as misses once and replaced on the next write.
- `CacheWrapper::invalidate` and `CacheWrapper::clear` now return `Err(CacheError::Io)` when a disk file cannot be removed, as their documentation already stated. Removing an entry that does not exist is still `Ok`.
- AUR operations release the archlinux.org request permit as soon as the HTTP response is read, before parsing comment HTML and before cache writes.

### Fixed
- Disk cache no longer returns one key's data for a different key (for example `search:foo_bar` returning the results of `foo bar`, or `pkgbuild:pkg+name` returning `pkg_name`'s PKGBUILD).
- `invalidate_cache().package(name)` now also removes info entries for the package, including batched entries.
- Concurrent writers of the same disk-cache key no longer share one temporary file, which could publish a corrupt entry.
- A disk-cache hit promoted to memory keeps its remaining lifetime instead of a fresh five minutes.
- Expired disk-cache files and stale temporary files are now deleted every 64 disk writes; previously they accumulated forever.
```

Migration hint: none required. Callers who want errors from invalidation: `client.invalidate_cache().package("x")` → `client.invalidate_cache().try_package("x")?`.

PR file: create `dev/PR/PR_wave07-cache-correctness.md` from `.github/PULL_REQUEST_TEMPLATE.md`. Summary: the seven findings with one line each; test list from section 7 with which ones fail on baseline; the note that `try_*` errors are covered at the `CacheWrapper` level; OPEN-1/OPEN-2 resolutions; the CHANGELOG entries; "No deprecations". Document only the final state relative to `main`.

## 10. Cross-wave dependencies and file ownership

### 10.1 Files this wave edits

`src/cache/disk.rs`, `src/cache/memory.rs`, `src/cache/mod.rs`, `src/client.rs` (only `CacheInvalidator`, `:709-855`, plus the `use` line `:16`), `src/aur/search.rs`, `src/aur/info.rs`, `src/aur/comments.rs`, `src/aur/pkgbuild.rs` (one `permit` rename + `drop` each, in the public async fn, not in `perform_*`), `CHANGELOG.md`, `dev/PR/PR_wave07-cache-correctness.md`.

### 10.2 Overlaps and order

| Wave | Overlap | Order / contract |
| --- | --- | --- |
| 0 | CHANGELOG `[Unreleased]` skeleton; pinned clippy; semver and rustdoc gates; `lru 0.18.2` | **Required before.** This wave needs no `test_support` fake tools (no subprocesses); it only uses `tempfile`. |
| 1 (SOL-V-01) | `cache/memory.rs` `CacheEntry.expires_at: Option<Instant>` and `checked_add`; `cache/disk.rs` saturating expiry; wave 1 test `disk_huge_ttl_is_not_expired` builds a `DiskCacheEntry` literal | **Required before.** Build on the `Option<Instant>` form; step 4 relies on `checked_add` → `None` for huge promotion TTLs. Step 3 adds the `key` field, so update wave 1's literal to include `key: None` (or switch it to the shared `expired_at` helper). Keep wave 1's `<` boundary and saturation. |
| 3 (SOL-12) | `aur/search.rs`, `aur/info.rs` (below `error_for_status()` in `perform_*`) | Different hunks. Merge after wave 3 if possible to rebase once. |
| 6 (SOL-05/06/16) | `client.rs` limiter and retry loop; `perform_*` helpers and the PKGBUILD limiter in `aur/*.rs` | Wave 6 says "either order" for `client.rs:833-837`. Recommended: **merge wave 7 after wave 6**, because step 9 sits a few lines below wave 6's `aur/pkgbuild.rs:72-101` rewrite. Do not run both as writers on the same checkout. Step 9 does not change when the permit is acquired, so wave 6's spacing tests are unaffected. |
| 9 (SON-17, SOL-20) | `client.rs` builder/env area | Separate hunks; either order. |
| 11 (Pacsea) | None (10.3) | Nothing to migrate. |

Recommended merge order into `release/0.4.0`: 0 → 1 → 3 → 6 → 7. Wave 7 provides nothing other waves depend on.

### 10.3 Pacsea

- `pacsea/Cargo.toml:25-32` pins `arch-toolkit = "=0.3.0"` with `default-features = false` and features `aur, deps, index, install, news, sandbox`: **`cache-disk` is not enabled**.
- `grep -rn "cache_config\|CacheConfig\|invalidate_cache\|CacheWrapper\|cache_key_\|arch_toolkit::cache" pacsea/src` finds no match; `src/integrations/arch_toolkit/mod.rs:30` documents that "AUR retries and toolkit caches are disabled". Pacsea touches no cache API.
- The only change Pacsea executes is step 9 (permit released before parsing comments). No code change or test change in wave 11.

## 11. Risks and rollback

- **One-time cache miss storm after upgrade.** Every 0.3.x disk entry misses once. Only disk-cache users are affected, and each key refetches once. Mitigation: CHANGELOG entry.
- **Sweep cost on large cache directories.** A sweep opens every `.json` file and scans it (no payload allocation). With thousands of multi-MiB search results this can take noticeable time on the write that triggers it, on an async thread (SOL-11 is deferred). Mitigation: once per 64 writes; files are small in practice. If it shows up in profiles, lower the frequency or move the sweep into `spawn_blocking` with the SOL-11 follow-up.
- **Sharing a cache directory with a 0.3.x process.** 0.3.x ignores the unknown `key` field and reads 0.4.0 files with its own lossy names; 0.4.0 ignores keyless files until they expire and then sweeps them. No crash either way.
- **`clear()` racing another writer's temp file.** The other writer's rename then fails with `NotFound` and its `set` returns `Err`, which `CacheWrapper::set` ignores (`mod.rs:333-336`). Same as today.
- **New `Err` from `CacheWrapper::invalidate`/`clear`.** A direct caller that `unwrap`s may now panic on a read-only cache directory. This matches the documented contract; CHANGELOG under Changed.
- **Rollback:** revert the wave's merge commit. Files written by 0.4.0 stay readable by 0.3.x (extra field ignored), so no data cleanup is needed.

## 12. Acceptance criteria

- [ ] `DiskCacheEntry` has `#[serde(default)] key: Option<String>`; `get` returns `None` for a missing or different key (tests 7.1).
- [ ] `encode_key_part_examples` and `file_paths_are_distinct_for_distinct_keys` pass; `.json` extension and the four subdirectories unchanged.
- [ ] `sol03_…`, `sol17_…`, `set_does_not_consume_foreign_temp_file`, `sol09_…`, `sol10_…`, `sol18_…` pass and were shown failing on baseline (PR file lists the evidence).
- [ ] `CacheInvalidator::package` removes `info:yay` and `info:paru,yay` but keeps `info:paru` and `info:yay-git`, in memory and on disk.
- [ ] Temp files are created with `create_new`, named `<stem>.<pid>-<n>.tmp`, and removed on write/rename failure.
- [ ] `CacheWrapper::get` promotes with the remaining TTL; no `Duration::from_mins(5)` left in `cache/mod.rs`.
- [ ] `sweep_expired` has a caller in `set`, no `#[allow(dead_code)]`, and nothing new runs in `DiskCache::new`/`ArchClient::build`.
- [ ] `CacheWrapper::invalidate`/`clear` propagate disk errors; `NotFound` is `Ok`; `path.exists()` pre-check removed.
- [ ] Six `try_*` methods exist with rustdoc and `# Errors`; chainable methods delegate to them; no deprecations.
- [ ] `drop(permit)` precedes the cache write in all four AUR operations, and precedes `parse_comments_html` in `comments`.
- [ ] Section 8 commands pass; semver-checks shows only additions; CHANGELOG and PR file match section 9.

## 13. Branch

`wave07/cache-correctness`, branched from `release/0.4.0` after waves 0, 1, 3 and 6 are merged; merged back into `release/0.4.0`.

## Discovered while planning

Pre-existing, outside this wave's findings; listed for the orchestrator, not fixed here.

- `MemoryCache::new` uses `.expect("capacity.max(1) should always be >= 1")` in non-test code (`src/cache/memory.rs:59-61`), against the no-`expect` rule. Unreachable in practice (`NonZeroUsize::new(x.max(1))` is always `Some`); `NonZeroUsize::MIN.max(...)` or `NonZeroUsize::new(..).unwrap_or(NonZeroUsize::MIN)` would remove it. Wave 7 may fold this in only if the reviewer agrees, since it touches the same file.
- `ArchClientBuilder::build` maps a cache-creation `CacheError` into `ArchToolkitError::Parse("Failed to create cache: …")` (`src/client.rs:1232-1237`), so a missing or unwritable cache directory surfaces as a parse error. Changing the variant is a behavior change for callers matching on it; candidate for wave 3's error work or a breaking release.
- `MemoryCache::get` runs `cleanup_expired` (a full scan) on every read (`src/cache/memory.rs:112`), O(n) per lookup at the configured capacity (default 100). Minor; not a correctness issue.
