# Wave 3: stop reporting failure as success

Base: `release/0.4.0` after waves 0 and 1 are merged (source baseline `1880a32`, v0.3.0). Branch `wave03/failure-reporting`, merged into `release/0.4.0`.

## 1. Goal

Several arch-toolkit functions turn a failure into an empty success. An AUR search that the server rejects ("Too many package results.") comes back as `Ok([])`, so Pacsea shows "no results". A reverse-dependency analysis whose `pacman -Qi` call fails reports zero dependents, so a removal looks safe when nothing was checked. One repository that pacman does not know (for example a `repos.conf` entry not yet applied to `pacman.conf`) fails the whole official-index refresh, while the default list silently assumes `multilib` exists. The fetched index loses the pacman.conf repository order, so a package that exists in two repositories resolves to the lower-priority one. The installed/explicit cache refreshes wipe the caller's cache and return `Ok` when pacman fails, and `spawn_index_refresh` panics outside a Tokio runtime. After this wave, AUR error envelopes and failed reverse-dependency queries return `Err` in place (D2, D3), and new additive APIs (an options-based index fetch with per-repository failure reporting, `try_refresh_*` and `try_spawn_index_refresh`) report failures through a new typed `IndexError`. The old index functions keep their behavior and are deprecated.

## 2. Scope

| ID | Sev | One line |
| --- | --- | --- |
| SOL-12 | high | `aur/search.rs`, `aur/info.rs`: an RPC body with `type: "error"`, a non-empty `error`, or no `results` array returns `Err(Parse)` instead of `Ok([])` (D2, in place). |
| AST-05 | high | `deps/reverse.rs`: `pacman -Qi` failures other than "package not found" make `ReverseDependencyAnalyzer::analyze` return `Err` (D3, in place). |
| SON-02 | medium | New `index::fetch_official_index_with(_async)`: one unknown repository is reported, not fatal. |
| SON-03 | medium | The new fetch keeps caller (pacman.conf) repository order, dedups first-seen, and resolves duplicate names first-wins via the new `OfficialIndex::from_packages`. |
| SON-07 | low | New `#[non_exhaustive]` `IndexError` (`ToolMissing`, `ToolFailed { status, stderr }`, `Cancelled`, ...) plus `From<IndexError> for ArchToolkitError`. `ArchToolkitError` is unchanged. |
| SON-08 (fetch part) | low | The new fetch path keeps wave 1's `--` and option-like guard; an option-like repository name becomes a reported `InvalidName` failure. |
| SON-09 | low | New `try_refresh_installed_cache` / `try_refresh_explicit_cache` (+ async) return `Err` and leave the cache untouched. Deprecate the four `refresh_*_cache` functions and `index::get_installed_packages`. |
| SON-14 | low | New `try_spawn_index_refresh` returns `Err(IndexError::NoRuntime)` instead of panicking; `# Panics` section on `spawn_index_refresh`. |

**Non-goals**

- archweb API fallback fixes (SON-12, SON-V-02, D7): wave 5. This wave does not touch `fetch_via_api`; see OPEN-1 for how the new fetch relates to it.
- `OfficialIndex::get` / deprecating `find_package_by_name` (SON-11): wave 5. Atomic save (SON-04): wave 5. Subprocess deadlines and output caps (AST-16): wave 5. One `pacman -Qi` snapshot per analysis (AST-15): wave 5.
- Constructors for `OfficialPackage`/`OfficialIndex` (SON-13): wave 9. This wave adds only `OfficialIndex::from_packages`, which wave 9 must reuse, not duplicate.
- No `#[non_exhaustive]` on `ArchToolkitError`, no new variant on it, no field on `ReverseDependencyReport`.
- No `ReverseDependencyAnalyzer::analyze_with_diagnostics` (OPEN-4), no `spawn_index_refresh_on(&Handle, ..)` (OPEN-3).
- No change to `has_installed_required_by` / `get_installed_required_by` results (documented as returning `false`/empty on failure).
- No README or wiki edits (`AGENTS.md`); README still shows `fetch_official_index` and `index::get_installed_packages` (listed in "Discovered while planning").

## 3. Decisions applied

- **D2 (SOL-12):** fix in place. Real empty results (`results: []` with a non-error `type`) stay `Ok([])`. The error variant is the existing `ArchToolkitError::Parse`; no new variant.
- **D3 (AST-05):** fix in place. `error: package '<name>' was not found` (exit 1) stays a skip for roots and dependents. Every other failure, including pacman being absent, returns `Err` from `analyze`.
- **D4 (SON-02/03/07/08):** a new options-based fetch API plus deprecation of `fetch_official_index`, `fetch_official_index_async`, `fetch_official_index_for_repos`, `fetch_official_index_for_repos_async`. The legacy functions keep their exact behavior (alphabetical repo sort, all-or-nothing, last-wins name map), which wave 0's tests pin. `find_package_by_name` is deprecated in wave 5, not here.
- **D6:** every deprecation uses `since = "0.4.0"`; replacements ship in the same release; Pacsea migrates in wave 11.
- **D7:** the fallback is fixed in place by wave 5 inside the (now deprecated) `fetch_official_index_async`. The new fetch does not call it (OPEN-1).
- Ground rule 4 (in-place vs additive): SOL-12 and AST-05 restore what the rustdoc promises ("Returns empty vector if no results found"; "can return an `ArchToolkitError` if underlying `pacman` commands fail"). SON-02/03/09 change documented behavior, so they are additive with deprecation. SON-14 is additive with no deprecation (the old function is correct inside a runtime).

**OPEN items (each has a default so the implementer is not blocked):**

- **OPEN-1, API fallback in the new fetch.** The archweb fallback only knows `core`/`extra`/`multilib`, has returned an empty index as `Ok` in every release (D7), and cannot serve derivative repositories. **Default:** `fetch_official_index_with(_async)` is pacman-only. Wave 5 fixes the fallback in place and decides whether to expose it as its own public function (for example `index::fetch_official_index_from_api(client)`); if it does, wave 5 appends "for the archweb API fallback use `arch_toolkit::index::<new fn>`" to the `fetch_official_index_async` deprecation note. `IndexFetchOptions` is `#[non_exhaustive]`, so a later fallback option stays additive.
- **OPEN-2, duplicate-name precedence after reload.** `OfficialIndex::from_packages` builds a first-wins name map. `load_from_disk` and the public `rebuild_name_index` keep their last-wins behavior (changing a `pub fn`'s precedence is observable, per the SON-03 verify note). A saved index reloaded through `load_from_disk` therefore resolves duplicates last-wins again. **Default:** document this in the `from_packages` rustdoc and recommend `OfficialIndex::from_packages(loaded.pkgs)` after loading. Wave 5 (SON-11) settles whether the new strict `OfficialIndex::get` follows the first-wins rule.
- **OPEN-3, `spawn_index_refresh_on(&tokio::runtime::Handle, ..)`.** It would put a Tokio type into the public API for a case `Handle::enter()` plus `try_spawn_index_refresh` already covers. **Default:** do not add it.
- **OPEN-4, `analyze_with_diagnostics`.** No consumer needs partial reports; Pacsea only needs `Err`. **Default:** do not add it.

## 4. Public API changes

All new items are behind the `index` feature unless noted. Every new item gets What/Inputs/Output/Details rustdoc and an `# Errors` section where it returns `Result` (clippy `missing_errors_doc` is denied through `pedantic`).

### 4.1 New types in `src/types/index.rs`

```rust
/// Options for [`crate::index::fetch_official_index_with`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct IndexFetchOptions {
    /// Stop at the first repository that fails instead of reporting it.
    strict: bool,
}

impl IndexFetchOptions {
    /// Lenient defaults: per-repository failures are reported, not fatal.
    #[must_use]
    pub const fn new() -> Self { Self { strict: false } }
    /// `true`: the first failing repository ends the fetch with `IndexError::RepositoryFailed`.
    #[must_use]
    pub const fn strict(mut self, strict: bool) -> Self { self.strict = strict; self }
    /// Whether strict mode is enabled.
    #[must_use]
    pub const fn is_strict(&self) -> bool { self.strict }
}

/// Why one repository could not be listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RepoFailureKind {
    /// pacman reported `error: repository "<name>" was not found.`
    UnknownRepository,
    /// The name starts with `-`; pacman was not run (no valid repository name does).
    InvalidName,
    /// pacman exited unsuccessfully for another reason.
    CommandFailed,
}
// impl std::fmt::Display for RepoFailureKind:
//   UnknownRepository -> "repository is not configured in pacman.conf"
//   InvalidName       -> "repository name starts with '-'"
//   CommandFailed     -> "pacman -Sl failed"

/// One repository that could not be listed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepoFetchFailure {
    /// Repository name as passed by the caller.
    pub repo: String,
    /// Classified reason.
    pub kind: RepoFailureKind,
    /// pacman exit code; `None` when pacman was not run or was killed by a signal.
    pub status: Option<i32>,
    /// pacman's stderr, trimmed; empty for `InvalidName`.
    pub stderr: String,
}
// impl std::fmt::Display for RepoFetchFailure: "{repo}: {kind}" and, when stderr is
// non-empty, " ({stderr})". Example:
//   multilib: repository is not configured in pacman.conf (error: repository "multilib" was not found.)

/// Result of [`crate::index::fetch_official_index_with`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct IndexFetchReport {
    /// Packages in caller repository order, built with [`OfficialIndex::from_packages`].
    pub index: OfficialIndex,
    /// Repositories that were listed successfully, in query order.
    pub fetched_repos: Vec<String>,
    /// Repositories that failed, in query order.
    pub failures: Vec<RepoFetchFailure>,
}

impl RepoFetchFailure {
    /// What: Build a failure record (for adapters and downstream test fixtures).
    /// Inputs: `repo` as passed by the caller, classified `kind`, pacman exit `status`
    /// (`None` when pacman did not run or was killed by a signal), raw `stderr`.
    /// Output: the record, with `stderr` trimmed (the same normalization the fetch applies).
    /// Details: the crate's fetch code constructs failures only through this function.
    #[must_use]
    pub fn new(repo: String, kind: RepoFailureKind, status: Option<i32>, stderr: String) -> Self;
}

impl IndexFetchReport {
    /// What: Build a report (for adapters and downstream test fixtures).
    /// Inputs: the built `index`, the successfully listed `fetched_repos` and the `failures`,
    /// both in query order.
    /// Output: the report as given; no reordering or validation.
    /// Details: invariant upheld by `fetch_official_index_with` (not enforced here): a repository
    /// appears in at most one of the two lists. The crate's fetch code uses this constructor.
    #[must_use]
    pub const fn new(index: OfficialIndex, fetched_repos: Vec<String>, failures: Vec<RepoFetchFailure>) -> Self;

    /// `true` when no repository failed.
    #[must_use]
    pub const fn is_complete(&self) -> bool { self.failures.is_empty() }
    /// Drop the per-repository details and keep the index.
    #[must_use]
    pub fn into_index(self) -> OfficialIndex { self.index }
}

impl OfficialIndex {
    /// What: Build an index whose name map keeps the FIRST package for each lowercase name.
    /// Details: matches pacman, which uses the first repository in pacman.conf order.
    /// `rebuild_name_index` keeps its legacy last-wins behavior; after `load_from_disk`,
    /// rebuild with `OfficialIndex::from_packages(index.pkgs)` to restore first-wins (OPEN-2).
    #[must_use]
    pub fn from_packages(pkgs: Vec<OfficialPackage>) -> Self;
}
```

`from_packages` body: `name_to_idx.reserve(pkgs.len())`, then for each `(i, pkg)` `entry(pkg.name.to_lowercase()).or_insert(i)`. It does not reorder or dedup `pkgs`.

`IndexFetchOptions` keeps its field private (the builder is the only construction path). `RepoFetchFailure` and `IndexFetchReport` have public (mutable) fields for reading; `#[non_exhaustive]` blocks struct-literal construction outside the crate, so fields can be added later, and the public `new` constructors above are the external construction path (AGENTS.md: constructors for growing public types). A public-path integration test in `tests/index_integration.rs` (`index_report_types_constructible_downstream`) builds both through `new` only. `IndexFetchOptions` is deliberately not `Copy` (removing `Copy` later would be breaking), so the sync function takes it by reference.

### 4.2 New error type in `src/error.rs`

`#[cfg(feature = "index")]`, next to `ArchToolkitError`. No `reqwest` type appears in its fields.

```rust
/// Typed failure of the index APIs added in 0.4.0.
#[cfg(feature = "index")]
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum IndexError {
    /// The external tool is not installed or not on PATH (spawn returned `NotFound`).
    #[error("{tool} is not installed or not on PATH; install it or run on an Arch-based system")]
    #[non_exhaustive]
    ToolMissing { tool: String },

    /// The tool could not be started for another reason (permissions, resource limits).
    #[error("failed to run `{command}`: {source}")]
    #[non_exhaustive]
    Spawn { command: String, #[source] source: std::io::Error },

    /// The tool ran and exited unsuccessfully.
    #[error("`{command}` failed ({status_text}): {stderr}")]   // see Display note below
    #[non_exhaustive]
    ToolFailed { command: String, status: Option<i32>, stderr: String },

    /// Strict fetch: the first repository that failed.
    #[error("repository fetch failed: {failure}")]
    #[non_exhaustive]
    RepositoryFailed { failure: RepoFetchFailure },

    /// Every requested repository failed; nothing was fetched.
    #[error("no repository could be listed with pacman -Sl: {joined}")]   // see Display note
    #[non_exhaustive]
    AllRepositoriesFailed { failures: Vec<RepoFetchFailure> },

    /// The caller passed an empty repository list.
    #[error("no repositories were given; pass detect_enabled_repos() or an explicit list")]
    NoRepositories,

    /// No Tokio runtime is running on the calling thread.
    #[error("no Tokio runtime is running on this thread; call from inside a runtime or enter one first")]
    NoRuntime,

    /// The background refresh was cancelled before it finished.
    #[error("background index refresh was cancelled")]
    Cancelled,

    /// A spawned or blocking task panicked or failed to join.
    #[error("background task failed: {message}")]
    #[non_exhaustive]
    TaskFailed { message: String },

    /// An error produced by caller-supplied code (the future given to `try_spawn_index_refresh`).
    #[error(transparent)]
    Toolkit(ArchToolkitError),
}
```

Display note: `ToolFailed` renders the status as `exit status 1` or `terminated by a signal`, and `AllRepositoriesFailed` joins the failures with `"; "`. Use a private helper for each (thiserror's `.field` argument form). If that form trips `clippy::ref_option`, give the two variants a manual `Display` through private newtypes instead. Keep the texts above.

Struct variants are `#[non_exhaustive]` too, so fields can be added later. Callers match with `IndexError::ToolFailed { status, .. }`.

**`From<IndexError> for ArchToolkitError` is possible without new variants.** Both types are local, the impl is new, and `ArchToolkitError` stays as is. Mapping (exhaustive `match` inside the crate, so a future `IndexError` variant forces an update here):

| `IndexError` | `ArchToolkitError` |
| --- | --- |
| `Toolkit(e)` | `e` (lossless round-trip) |
| `NoRepositories` | `InvalidInput(error.to_string())` |
| `Cancelled` | `Parse("background index refresh was cancelled")`, the text `IndexRefreshHandle::wait` already uses |
| every other variant | `Parse(error.to_string())` |

`Parse` is what the legacy functions return today for pacman missing, failing or a failed join, so `?` from an `ArchToolkitError` context keeps the same variant callers already see. The `io::Error` source of `Spawn` is flattened into the message; callers who need it use `IndexError` directly. Do not add `From<ArchToolkitError> for IndexError` (it would make `?` silently pick a conversion in mixed code).

### 4.3 New functions

`src/index/fetch.rs`:

```rust
/// Fetch the official index for `repos` in the given order with per-repository failure reporting.
/// # Errors: NoRepositories, ToolMissing, Spawn, RepositoryFailed (strict), AllRepositoriesFailed.
pub fn fetch_official_index_with<S: AsRef<str>>(
    repos: &[S],
    options: &IndexFetchOptions,
) -> std::result::Result<IndexFetchReport, IndexError>;

/// Async twin; runs the sync version in `tokio::task::spawn_blocking`. A failed join maps to
/// `IndexError::TaskFailed`.
pub async fn fetch_official_index_with_async(
    repos: Vec<String>,
    options: IndexFetchOptions,
) -> std::result::Result<IndexFetchReport, IndexError>;
```

`src/index/installed.rs` and `src/index/explicit.rs` (`#[allow(clippy::implicit_hasher)]` as on the existing functions):

```rust
pub fn try_refresh_installed_cache(
    cache: Option<&mut HashSet<String>>,
) -> std::result::Result<HashSet<String>, IndexError>;

pub async fn try_refresh_installed_cache_async(
    cache: Option<&mut HashSet<String>>,
) -> std::result::Result<HashSet<String>, IndexError>;

pub fn try_refresh_explicit_cache(
    mode: InstalledPackagesMode,
    cache: Option<&mut HashSet<String>>,
) -> std::result::Result<HashSet<String>, IndexError>;

pub async fn try_refresh_explicit_cache_async(
    mode: InstalledPackagesMode,
    cache: Option<&mut HashSet<String>>,
) -> std::result::Result<HashSet<String>, IndexError>;
```

Contract: on success the cache is replaced with the result (`clone_from`, as today) and the set is returned. On any failure, `Err` is returned and the cache is not touched. Errors: `ToolMissing { tool: "pacman" }`, `Spawn`, `ToolFailed { command: "pacman -Qq" | "pacman -Qeq" | "pacman -Qetq", .. }`, and for the async twins `TaskFailed`.

`src/index/refresh.rs`:

```rust
/// Like `spawn_index_refresh`, but returns `Err(IndexError::NoRuntime)` outside a Tokio runtime.
pub fn try_spawn_index_refresh<F>(refresh: F) -> std::result::Result<IndexRefreshHandle, IndexError>
where
    F: Future<Output = Result<OfficialIndex>> + Send + 'static;

impl IndexRefreshHandle {
    /// Await the result with typed errors: caller error -> `Toolkit`, cancellation -> `Cancelled`,
    /// panic or other join failure -> `TaskFailed`.
    pub async fn wait_detailed(self) -> std::result::Result<OfficialIndex, IndexError>;
}
```

`try_spawn_index_refresh` uses `tokio::runtime::Handle::try_current()` (available with tokio's `rt` feature, already enabled), then `handle.spawn(refresh)`. `wait_detailed` gives `Cancelled` its producer; `wait` is unchanged.

### 4.4 Re-exports

`src/index/mod.rs` (replace the current `installed`, `explicit`, `refresh` and `fetch` `pub use` blocks; split the deprecated names so each `#[allow(deprecated)]` covers only them):

```rust
pub use crate::types::index::{
    IndexFetchOptions, IndexFetchReport, IndexQueryResult, InstalledPackagesMode,
    MirrorDiscoveryLimits, MirrorInfo, OfficialIndex, OfficialPackage, RepoFailureKind,
    RepoFetchFailure,
};
pub use crate::error::IndexError;

pub use installed::{is_installed, try_refresh_installed_cache, try_refresh_installed_cache_async};
#[allow(deprecated)]
pub use installed::{get_installed_packages, refresh_installed_cache, refresh_installed_cache_async};

pub use explicit::{is_explicit, try_refresh_explicit_cache, try_refresh_explicit_cache_async};
#[allow(deprecated)]
pub use explicit::{refresh_explicit_cache, refresh_explicit_cache_async};

pub use refresh::{IndexRefreshHandle, spawn_index_refresh, try_spawn_index_refresh};

#[cfg(feature = "index")]
pub use fetch::{
    detect_enabled_repos, detect_enabled_repos_from, fetch_official_index_with,
    fetch_official_index_with_async,
};
#[cfg(feature = "index")]
#[allow(deprecated)]
pub use fetch::{
    fetch_official_index, fetch_official_index_async, fetch_official_index_for_repos,
    fetch_official_index_for_repos_async,
};
```

`src/prelude.rs` (index block):

```rust
#[cfg(feature = "index")]
pub use crate::index::{
    IndexError, IndexFetchOptions, IndexFetchReport, IndexRefreshHandle, detect_enabled_repos,
    fetch_arch_mirrors, fetch_mirrors_from, fetch_official_index_with, generate_mirrorlist,
    load_from_disk, load_from_disk_or_default, save_to_disk, search_official,
    spawn_index_refresh, try_spawn_index_refresh,
};
#[cfg(feature = "index")]
#[allow(deprecated)]
pub use crate::index::{fetch_official_index, fetch_official_index_for_repos};
```

`src/lib.rs` (types only, matching how the root already exports index types but no index functions):

```rust
#[cfg(feature = "index")]
pub use types::index::{
    IndexFetchOptions, IndexFetchReport, IndexQueryResult, InstalledPackagesMode,
    MirrorDiscoveryLimits, MirrorInfo, OfficialIndex, OfficialPackage, RepoFailureKind,
    RepoFetchFailure,
};

#[cfg(feature = "index")]
pub use error::IndexError;
```

`src/types/mod.rs`: no change.

### 4.5 Deprecations (exact text)

```rust
// src/index/fetch.rs
#[deprecated(since = "0.4.0", note = "use `arch_toolkit::index::fetch_official_index_with` with `arch_toolkit::index::detect_enabled_repos()` instead; this function queries a fixed core/extra/multilib list and fails entirely when one of them is not configured")]
pub fn fetch_official_index() -> Result<OfficialIndex>

#[deprecated(since = "0.4.0", note = "use `arch_toolkit::index::fetch_official_index_with` instead; this function fails entirely when one repository is unknown and orders packages by repository name instead of pacman.conf order")]
pub fn fetch_official_index_for_repos(repos: &[&str]) -> Result<OfficialIndex>

#[deprecated(since = "0.4.0", note = "use `arch_toolkit::index::fetch_official_index_with_async` with `arch_toolkit::index::detect_enabled_repos()` instead; this function queries a fixed core/extra/multilib list, so the pacman attempt fails when one of them is not configured, and it then falls back to the archweb API (with the `aur` feature); the replacement is pacman-only and reports per-repository failures")]
pub async fn fetch_official_index_async() -> Result<OfficialIndex>

#[deprecated(since = "0.4.0", note = "use `arch_toolkit::index::fetch_official_index_with_async` instead; this function fails entirely when one repository is unknown and orders packages by repository name instead of pacman.conf order")]
pub async fn fetch_official_index_for_repos_async(repos: Vec<String>) -> Result<OfficialIndex>

// src/index/installed.rs
#[deprecated(since = "0.4.0", note = "use `arch_toolkit::index::try_refresh_installed_cache` instead; this function clears the cache and returns an empty set when pacman fails")]
pub fn refresh_installed_cache(..)

#[deprecated(since = "0.4.0", note = "use `arch_toolkit::index::try_refresh_installed_cache_async` instead; this function clears the cache and returns an empty set when pacman fails")]
pub async fn refresh_installed_cache_async(..)

#[deprecated(since = "0.4.0", note = "use `arch_toolkit::index::try_refresh_installed_cache(None)` (or `arch_toolkit::deps::get_installed_packages` with the `deps` feature) instead; this function returns an empty set when pacman fails")]
pub fn get_installed_packages() -> Result<HashSet<String>>

// src/index/explicit.rs
#[deprecated(since = "0.4.0", note = "use `arch_toolkit::index::try_refresh_explicit_cache` instead; this function clears the cache and returns an empty set when pacman fails")]
pub fn refresh_explicit_cache(..)

#[deprecated(since = "0.4.0", note = "use `arch_toolkit::index::try_refresh_explicit_cache_async` instead; this function clears the cache and returns an empty set when pacman fails")]
pub async fn refresh_explicit_cache_async(..)
```

Only `index::get_installed_packages` is deprecated. `deps::get_installed_packages` (in the prelude) is unaffected.

## 5. Behavior changes without compiler signal

| Change | Who sees it | CHANGELOG |
| --- | --- | --- |
| `ArchClient::aur().search` / `search_with_limit` / `AurApi::search` return `Err(Parse)` for an RPC error envelope or a body without a `results` array (was `Ok([])`). | Pacsea `integrations/arch_toolkit/aur.rs:37` (search) and `:60` (details): today "Too many package results." shows up as "no AUR results"; after the bump it arrives in the "check the network" error arm. Wave 11 adjusts the message. With caching on, the error is not cached (the `?` at `search.rs:95` returns before `cache.set`), so false empty results stop being cached. | Fixed |
| `aur().info` / `AurApi::info` same. | Pacsea details/AUR info paths. | Fixed |
| `ReverseDependencyAnalyzer::analyze` returns `Err` when `pacman -Qi` fails for a reason other than "package not found", including pacman being absent (was `Ok` with 0 dependents, root logged as "not installed"). | Pacsea `integrations/arch_toolkit/deps.rs:52`: the existing `Err` arm returns an empty report, so Pacsea's UI still says "0 dependents" until wave 11 adds a "could not determine" state. | Fixed |
| An option-like root or dependent name (`-x`) in `analyze` is a skip, as before; wave 1's guard result is reclassified as "not found". | Nobody observable. | none |
| Deprecation warnings for the nine functions in 4.5. Under `-D warnings` they are errors. | Pacsea: `fetch_official_index_for_repos_async` at `integrations/arch_toolkit/index.rs:46`. No Pacsea calls to the refresh functions or `index::get_installed_packages` (Pacsea's `crate::index::refresh_*` are its own). | Deprecated |

The legacy index functions keep their output exactly, including sort order and error texts (wave 0 tests pin them).

## 6. Implementation steps

Each step is one commit. Run `cargo fmt --all` and the feature-specific clippy line after each.

### Step 1: `IndexError` and the new index types

1. `src/error.rs`: add `IndexError` (4.2) under `#[cfg(feature = "index")]`, with a module-level `use crate::types::index::RepoFetchFailure;` under the same cfg. Add `impl From<IndexError> for ArchToolkitError` with the table in 4.2. Private helpers `describe_exit_status(Option<i32>) -> String` and `join_failures(&[RepoFetchFailure]) -> String` with rustdoc.
2. `src/types/index.rs`: add `IndexFetchOptions`, `RepoFailureKind` (+ `Display`), `RepoFetchFailure` (+ `Display`), `IndexFetchReport`, `OfficialIndex::from_packages` (4.1). Keep `rebuild_name_index` and `find_package_by_name` untouched.
3. Re-exports from 4.4 for the types only (`index/mod.rs`, `prelude.rs`, `lib.rs`). The function re-exports follow in their steps.
4. Unit tests from 7.4 (`from_packages`, conversions, `Send + Sync`).

### Step 2: shared `pacman -Sl` runner and the new fetch (SON-02, SON-03, SON-08)

In `src/index/fetch.rs`:

1. Extract the per-repository part of `fetch_via_pacman` into a private helper:

   ```rust
   /// Outcome of one `pacman -Sl -- <repo>` call.
   enum RepoListing {
       Listed(Vec<OfficialPackage>),
       Rejected { status: Option<i32>, stderr: String },
       InvalidName,
   }
   fn list_repo(repo: &str) -> std::io::Result<RepoListing>;
   ```

   It keeps wave 1's `is_option_like` early return (as `InvalidName`, no subprocess), `END_OF_OPTIONS`, `LC_ALL=C`/`LANG=C`, null stdin, the line parser and the `repo_part != repo` sanity check, and returns packages in pacman's output order. `Err(io::Error)` means the spawn failed.
2. Rewrite `fetch_via_pacman` (legacy) on top of `list_repo`. Its error texts stay byte-identical: spawn error → `Parse("Failed to execute pacman -Sl {repo}: {e}")`; `Rejected` → `Parse("pacman -Sl {repo} failed: {stderr}")` with the untrimmed lossy stderr as today; `InvalidName` → wave 1's `Parse("pacman -Sl {repo} skipped: repository name starts with '-'")`. It keeps the sort by `(repo, name)`, `dedup_by`, and `rebuild_name_index`. Wave 0 tests 1-6 must pass unchanged.
3. Add `fn classify_sl_failure(repo: &str, stderr: &str) -> RepoFailureKind`: `UnknownRepository` when a trimmed stderr line equals `error: repository "<repo>" was not found.`, else `CommandFailed`. pacman exits 1 for every error, so the exit code cannot tell them apart. Evidence (pacman 7.1.0, `LC_ALL=C`): `pacman -Sl -- nosuchrepo` → exit 1, `error: repository "nosuchrepo" was not found.`; `pacman -Sl -- Core` → the same (names are case-sensitive). A misclassification only changes `kind`; the lenient path treats both kinds the same.
4. Add `fetch_official_index_with` (4.3):
   - Empty `repos` → `Err(NoRepositories)` without spawning.
   - Dedup the repo list first-seen by exact string (pacman names are case-sensitive; a repeated name is queried once).
   - For each repo in order, call `list_repo`:
     - `Err(e)` with `e.kind() == NotFound` → return `Err(ToolMissing { tool: "pacman" })`. This applies in both modes and discards partial results, because no later repository can succeed.
     - Any other `Err(e)` → return `Err(Spawn { command: format!("pacman -Sl -- {repo}"), source: e })`.
     - `Rejected` / `InvalidName` → build a `RepoFetchFailure` (`status` from the exit code, trimmed `stderr`), `tracing::warn!(repo, kind, "skipping repository in official index fetch")`. In strict mode return `Err(RepositoryFailed { failure })`; otherwise push it to `failures`.
     - `Listed(pkgs)` → push each package whose `(repo, name)` is not yet in a `HashSet<(String, String)>` (first seen wins), then push the repo to `fetched_repos`.
   - If `fetched_repos` is empty, return `Err(AllRepositoriesFailed { failures })`. An index with nothing in it never comes back as `Ok`.
   - Build `index` with `OfficialIndex::from_packages(pkgs)`. Do not sort. Packages that share a name across repositories (for example `endeavouros/dracut` and `extra/dracut`) both stay in `pkgs`, as in the legacy fetch, so search shows both. The name map points at the first one.
   - Keep it below complexity 25 by moving the per-repo match into `fn record_repo_outcome(..)`.
5. Add `fetch_official_index_with_async`: `spawn_blocking(move || fetch_official_index_with(&repos, &options))`; a `JoinError` becomes `TaskFailed { message: e.to_string() }`.
6. Apply the deprecations in 4.5 to the four legacy functions. Rewrite their rustdoc examples to show the replacement (wave 0's `#![doc(test(attr(deny(deprecated))))]` fails a doctest that calls a deprecated item). Where an example must keep the old call, start it with `# #![allow(deprecated)]`. Mark wave 0's unit tests that call `fetch_official_index()` (tests 4, 5, 6) with `#[allow(deprecated)]` on the test function.
7. Function re-exports from 4.4 (fetch part).

How the repo order feeds in: `detect_enabled_repos()` returns `[section]` names in pacman.conf declaration order, with sections from `Include =` files inserted where the include line sits, one level deep. That is pacman's search order ("repositories are searched in the order listed", pacman.conf(5)). The new fetch keeps that order end to end, so `pkgs` and `find_package_by_name` follow pacman's priority. On this host `pacman-conf --repo-list` prints `endeavouros core extra multilib`, and `pacman -Si dracut` resolves to `endeavouros` first. When pacman.conf is unreadable, `detect_enabled_repos` falls back to `core, extra, multilib`; a missing `multilib` is now reported as `UnknownRepository` instead of failing the fetch.

### Step 3: `try_refresh_*` (SON-09)

1. `src/index/installed.rs`: add a crate-private helper used by both files:

   ```rust
   /// Run `pacman <args>` and collect one trimmed, non-empty name per stdout line.
   pub(super) fn query_package_names(args: &[&str]) -> std::result::Result<HashSet<String>, IndexError>;
   ```

   Its errors are `ToolMissing` for an `io::ErrorKind::NotFound` spawn error, `Spawn` for any other spawn error, and `ToolFailed { command: format!("pacman {}", args.join(" ")), status, stderr: trimmed }` for an unsuccessful exit.
2. `try_refresh_installed_cache(cache)`: `let packages = query_package_names(&["-Qq"])?;`, then `if let Some(c) = cache { c.clone_from(&packages) }`, then `Ok(packages)`. The `?` comes first, so a failure never touches the cache.
3. `try_refresh_installed_cache_async(cache)`: `spawn_blocking(|| try_refresh_installed_cache(None))`; on success update the cache after the await. A `JoinError` becomes `TaskFailed`.
4. Legacy functions delegate without calling each other, so no internal deprecation warning fires. Add a private `fn refresh_installed_lenient(cache) -> Result<HashSet<String>>` that calls `query_package_names`, on `Err` logs `tracing::error!("{error}")` and uses an empty set, updates the cache, and returns `Ok`. That is today's behavior. `refresh_installed_cache`, `get_installed_packages` and the async twin (via `spawn_blocking(|| refresh_installed_lenient(None))`) call it. Their rustdoc keeps "does not return errors" and adds a pointer to the replacement.
5. `src/index/explicit.rs`: the same for `try_refresh_explicit_cache(mode, cache)` with args `-Qetq` (LeafOnly) / `-Qeq` (AllExplicit), its async twin, and a private `refresh_explicit_lenient`.
6. Deprecations from 4.5 and function re-exports from 4.4.
7. Module docs `src/index/mod.rs:34-101` (the "Query Installed Packages", "Use Cache", "Async Cache Refresh", "Query Explicit Packages" and "Search Official Packages" examples) and `:126-145` (`fetch_official_index` in "Get All Official Packages" and "Persist"): rewrite with `try_refresh_*`, `deps`-free `try_refresh_installed_cache(None)`, and `fetch_official_index_with(&detect_enabled_repos(), &IndexFetchOptions::new())?.index`. `?` works because of the `From` impl. Update `src/index/persist.rs:69-74` the same way.
8. `examples/index_example.rs`: replace `get_installed_packages`, `refresh_installed_cache`, `refresh_explicit_cache` and `fetch_official_index` (lines 26-28, 37, 52, 59, 61, 74, 131) with the new functions. `main` returns `arch_toolkit::error::Result`, so `?` converts `IndexError`.

### Step 4: `try_spawn_index_refresh` and `wait_detailed` (SON-14, SON-07)

`src/index/refresh.rs`:

1. Add `try_spawn_index_refresh` (4.3): `let handle = tokio::runtime::Handle::try_current().map_err(|_| IndexError::NoRuntime)?; Ok(IndexRefreshHandle { task: handle.spawn(refresh) })`.
2. Add `IndexRefreshHandle::wait_detailed`: `Ok(Ok(i))` → `Ok(i)`; `Ok(Err(e))` → `Toolkit(e)`; `Err(j) if j.is_cancelled()` → `Cancelled`; `Err(j)` → `TaskFailed { message: j.to_string() }`.
3. On `spawn_index_refresh` add:

   ```rust
   /// # Panics
   ///
   /// Panics when called outside a Tokio runtime context (`tokio::spawn` requires one).
   /// Use [`try_spawn_index_refresh`] to get `Err(IndexError::NoRuntime)` instead.
   ```

   No deprecation.
4. Re-export `try_spawn_index_refresh` (4.4).

### Step 5: AUR RPC envelopes (SOL-12)

1. `src/aur/utils.rs` (a `pub mod`, so the helper must be `pub(crate)`, not `pub`):

   ```rust
   /// What: Validate an aurweb RPC v5 envelope and return its `results` array.
   /// Inputs: `json` body; `operation` ("AUR search" / "AUR info"); `subject` ("query 'python'" / "packages [yay]").
   /// Output: `Ok(&[Value])`, or `Err(ArchToolkitError::Parse)` naming operation, subject and server message.
   pub(crate) fn rpc_results<'a>(json: &'a Value, operation: &str, subject: &str) -> Result<&'a [Value]>;
   ```

   Rules, in this order:
   - `json["type"] == "error"`, or `json["error"]` is a string that is non-empty after trimming → `Err(Parse(format!("{operation} for {subject} was rejected by the AUR RPC: {message}")))`, where `message` is the trimmed `error` string, or `no error message provided` when `type` is `error` and `error` is missing or empty. `error: null` is ignored.
   - `results` missing or not an array → `Err(Parse(format!("{operation} for {subject} returned an invalid AUR RPC response: missing or non-array \"results\"")))`.
   - Otherwise `Ok(results.as_slice())`.

   Checking only for a missing array is not enough: the realistic error envelope contains `"results": []`.
2. `src/aur/search.rs:202`: replace `if let Some(results) = json.get("results").and_then(Value::as_array)` with `let results = rpc_results(&json, "AUR search", &format!("query '{query}'"))?;` and keep the loop body.
3. `src/aur/info.rs:167`: the same with `("AUR info", &format!("packages [{}]", package_names.join(", ")))`.
4. Rustdoc of the public `search`, `search_with_limit`, `info` and the `AurApi` trait methods: under `# Errors` add "Returns `ArchToolkitError::Parse` when the AUR RPC answers with an error envelope (for example `Too many package results.`) or a body without a `results` array."

Example resulting message (`Display`): `Parse error: AUR search for query 'python' was rejected by the AUR RPC: Too many package results.`

Envelope shapes (fixtures from `repro/sol/verify-sol-tests.diff`, which match aurweb's v5 `type: "error"` responses; not checked live, per the review rules):

| Body | Result |
| --- | --- |
| `{"version":5,"type":"error","resultcount":0,"results":[],"error":"Too many package results."}` | `Err(Parse)`, message contains `Too many package results.` |
| `{"version":5,"type":"error","error":"Query arg too small."}` | `Err(Parse)` |
| `{"version":5,"type":"error","resultcount":0,"results":[],"error":"Incorrect by field specified."}` (info) | `Err(Parse)` |
| `{}` | `Err(Parse)` (no `results`) |
| `{"version":5,"type":"search","results":"oops"}` | `Err(Parse)` (not an array) |
| `{"version":5,"type":"search","resultcount":0,"results":[]}` | `Ok([])` |
| `{"version":5,"type":"multiinfo","resultcount":0,"results":[]}` | `Ok([])` |

Parse errors are not retried (`retry_with_policy` retries only the reqwest-backed variants, `client.rs:346-353`) and are not cached.

### Step 6: reverse-dependency failures (AST-05)

`src/deps/reverse.rs`:

1. Add an internal outcome:

   ```rust
   /// Result of one `pacman -Qi` lookup that did not fail.
   enum PkgInfoLookup { Found(PkgInfo), NotFound }
   ```

   Change `fn fetch_pkg_info(name: &str) -> Result<PkgInfoLookup>`:
   - Wave 1's option-like guard returns `Ok(PkgInfoLookup::NotFound)` without a subprocess (wave 1 notes this must be `NotFound`).
   - Spawn error → `Err(Parse("pacman -Qi {name} failed: {e}"))` (existing text).
   - Unsuccessful exit whose stderr has a trimmed line equal to `error: package '{name}' was not found` → `Ok(NotFound)`. Evidence (pacman 7.1.0, `LC_ALL=C`): `pacman -Qi -- nosuchpkg-xyz` → exit 1, `error: package 'nosuchpkg-xyz' was not found`. `LC_ALL=C` is already set, so the text is locale-stable.
   - Any other unsuccessful exit → `Err(Parse("pacman -Qi {name} exited with {status:?}: {stderr}"))` (existing text).
   - Success → `Ok(Found(..))`, parsing unchanged.
2. `ReverseResolverState::pkg_info(&mut self, name) -> Result<Option<PkgInfo>>`: cache `Found`, remember `NotFound` in `missing` and return `Ok(None)`, propagate `Err` (do not insert into `missing`).
3. `update_entry(..) -> Result<()>`: `let Some(info) = self.pkg_info(dependent)? else { return Ok(()) };`.
4. `analyze`: move the per-root BFS into `fn walk_root(state: &mut ReverseResolverState, root: &str) -> Result<()>`. It uses `state.pkg_info(root)?` (keeping the "Skipping ... (not installed)" warn for `None`), `state.pkg_info(&current)?` and `state.update_entry(..)?`. `analyze` calls `walk_root(&mut state, root)?`. The summary-building code is unchanged. Update the rustdoc: `# Errors` now reads "Returns `ArchToolkitError::Parse` when `pacman -Qi` cannot be run or fails for a reason other than the package not being installed. Packages that are not installed are skipped." Fix the "Only analyzes installed packages" bullet to say the same.
5. `has_installed_required_by` / `get_installed_required_by`: `Ok(Found(info))` keeps the existing logic; `Ok(NotFound)` and `Err` keep returning `false` / empty with the existing `debug!` log. No behavior change.
6. The existing unit test `update_entry_tracks_root_relations_and_selection` now calls a `Result`-returning `update_entry`; add `.expect("update_entry")` (expect is allowed in tests).

Do not touch `deps/query.rs` or `deps/resolve.rs` (wave 2 territory).

### Step 6b: deprecated-caller inventory (W03-R1-2)

Every existing in-crate caller of the nine deprecated functions must be migrated or explicitly pinned, or `clippy --all-targets -D warnings` fails. Inventory at `0f3a06f` plus waves 0-2 (re-run `grep -rn` for each name over `src tests examples` after rebasing and add any new hit):

| Caller | Action |
| --- | --- |
| Rustdoc examples `src/index/installed.rs:31`, `:108`, `:209`; `src/index/explicit.rs:34`, `:122` | Rewrite to `try_refresh_installed_cache(_async)` / `try_refresh_explicit_cache(_async)` (or `deps::get_installed_packages` for the plain query). Doctests do not warn, so this is checked by the final grep, not the compiler. |
| Rustdoc and examples listed in steps 2.6 and 3.7 (fetch examples, `index/mod.rs`, `persist.rs`, `examples/index_example.rs`) | As in those steps. |
| Unit tests `src/index/installed.rs:235`, `:252`, `:304`, `:323` | Legacy-behavior pins: keep, `#[allow(deprecated)]` on each test function. |
| Unit tests `src/index/explicit.rs:229`, `:245`, `:248`, `:315` | Same (three test functions). |
| The three wave-0 unit tests in `src/index/fetch.rs` (step 2.6) | As in step 2.6. |
| `tests/index_integration.rs:338` (`get_installed_packages_returns_hashset`) | Pin: `#[allow(deprecated)]` on the test function. |
| Wave 0's integration tests `fetch_official_index_for_repos_reads_sl_with_fake_pacman`, `fetch_official_index_for_repos_fails_on_unknown_repo`, `fetch_official_index_for_repos_async_reads_sl_with_fake_pacman` | Pins: `#[allow(deprecated)]` on each test function. |
| Wave 0's four migrated refresh integration tests | Pins (7.5). |
| `use` lines in test modules importing deprecated names | Split so each deprecated name sits on its own `#[allow(deprecated)] use` line. |

Never put `#[allow(deprecated)]` on a whole module, file or crate. Final check (part of acceptance): `grep -rn -E 'fetch_official_index(_async|_for_repos|_for_repos_async)?\(|refresh_(installed|explicit)_cache(_async)?\(|index::get_installed_packages' src tests examples` shows only the definitions, their delegations, the named `pub use` lines, and test functions carrying `#[allow(deprecated)]`.

### Step 7: CHANGELOG, PR file, final checks

Section 9 entries, `dev/PR/PR_wave03-failure-reporting.md`, and the section 8 commands.

Complexity: every new or changed function stays below cyclomatic and data-flow 25 and below 150 lines (check with `dev/scripts/complexity_selftest.sh`, then `dev/scripts/complexity_report.sh --quiet --threshold 25 src`, run as two separate commands; a glob expands to the self-test file as input and checks nothing). The likely hot spots are `fetch_official_index_with` (split per step 2.4) and `analyze` (split per step 6.4).

## 7. Tests

All fake-tool tests use wave 0's helper: `crate::test_support::{FakeTools, FakeReply}` in unit tests (`#[cfg(all(test, unix))]`) and `mod common;` with `common::fake_tools` in integration tests. Each test holds `isolate_path()` for its whole duration, including across `.await`. No fixed temp paths, no network, and everything passes with `--test-threads=1`. `canned` matches argv with standalone `--` removed, so a key like `"-Sl core"` matches `pacman -Sl -- core`; assert `--` through `invocations()`. Expected values come from pacman's documented behavior and the host evidence cited in step 2 and step 6, not from the new code.

### 7.1 SOL-12 (`src/aur/search.rs`, `src/aur/info.rs`, `src/aur/utils.rs`; feature `aur`; wiremock)

Port `sol12_rpc_error_envelope_is_not_an_empty_success` and `sol12_info_error_envelope_is_not_an_empty_success` from `repro/sol/verify-sol-tests.diff`, split per case so a failure names the case:

- `search_rejects_error_envelope_with_empty_results`: body 1 → `Err(ArchToolkitError::Parse(m))`, `m` contains `Too many package results.` and `python`. Fails on baseline (`Ok([])`).
- `search_rejects_error_envelope_without_results`: body 2 → `Parse` containing `Query arg too small.`. Fails on baseline.
- `search_rejects_body_without_results_array`: `{}` and the `"results":"oops"` body → `Parse` containing `invalid AUR RPC response`. Fails on baseline.
- `search_keeps_empty_search_result_ok` (regression): the `type: "search"` empty body → `Ok(vec![])`.
- `info_rejects_error_envelope`: `Incorrect by field specified.` with `["yay"]` → `Parse` containing that message and `yay`. Fails on baseline.
- `info_keeps_empty_multiinfo_ok` (regression): empty `multiinfo` body → `Ok(vec![])`.
- Existing `search.rs` / `info.rs` tests with real result bodies stay green unchanged (regression for valid input).
- `utils.rs` unit tests for `rpc_results`: `error: null` with an array → Ok; `type: "error"` with no `error` → message `no error message provided`; whitespace-only `error` with `type: "search"` → Ok.

### 7.2 AST-05 (`src/deps/reverse.rs` unit tests; feature `deps`)

Fixtures adapted from `repro/astra/fakebin/pacman`. Keys are written without `--` because `canned` normalizes them.

- `analyze_errs_when_dependent_query_fails` (port of `ast05_reverse_failure_is_success`): `-Qi root` → `ok("Name            : root\nVersion         : 1.0-1\nGroups          : None\nRequired By     : editor\nInstall Reason  : Explicitly installed\n")`; `-Qi editor` → `fail(1, "error: database read failure (simulated)\n")`. `analyze(&[official("root")])` is `Err`, and its message contains `editor` and `database read failure`. Fails on baseline (`Ok`, 0 dependents).
- `analyze_errs_when_pacman_missing`: `FakeTools::new().isolate_path()`, `analyze(&[official("root")])` is `Err`. Fails on baseline.
- `analyze_skips_root_not_installed` (regression): `-Qi ghost` → `fail(1, "error: package 'ghost' was not found\n")`. Result is `Ok`, `dependents` is empty, and every summary has `total_dependents == 0`. Do not assert the summary count; see "Discovered while planning".
- `analyze_skips_dependent_not_found` (regression): root requires `gone`, and `-Qi gone` gives the not-found message. Result is `Ok` with empty `dependents`.
- `analyze_reports_dependents_on_success` (regression): root requires `editor`; `-Qi editor` → `Name : editor`, `Required By : None`. Result is `Ok`, `dependents` names `["editor"]`, and the root summary has `direct_dependents == 1`.
- `analyze_option_like_root_skipped_without_subprocess`: `analyze(&[official("--help")])` is `Ok`, and `invocation_count("pacman") == 0`.
- `fetch_pkg_info_other_exit_1_is_failure`: `-Qi x` → `fail(1, "error: could not open database\n")` gives `Err`. A not-found message for a different name (`error: package 'y' was not found`) also gives `Err`.
- Existing pure tests in the file stay green.

### 7.3 SON-02/03/08 (`src/index/fetch.rs` unit tests; `tests/index_integration.rs`; feature `index`)

Unit tests:

- `fetch_with_reports_unknown_repo_and_keeps_others` (adapted `son02_*`): `-Sl core` → `ok("core glibc 2.40-1\n")`, `-Sl extra` → `ok("extra vim 9.1-1 [installed]\n")`, fallback `fail(1, "error: repository \"notyetapplied\" was not found.\n")`. Repos `["core","extra","notyetapplied"]`, default options. Expect `Ok`, `(repo,name)` = `[core/glibc, extra/vim]`, `fetched_repos == ["core","extra"]`, one failure `{repo: "notyetapplied", kind: UnknownRepository, status: Some(1)}` whose stderr contains `was not found`, and `!is_complete()`. Same input through the deprecated `fetch_official_index_for_repos` is still `Err(Parse)` (legacy pin, `#[allow(deprecated)]`).
- `fetch_with_keeps_caller_order_and_first_wins` (adapted `son03_*`): `-Sl endeavouros` → `"endeavouros dracut 113_eos-1 [installed]\n"`; `-Sl extra` → `"extra dracut 112-1 [installed: 113_eos-1]\nextra aaa 1-1\n"`; `-Sl zzz-first` → `"zzz-first aaa 9-9\n"`. Repos `["zzz-first","endeavouros","extra"]`. Expect `pkgs` order `[zzz-first/aaa, endeavouros/dracut, extra/dracut, extra/aaa]`; `find_package_by_name("dracut")` is `endeavouros` `113_eos-1`; `find_package_by_name("aaa")` is `zzz-first` `9-9`. Reference: pacman.conf(5) search order and the host `pacman -Si dracut` evidence. The legacy function on the same fake returns alphabetical order with `find("dracut")` = `extra`; pin that in the same test.
- `fetch_with_dedups_first_seen`: repos `["core","core"]`, `-Sl core` → `"core a 1-1\ncore a 2-1\n"`. One package with version `1-1`, and `invocation_count("pacman") == 1`.
- `fetch_with_strict_stops_at_first_failure`: repos `["core","notyetapplied","extra"]` with `strict(true)`. Result is `Err(IndexError::RepositoryFailed { failure, .. })` with `failure.repo == "notyetapplied"`; the invocations are exactly core then notyetapplied.
- `fetch_with_all_failed_is_err`: every repo unknown → `Err(AllRepositoriesFailed { failures, .. })` with 2 entries.
- `fetch_with_empty_list_is_err`: `&[] as &[&str]` → `Err(NoRepositories)`, 0 invocations.
- `fetch_with_without_pacman_is_tool_missing`: `FakeTools::new()` → `Err(ToolMissing { tool, .. })` with `tool == "pacman"`. `ArchToolkitError::from(err)` is `Parse` and contains `pacman`.
- `fetch_with_option_like_repo_is_reported_not_run` (SON-08): repos `["--help","core"]`. There is one failure `{kind: InvalidName, status: None}`, and `invocations("pacman") == [["-Sl","--","core"]]`.
- `fetch_with_command_failure_kind`: fallback `fail(1, "error: failed to prepare transaction\n")` → `kind == CommandFailed`.

Integration (`tests/index_integration.rs`, public paths):

- `fetch_official_index_with_async_reports_unknown_repo`: the first unit case through `fetch_official_index_with_async(vec![..], IndexFetchOptions::new())`.
- `fetch_official_index_with_via_prelude_compiles`: `use arch_toolkit::prelude::*;` builds options and calls `fetch_official_index_with` (re-export check).

### 7.4 SON-07 and `from_packages`

- `src/types/index.rs`: `from_packages_keeps_first_duplicate` (names `Dracut`/`dracut` in two repos, so the lookup is case-insensitive and first-wins); `rebuild_name_index_still_last_wins` (legacy pin for OPEN-2); `from_packages_empty`.
- `src/error.rs` (`#[cfg(feature = "index")]` tests): conversion table rows, including `Toolkit(Parse("x"))` → `Parse("x")`, `NoRepositories` → `InvalidInput`, and `Cancelled` → `Parse("background index refresh was cancelled")`. Add `fn assert_send_sync<T: Send + Sync + 'static>() {}` for `IndexError`, and check the `Display` texts of `ToolFailed { status: Some(1) }` (`exit status 1`) and `ToolFailed { status: None }` (`terminated by a signal`).

### 7.5 SON-09 (`tests/index_integration.rs`, public paths)

- `try_refresh_installed_cache_keeps_cache_on_failure` (port of `son09_*`): `-Qq` → `fail(1, "error: failed to init database\n")`, cache `{"vim"}`. Expect `Err(ToolFailed { status: Some(1), stderr, .. })` with `stderr` containing `failed to init`, and the cache still `{"vim"}`. The legacy `refresh_installed_cache` on the same fake returns `Ok(empty)` and clears the cache (documented legacy pin, `#[allow(deprecated)]`).
- `try_refresh_installed_cache_async_keeps_cache_on_failure`: async twin.
- `try_refresh_installed_cache_without_pacman`: `FakeTools::new()` → `ToolMissing`, cache unchanged.
- `try_refresh_installed_cache_replaces_cache_on_success`: `-Qq` → `"alpha\nbeta\n"`, cache `{"vim"}` → cache becomes `{"alpha","beta"}` and the result equals it.
- `try_refresh_explicit_cache_modes`: `-Qetq` → `"leaf\n"`, `-Qeq` → `"leaf\nother\n"`; each mode returns its set. A failure leaves the cache untouched, and the async twin behaves the same.
- Wave 0's four migrated legacy tests stay, with `#[allow(deprecated)]` on each test function and on the `use` line.

### 7.6 SON-14 (`src/index/refresh.rs` unit tests)

- `try_spawn_outside_runtime_returns_no_runtime` (port of `son14_*`): `std::thread::spawn(|| try_spawn_index_refresh(async { Ok(OfficialIndex::default()) }).err()).join()` is `Ok(Some(IndexError::NoRuntime))`, with no panic. Fails before the fix only in the sense that the function does not exist; the panic itself is pinned below.
- `spawn_index_refresh_still_panics_outside_runtime`: the same through the old function; `join()` is `Err` (pins the documented `# Panics`).
- `try_spawn_inside_runtime_delivers_result` (`#[tokio::test]`).
- `wait_detailed_reports_cancelled`: pending future, `cancel()`, then `wait_detailed()` → `Err(Cancelled)`.
- `wait_detailed_wraps_caller_error`: the future returns `Err(Parse("boom"))` → `Err(Toolkit(Parse("boom")))`.

## 8. Verification

Through the host launcher, one heavy Rust job at a time (`CARGO_BUILD_JOBS=4` default):

```bash
t3-build cargo fmt --all -- --check
t3-build cargo clippy --all-targets --all-features -- -D warnings
t3-build cargo check
t3-build cargo test -- --test-threads=1
t3-build cargo test --all-features -- --test-threads=1
for f in aur deps index "aur,index" "deps,index" "aur,deps,index,install,news,sandbox"; do
  t3-build cargo clippy --no-default-features --features "$f" --all-targets -- -D warnings
  t3-build cargo test --no-default-features --features "$f" -- --test-threads=1
done
t3-build cargo test --no-default-features -- --test-threads=1
RUSTDOCFLAGS="-D warnings" t3-build cargo doc --all-features --no-deps
t3-build cargo test --doc --all-features          # wave 0's deny(deprecated) doctest guard
t3-build cargo semver-checks check-release --release-type minor   # wave 0 flag
t3-build bash dev/scripts/complexity_selftest.sh  # analyzer self-test
t3-build bash dev/scripts/complexity_report.sh --quiet --threshold 25 src   # must list the new/changed functions
```

Expected results:

- Everything is clean and green.
- semver-checks reports only additions; deprecations are not breaking.
- `grep -rn '#\[allow(deprecated)\]' src` lists only the split `pub use` lines, the test functions that pin legacy behavior, and doctest headers.
- No dependency changes, so no MSRV run is required. `Handle::try_current`, `Vec::is_empty` in a `const fn` (const since 1.87) and `HashMap::entry` are all at or below 1.91. If any doubt remains, run `t3-build cargo +1.91 check --all-features`.

Pacsea check (read-only, local, path override to this branch): `cargo clippy --all-targets --all-features -- -D warnings` in Pacsea fails only at `integrations/arch_toolkit/index.rs:46` (deprecated `fetch_official_index_for_repos_async`). Record it for wave 11; do not change Pacsea in this wave.

## 9. CHANGELOG and PR file

Add under `## [Unreleased]` (renamed to `[0.4.0]` at release, per wave 0):

```markdown
### Added

- `index::fetch_official_index_with` and `fetch_official_index_with_async` with `IndexFetchOptions`: fetch the official index for repositories in the given order (for example `detect_enabled_repos()`), report each repository pacman cannot list in `IndexFetchReport::failures` instead of failing the whole fetch, dedup first-seen, and resolve a package name present in several repositories to the first repository, as pacman does. `IndexFetchOptions::new().strict(true)` stops at the first failure.
- `index::IndexError`, a typed error for the new index APIs (`ToolMissing`, `ToolFailed { status, stderr }`, `Cancelled`, `NoRuntime`, ...). It converts into `ArchToolkitError` with `?`.
- `OfficialIndex::from_packages`, which builds an index whose name lookup keeps the first package for each name.
- `index::try_refresh_installed_cache`, `try_refresh_explicit_cache` and their `_async` twins: return `Err` when pacman fails and leave the caller's cache untouched.
- `index::try_spawn_index_refresh`, which returns `Err(IndexError::NoRuntime)` outside a Tokio runtime instead of panicking, and `IndexRefreshHandle::wait_detailed` with typed cancellation and task errors.

### Changed

- `ReverseDependencyAnalyzer::analyze` now returns `Err` when `pacman -Qi` cannot run or fails for a reason other than "package not found", including when pacman is not installed. It used to report such packages as having no dependents, which made a removal look safe. Packages that are not installed are still skipped.

### Deprecated

- `index::fetch_official_index`: it queries a fixed core/extra/multilib list and fails when one is not configured. Migrate: `fetch_official_index()?` → `fetch_official_index_with(&detect_enabled_repos(), &IndexFetchOptions::new())?.index`.
- `index::fetch_official_index_async`: same fixed list; when the pacman attempt fails it falls back to the archweb API (feature `aur`). The replacement `fetch_official_index_with_async` is pacman-only and reports per-repository failures; callers that relied on the network fallback should see wave 5's fallback API (OPEN-1). Migrate: `fetch_official_index_async().await?` → `fetch_official_index_with_async(detect_enabled_repos(), IndexFetchOptions::new()).await?.index`.
- `index::fetch_official_index_for_repos` and `fetch_official_index_for_repos_async`: one unknown repository fails the whole fetch, and packages are sorted by repository name. Migrate: `fetch_official_index_for_repos_async(repos).await?` → `fetch_official_index_with_async(repos, IndexFetchOptions::new()).await?.index` (check `.failures`).
- `index::refresh_installed_cache`, `refresh_installed_cache_async`, `refresh_explicit_cache`, `refresh_explicit_cache_async`: on failure they clear the cache and return `Ok` with an empty set. Migrate: `refresh_installed_cache(Some(&mut c))?` → `try_refresh_installed_cache(Some(&mut c))?` (same for the others).
- `index::get_installed_packages`: returns an empty set on failure. Migrate: `index::get_installed_packages()?` → `index::try_refresh_installed_cache(None)?` or `deps::get_installed_packages()?`.

### Fixed

- AUR search and info now return `ArchToolkitError::Parse` with the server's message when the AUR RPC answers with an error envelope (for example `Too many package results.` or `Query arg too small.`) or with a body that has no `results` array. They used to return an empty result, which with caching enabled was also cached. Real empty results are still `Ok` with an empty list.
```

PR file: create `dev/PR/PR_wave03-failure-reporting.md` from `.github/PULL_REQUEST_TEMPLATE.md`. It contains:

- Summary: the eight finding IDs, one line each.
- Type: `fix` and `feat`.
- How to test: the section 8 commands.
- The checklist, ticked from evidence.
- "Deprecated" section: the nine items with their replacements.
- "Behavior changes": the section 5 table.
- Notes: OPEN-1 to OPEN-4 and their resolutions, plus the Pacsea migration items for wave 11 (10.3).

## 10. Cross-wave dependencies and file ownership

### 10.1 Files this wave edits

`src/error.rs`, `src/types/index.rs`, `src/index/mod.rs`, `src/index/fetch.rs`, `src/index/installed.rs`, `src/index/explicit.rs`, `src/index/refresh.rs`, `src/index/persist.rs` (rustdoc example only), `src/prelude.rs`, `src/lib.rs` (re-export lines), `src/aur/utils.rs`, `src/aur/search.rs`, `src/aur/info.rs`, `src/aur/traits.rs`/`src/aur/mod.rs` (rustdoc `# Errors` only), `src/deps/reverse.rs`, `examples/index_example.rs`, `tests/index_integration.rs`, `CHANGELOG.md`, `dev/PR/PR_wave03-failure-reporting.md`.

### 10.2 Order and overlap

- **Needs wave 0:** `src/test_support.rs` / `tests/common` (`FakeTools::{new, canned, invocations, invocation_count, isolate_path}`, `FakeReply::{ok, fail}`), the `#![doc(test(attr(deny(deprecated))))]` guard, the CHANGELOG `[Unreleased]` skeleton, `cargo semver-checks`, and a green clippy gate. Wave 0's `-Sl` tests in `fetch.rs` and `index_integration.rs` pin the legacy behavior this wave keeps; this wave only adds `#[allow(deprecated)]` to them.
- **Needs wave 1:** `crate::cli_operands::{END_OF_OPTIONS, is_option_like}` and the guards in `fetch_via_pacman` (row 16), `fetch_pkg_info` (row 6), `is_installed`, `is_explicit`. This wave moves row 16's guard into `list_repo` and reclassifies row 6 as `NotFound`, keeping both `--` and the early return.
- **Wave 2:** no shared files. Wave 2 edits `deps/query.rs`, `deps/resolve.rs`, `deps/version.rs`, `sandbox/`; this wave does not touch them. `reverse.rs` only imports `deps::query::get_installed_packages`, whose signature wave 2 does not change. Waves 2 and 3 may run concurrently as writers only in separate worktrees, and `CHANGELOG.md` will need a textual merge.
- **Wave 5 must come after this wave** for `src/index/fetch.rs` (AST-16 replaces the `Command` in `list_repo` and `query_package_names`; SON-12/SON-V-02 edit `fetch_via_api`), `src/deps/reverse.rs` (AST-15 snapshot must keep the `Found`/`NotFound`/`Err` classification: a failed snapshot falls back per package, and a per-package failure stays `Err`), `src/types/index.rs` (SON-11 `OfficialIndex::get`; settle OPEN-2) and `src/index/installed.rs`/`explicit.rs` (runner). Wave 5 can return `IndexError::ToolFailed` and add a `TimedOut`-style variant to `IndexError`, which is `#[non_exhaustive]`.
- **Wave 6** edits the `perform_*_request` helpers in `aur/search.rs` and `aur/info.rs` around `reset_archlinux_backoff`; this wave edits only the result parsing below them. Merge order is free, but expect a nearby-hunk merge.
- **Wave 9:** reuse `OfficialIndex::from_packages`; add no second constructor with the same meaning. SON-07 in wave 9 refers to this wave's `IndexError`.

### 10.3 Provides to wave 11 (Pacsea)

1. **Index refresh** (`pacsea/src/integrations/arch_toolkit/index.rs:39-54`). Keep the repo merging at `:40-45`. Replace `:46-53` with:

   ```rust
   let report = arch_toolkit::index::fetch_official_index_with_async(
       repos,
       arch_toolkit::index::IndexFetchOptions::new(),
   )
   .await
   .map_err(|error| {
       format!("official package index refresh failed: {error}; verify pacman repositories and retry")
   })?;
   for failure in &report.failures {
       tracing::warn!(repo = %failure.repo, "skipping repository in official index refresh: {failure}");
   }
   Ok(report.index.pkgs.into_iter().map(official_package).collect())
   ```

   A `repos.conf` repository not yet in `pacman.conf` now gives a warning instead of failing the refresh. Result order changes from alphabetical-by-repo to `pacman.conf` order then `repos.conf` order, so check Pacsea's index/search tests that assert order. Wave 1 already requires the `repo="$2"` fake in `src/index/update.rs:174` to read the last argument.
2. **AUR messages** (`pacsea/src/integrations/arch_toolkit/aur.rs:37` search, `:60` details). Split the error mapping so server rejections do not say "check the network":

   ```rust
   .map_err(|error| match error {
       arch_toolkit::Error::Parse(_) => format!("AUR search failed: {error}"),
       other => format!("AUR search unavailable: {other}; check the network and retry"),
   })
   ```

   The `Parse` text includes the server message, for example `AUR search for query 'py' was rejected by the AUR RPC: Too many package results.`. Use the same split for details, keeping the package name.
3. **Reverse dependencies** (`pacsea/src/integrations/arch_toolkit/deps.rs:52-62`). The `Err` arm currently returns an empty report, which the UI shows as "0 dependents". Wave 11 adds an "could not determine reverse dependencies" state so removal is not presented as safe.
4. No Pacsea migration is needed for SON-09 or SON-14 (Pacsea's `crate::index::refresh_*` are its own functions; it does not use `spawn_index_refresh`).

## 11. Risks and rollback

| Risk | Mitigation |
| --- | --- |
| pacman changes the "not found" wording, so a missing package becomes an `Err` (analysis fails closed) or a missing repo becomes `CommandFailed` | `LC_ALL=C` is forced. For reverse deps, failing closed is the safe direction under D3. For repos, the kind is informational and the lenient path treats both kinds the same. Tests pin the exact strings with host evidence. |
| A non-aurweb AUR mirror or proxy returns `{"results": [...]}` without `type` | Still `Ok`: only `type == "error"`, a non-empty `error`, or a missing/non-array `results` are rejected. |
| Downstream crates fail `-D warnings` on the deprecations | Replacements ship in the same release with one-line migration hints; Pacsea is migrated in wave 11. |
| Reloaded index resolves duplicates last-wins (OPEN-2) | Documented on `from_packages`; wave 5 settles it with `OfficialIndex::get`. |
| `analyze` now fails on hosts where pacman is missing (CI runners) | Correct per D3; callers already handle `Err` (Pacsea has an error arm). Hermetic tests do not depend on host pacman. |
| `IndexError` display texts become a de-facto contract | They are documented as human-readable; callers should match variants. Pacsea stringifies them. |

Rollback: steps 1-6 are separate commits. `git revert` of step 5 (SOL-12) or step 6 (AST-05) is independent. Steps 2-4 depend on step 1, so revert them together with or before step 1. No stored data format changes, so a revert needs no migration.

## 12. Acceptance criteria

- [ ] Every test in section 7 exists and passes. Each "fails on baseline" test was observed failing on the pre-wave tree (output in the PR file), and every regression/legacy-pin test passes before and after.
- [ ] The items in 4.1-4.3 exist with the exact signatures, `#[non_exhaustive]` where listed, and full rustdoc (What/Inputs/Output/Details, `# Errors`, `# Panics` on `spawn_index_refresh`).
- [ ] The 4.4 re-exports are present; every deprecated name sits in its own `#[allow(deprecated)] pub use`.
- [ ] The nine deprecations (four fetch, four refresh, `index::get_installed_packages`) carry the exact 4.5 notes; no `#[allow(deprecated)]` in public macros or generic code that expands in the caller.
- [ ] `From<IndexError> for ArchToolkitError` follows the 4.2 table; `ArchToolkitError`, `ReverseDependencyReport`, `OfficialIndex` and `OfficialPackage` are unchanged (semver-checks clean).
- [ ] Legacy functions keep their output and error texts (wave 0 tests green unchanged apart from `#[allow(deprecated)]`).
- [ ] `fetch_official_index_with` never returns `Ok` with zero fetched repositories; pacman missing gives `ToolMissing`.
- [ ] `index/mod.rs` and `persist.rs` rustdoc and `examples/index_example.rs` use only non-deprecated APIs; `cargo test --doc --all-features` passes.
- [ ] The step 6b inventory is complete: the final grep shows only definitions, delegations, named `#[allow(deprecated)] pub use` lines and `#[allow(deprecated)]` test functions; all five installed/explicit rustdoc examples use the new APIs.
- [ ] `RepoFetchFailure::new` and `IndexFetchReport::new` exist with rustdoc, the fetch code uses them, and `index_report_types_constructible_downstream` passes.
- [ ] The section 8 commands all pass, including every feature combination; the complexity report over `src` lists every new or changed function with cyclomatic and data-flow < 25 (if pre-existing violations elsewhere block a whole-tree pass, record that baseline and report the changed files' functions explicitly); no `unwrap`/`expect` outside tests.
- [ ] Section 9 CHANGELOG entries and `dev/PR/PR_wave03-failure-reporting.md` are present.
- [ ] The Pacsea read-only check shows only the expected deprecation error at `index.rs:46`.

## 13. Branch

`wave03/failure-reporting`, merged into `release/0.4.0`.

## Discovered while planning

- `tests/deps_integration.rs:526-543` (`test_reverse_dependency_analyzer_uninstalled_package`, `#[ignore]`) asserts `summaries.len() == 0` for an uninstalled target. `analyze` always inserts a zeroed summary per target (`reverse.rs:172-179`), so the ignored test would fail if run. The `analyze` rustdoc ("Returns empty report if ... all packages are uninstalled") agrees with the test, not the code. Out of scope; the new hermetic tests avoid asserting the summary count. Recommend a follow-up decision on which side is right.
- `README.md:361-374` shows `index::fetch_official_index` and `index::get_installed_packages`, which this wave deprecates. README edits need the maintainer's go-ahead (`AGENTS.md`); flag it for release prep.
