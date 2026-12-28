//! Index-related data types for official repository package operations.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// What: Capture the minimal metadata about an official package entry.
///
/// Inputs:
/// - Populated primarily from `pacman -Sl`/API responses with optional enrichment.
///
/// Output:
/// - Serves as the source of truth for official repository package information.
///
/// Details:
/// - Represents a package from official Arch Linux repositories.
/// - Non-name fields may be empty initially; enrichment routines fill them lazily.
/// - Serializable via Serde to allow saving and restoring across sessions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficialPackage {
    /// Package name.
    pub name: String,
    /// Repository name (e.g., "core", "extra", "community").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo: String,
    /// Target architecture (e.g., `x86_64`, `any`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub arch: String,
    /// Package version.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// Package description.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl OfficialPackage {
    /// What: Create a package entry with only its name set.
    ///
    /// Inputs:
    /// - `name`: Package name.
    ///
    /// Output:
    /// - `OfficialPackage` whose `repo`, `arch`, `version` and `description` are empty.
    ///
    /// Details:
    /// - Empty non-name fields serialize as absent (`skip_serializing_if`), matching how
    ///   `pacman -Sl` rows start before enrichment.
    /// - Prefer this and the `with_*` methods over a struct literal: a later breaking
    ///   release will mark the type `#[non_exhaustive]`.
    ///
    /// ```
    /// # #[cfg(feature = "index")]
    /// # {
    /// use arch_toolkit::OfficialPackage;
    /// let pkg = OfficialPackage::new("ripgrep").with_repo("extra").with_version("14.1.1-1");
    /// assert_eq!(pkg.repo, "extra");
    /// assert_eq!(pkg.arch, "");
    /// # }
    /// ```
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            repo: String::new(),
            arch: String::new(),
            version: String::new(),
            description: String::new(),
        }
    }

    /// What: Set the repository name (e.g. `extra`).
    ///
    /// Inputs:
    /// - `repo`: New value.
    ///
    /// Output:
    /// - `Self` with `repo` replaced and every other field unchanged.
    ///
    /// Details:
    /// - Builder step; chain after `new`.
    #[must_use]
    pub fn with_repo(self, repo: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            ..self
        }
    }

    /// What: Set the target architecture (e.g. `x86_64`).
    ///
    /// Inputs:
    /// - `arch`: New value.
    ///
    /// Output:
    /// - `Self` with `arch` replaced and every other field unchanged.
    ///
    /// Details:
    /// - Builder step; chain after `new`.
    #[must_use]
    pub fn with_arch(self, arch: impl Into<String>) -> Self {
        Self {
            arch: arch.into(),
            ..self
        }
    }

    /// What: Set the package version.
    ///
    /// Inputs:
    /// - `version`: New value.
    ///
    /// Output:
    /// - `Self` with `version` replaced and every other field unchanged.
    ///
    /// Details:
    /// - Builder step; chain after `new`.
    #[must_use]
    pub fn with_version(self, version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            ..self
        }
    }

    /// What: Set the package description.
    ///
    /// Inputs:
    /// - `description`: New value.
    ///
    /// Output:
    /// - `Self` with `description` replaced and every other field unchanged.
    ///
    /// Details:
    /// - Builder step; chain after `new`.
    #[must_use]
    pub fn with_description(self, description: impl Into<String>) -> Self {
        Self {
            description: description.into(),
            ..self
        }
    }
}

/// What: Represent the full collection of official packages maintained in memory.
///
/// Inputs:
/// - Populated by fetch and enrichment routines before being persisted or queried.
///
/// Output:
/// - Exposed through API helpers that clone or iterate the package list.
///
/// Details:
/// - Serializable via Serde to allow saving and restoring across sessions.
/// - The `name_to_idx` field is derived from `pkgs` and skipped during serialization.
/// - Provides O(1) lookup via `get()` when `name_to_idx` is populated.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OfficialIndex {
    /// All known official packages in the index.
    pub pkgs: Vec<OfficialPackage>,
    /// Index mapping lowercase package names to their position in `pkgs` for O(1) lookups.
    /// Skipped during serialization; rebuilt after deserialization via `rebuild_name_index()`.
    #[serde(skip)]
    pub name_to_idx: HashMap<String, usize>,
}

/// What: Check whether every byte of `s` is ASCII and not uppercase (`A..=Z`).
///
/// Inputs:
/// - `s`: String slice to inspect.
///
/// Output:
/// - `true` when `s.to_lowercase()` equals `s` verbatim.
///
/// Details:
/// - Lets index builders and lookups skip Unicode case-folding for Arch package names.
fn is_ascii_lowercase(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase())
}

/// What: Check whether two strings match case-insensitively with a zero-alloc ASCII fast path.
///
/// Inputs:
/// - `candidate`: Stored package name.
/// - `lower_key`: Already-lowercased lookup key.
///
/// Output:
/// - `true` when `candidate.to_lowercase() == lower_key`.
///
/// Details:
/// - Avoids allocating `candidate.to_lowercase()` when both strings are ASCII.
fn matches_lowercase_key(candidate: &str, lower_key: &str) -> bool {
    if candidate.is_ascii() && lower_key.is_ascii() {
        candidate.eq_ignore_ascii_case(lower_key)
    } else {
        candidate.to_lowercase() == lower_key
    }
}

/// What: Return `s` lowercased, avoiding Unicode scanning when `s` is already ASCII lowercase.
///
/// Inputs:
/// - `s`: Package name.
///
/// Output:
/// - Owned lowercase `String` identical to `s.to_lowercase()`.
///
/// Details:
/// - Uses a fast `String::from` memcpy for the common Arch package name case.
fn to_lowercase_fast(s: &str) -> String {
    if is_ascii_lowercase(s) {
        s.to_string()
    } else if s.is_ascii() {
        s.to_ascii_lowercase()
    } else {
        s.to_lowercase()
    }
}

impl OfficialIndex {
    /// What: Rebuild the `name_to_idx` `HashMap` from the current `pkgs` Vec.
    ///
    /// Inputs:
    /// - None (operates on `self.pkgs`)
    ///
    /// Output:
    /// - Populates `self.name_to_idx` with lowercase package names mapped to indices.
    ///
    /// Details:
    /// - Should be called after deserialization or when `pkgs` is modified.
    /// - Uses lowercase names for case-insensitive lookups.
    /// - Clears existing index before rebuilding to ensure consistency.
    pub fn rebuild_name_index(&mut self) {
        self.name_to_idx.clear();
        self.name_to_idx.reserve(self.pkgs.len());
        for (i, pkg) in self.pkgs.iter().enumerate() {
            self.name_to_idx.insert(to_lowercase_fast(&pkg.name), i);
        }
    }

    /// What: Find a package by name in the official index using O(1) lookup.
    ///
    /// Inputs:
    /// - `name`: Package name to search for (case-insensitive)
    ///
    /// Output:
    /// - `Some(&OfficialPackage)` if the package is found, `None` otherwise.
    ///
    /// Details:
    /// - Uses the `name_to_idx` `HashMap` for O(1) lookup by lowercase name.
    /// - Falls back to linear scan if `HashMap` is empty (e.g., before rebuild).
    /// - Case-insensitive matching is performed.
    #[deprecated(
        since = "0.4.0",
        note = "use `arch_toolkit::OfficialIndex::get` instead; find_package_by_name scans the whole package list on every miss and can return a different package when the name map is stale"
    )]
    #[must_use]
    pub fn find_package_by_name(&self, name: &str) -> Option<&OfficialPackage> {
        // Try O(1) HashMap lookup first
        let name_lower = name.to_lowercase();
        if let Some(&idx) = self.name_to_idx.get(&name_lower) {
            return self.pkgs.get(idx);
        }
        // Fallback to linear scan if HashMap is empty or index mismatch
        self.pkgs.iter().find(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// What: Look up a package by name, trusting the name map only when it agrees.
    ///
    /// Inputs:
    /// - `name`: Package name (matched case-insensitively, as `name_to_idx` keys are lowercase).
    ///
    /// Output:
    /// - `Some(&OfficialPackage)` whose name equals `name` ignoring case, otherwise `None`.
    ///
    /// Details:
    /// - With a non-empty `name_to_idx`, a miss returns `None` without scanning `pkgs`.
    /// - A hit whose package name does not match (stale map after `pkgs` was edited) is rejected
    ///   and resolved by a scan, so a different package is never returned.
    /// - With an empty `name_to_idx`, scans `pkgs` and returns the first match (pacman search
    ///   order).
    /// - Duplicate names follow the map: first-wins after `OfficialIndex::from_packages`,
    ///   last-wins after `rebuild_name_index`/`load_from_disk`. Rebuild with
    ///   `OfficialIndex::from_packages(index.pkgs)` for first-wins after a reload.
    ///
    /// # Example
    ///
    /// ```
    /// use arch_toolkit::types::index::{OfficialIndex, OfficialPackage};
    ///
    /// let index = OfficialIndex::from_packages(vec![OfficialPackage {
    ///     name: "ripgrep".into(),
    ///     repo: "extra".into(),
    ///     arch: "x86_64".into(),
    ///     version: "14.1.1-1".into(),
    ///     description: String::new(),
    /// }]);
    /// assert_eq!(index.get("RipGrep").map(|p| p.repo.as_str()), Some("extra"));
    /// assert!(index.get("vim").is_none());
    /// ```
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&OfficialPackage> {
        let mut stack_buf = [0_u8; 128];
        let owned_key: String;
        let key: &str = if is_ascii_lowercase(name) {
            name
        } else if name.is_ascii() && name.len() <= stack_buf.len() {
            for (dst, src) in stack_buf.iter_mut().zip(name.bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            // SAFETY: every byte came from ASCII `name` mapped via `to_ascii_lowercase`.
            std::str::from_utf8(&stack_buf[..name.len()]).unwrap_or(name)
        } else {
            owned_key = name.to_lowercase();
            &owned_key
        };

        let scan = || {
            self.pkgs
                .iter()
                .find(|p| matches_lowercase_key(&p.name, key))
        };
        if self.name_to_idx.is_empty() {
            return scan();
        }
        let &index = self.name_to_idx.get(key)?;
        match self.pkgs.get(index) {
            Some(package) if matches_lowercase_key(&package.name, key) => Some(package),
            _ => {
                tracing::debug!(
                    "official index name map is stale for {name} (index {index}); scanning packages"
                );
                scan()
            }
        }
    }

    /// What: Build an index whose name map keeps the FIRST package for each lowercase name.
    ///
    /// Inputs:
    /// - `pkgs`: packages in priority order (for example pacman.conf repository order).
    ///
    /// Output:
    /// - An index holding `pkgs` unchanged, with `name_to_idx` pointing at the first
    ///   package of each case-insensitive name.
    ///
    /// Details:
    /// - Matches pacman, which resolves a name to the first repository in pacman.conf order.
    /// - Does not reorder or deduplicate `pkgs`; packages sharing a name all stay searchable.
    /// - [`OfficialIndex::rebuild_name_index`] keeps its legacy last-wins behavior, and
    ///   `index::load_from_disk` uses it. After loading a saved index, rebuild it with
    ///   `OfficialIndex::from_packages(loaded.pkgs)` to restore first-wins resolution.
    #[must_use]
    pub fn from_packages(pkgs: Vec<OfficialPackage>) -> Self {
        let mut name_to_idx = HashMap::with_capacity(pkgs.len());
        for (i, pkg) in pkgs.iter().enumerate() {
            name_to_idx.entry(to_lowercase_fast(&pkg.name)).or_insert(i);
        }
        Self { pkgs, name_to_idx }
    }
}

/// What: Options for [`crate::index::fetch_official_index_with`].
///
/// Inputs:
/// - Built with [`IndexFetchOptions::new`] (or `Default`) and the builder methods.
///
/// Output:
/// - Controls how per-repository failures are handled.
///
/// Details:
/// - `#[non_exhaustive]` with a private field: the builder is the only construction path,
///   so options can be added later without breaking callers.
/// - Deliberately not `Copy`, so adding a non-`Copy` option later stays compatible.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct IndexFetchOptions {
    /// Stop at the first repository that fails instead of reporting it.
    strict: bool,
}

impl IndexFetchOptions {
    /// What: Create lenient default options.
    ///
    /// Inputs: none.
    ///
    /// Output:
    /// - Options where per-repository failures are reported, not fatal.
    ///
    /// Details:
    /// - Same as `IndexFetchOptions::default()`.
    #[must_use]
    pub const fn new() -> Self {
        Self { strict: false }
    }

    /// What: Enable or disable strict mode.
    ///
    /// Inputs:
    /// - `strict`: `true` to stop at the first failing repository.
    ///
    /// Output:
    /// - The updated options.
    ///
    /// Details:
    /// - In strict mode the first failing repository ends the fetch with
    ///   `IndexError::RepositoryFailed`.
    #[must_use]
    pub const fn strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }

    /// What: Report whether strict mode is enabled.
    ///
    /// Inputs: none.
    ///
    /// Output:
    /// - `true` when strict mode is enabled.
    ///
    /// Details:
    /// - Defaults to `false`.
    #[must_use]
    pub const fn is_strict(&self) -> bool {
        self.strict
    }
}

/// What: Classify why one repository could not be listed.
///
/// Inputs:
/// - Derived from the `pacman -Sl` exit status and stderr.
///
/// Output:
/// - One of the reasons below.
///
/// Details:
/// - pacman exits 1 for every error, so the kind is derived from stderr text and is
///   informational; the lenient fetch treats all kinds the same.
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

impl std::fmt::Display for RepoFailureKind {
    /// What: Describe the failure kind in words.
    ///
    /// Inputs:
    /// - `f`: formatter.
    ///
    /// Output:
    /// - A short human-readable reason.
    ///
    /// Details:
    /// - Used by `RepoFetchFailure`'s `Display`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::UnknownRepository => "repository is not configured in pacman.conf",
            Self::InvalidName => "repository name starts with '-'",
            Self::CommandFailed => "pacman -Sl failed",
        };
        f.write_str(text)
    }
}

/// What: Describe one repository that could not be listed.
///
/// Inputs:
/// - Built by the index fetch (or by callers through [`RepoFetchFailure::new`]).
///
/// Output:
/// - Repository name, classified reason, exit status and trimmed stderr.
///
/// Details:
/// - `#[non_exhaustive]`: construct it with [`RepoFetchFailure::new`] outside the crate.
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

impl RepoFetchFailure {
    /// What: Build a failure record (for adapters and downstream test fixtures).
    ///
    /// Inputs:
    /// - `repo`: repository name as passed by the caller.
    /// - `kind`: classified reason.
    /// - `status`: pacman exit code; `None` when pacman did not run or was killed by a signal.
    /// - `stderr`: raw stderr.
    ///
    /// Output:
    /// - The record, with `stderr` trimmed (the same normalization the fetch applies).
    ///
    /// Details:
    /// - The crate's fetch code constructs failures only through this function.
    #[must_use]
    pub fn new(repo: String, kind: RepoFailureKind, status: Option<i32>, stderr: String) -> Self {
        let trimmed = stderr.trim();
        let stderr = if trimmed.len() == stderr.len() {
            stderr
        } else {
            trimmed.to_string()
        };
        Self {
            repo,
            kind,
            status,
            stderr,
        }
    }
}

impl std::fmt::Display for RepoFetchFailure {
    /// What: Render `"{repo}: {kind}"` plus `" ({stderr})"` when stderr is non-empty.
    ///
    /// Inputs:
    /// - `f`: formatter.
    ///
    /// Output:
    /// - For example `multilib: repository is not configured in pacman.conf (error: ...)`.
    ///
    /// Details:
    /// - Human-readable; match on fields instead of parsing it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.repo, self.kind)?;
        if !self.stderr.is_empty() {
            write!(f, " ({})", self.stderr)?;
        }
        Ok(())
    }
}

/// What: Result of [`crate::index::fetch_official_index_with`].
///
/// Inputs:
/// - Built by the fetch (or by callers through [`IndexFetchReport::new`]).
///
/// Output:
/// - The index plus which repositories were listed and which failed.
///
/// Details:
/// - `#[non_exhaustive]`: construct it with [`IndexFetchReport::new`] outside the crate.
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

impl IndexFetchReport {
    /// What: Build a report (for adapters and downstream test fixtures).
    ///
    /// Inputs:
    /// - `index`: the built index.
    /// - `fetched_repos`: successfully listed repositories, in query order.
    /// - `failures`: failed repositories, in query order.
    ///
    /// Output:
    /// - The report as given; no reordering or validation.
    ///
    /// Details:
    /// - Invariant upheld by `fetch_official_index_with` (not enforced here): a repository
    ///   appears in at most one of the two lists. The crate's fetch code uses this constructor.
    #[must_use]
    pub const fn new(
        index: OfficialIndex,
        fetched_repos: Vec<String>,
        failures: Vec<RepoFetchFailure>,
    ) -> Self {
        Self {
            index,
            fetched_repos,
            failures,
        }
    }

    /// What: Report whether every repository was listed.
    ///
    /// Inputs: none.
    ///
    /// Output:
    /// - `true` when no repository failed.
    ///
    /// Details:
    /// - A complete report may still have an empty index if the repositories were empty.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.failures.is_empty()
    }

    /// What: Drop the per-repository details and keep the index.
    ///
    /// Inputs: none (consumes the report).
    ///
    /// Output:
    /// - The fetched [`OfficialIndex`].
    ///
    /// Details:
    /// - Callers should inspect `failures` first if partial results matter.
    #[must_use]
    pub fn into_index(self) -> OfficialIndex {
        self.index
    }
}

/// What: Search result with optional fuzzy matching score.
///
/// Inputs:
/// - Created by search functions that match packages against queries.
///
/// Output:
/// - Contains the matched package and its fuzzy score (if fuzzy matching was used).
///
/// Details:
/// - Used to return search results with relevance scores for sorting.
/// - `fuzzy_score` is `None` for exact or substring matches.
/// - `fuzzy_score` is `Some(i64)` when fuzzy matching is enabled, with higher scores indicating better matches.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IndexQueryResult {
    /// The matched package.
    pub package: OfficialPackage,
    /// Fuzzy matching score, if fuzzy matching was used.
    pub fuzzy_score: Option<i64>,
}

/// What: Filter mode for querying explicitly installed packages.
///
/// Inputs:
/// - Used as parameter to explicit package query functions.
///
/// Output:
/// - Determines which pacman command arguments are used.
///
/// Details:
/// - `LeafOnly`: Uses `pacman -Qetq` (explicitly installed AND not required by other packages).
/// - `AllExplicit`: Uses `pacman -Qeq` (all explicitly installed packages, including dependencies).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstalledPackagesMode {
    /// Query only leaf packages (explicitly installed and not required).
    LeafOnly,
    /// Query all explicitly installed packages.
    AllExplicit,
}

/// What: Represent one mirror-status row that can produce a pacman server line.
///
/// Inputs:
/// - Parsed from a caller-selected mirror-status JSON endpoint or constructed
///   directly by callers.
///
/// Output:
/// - Portable mirror metadata for deterministic filtering and mirrorlist generation.
///
/// Details:
/// - `url` is a mirror base URL; generation appends `/$repo/os/$arch`.
/// - `active` and `protocols` are source metadata, not a live health claim by
///   this library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorInfo {
    /// Mirror base URL, normally ending in `/`.
    pub url: String,
    /// Whether the discovery source marked the mirror active.
    pub active: bool,
    /// Transport protocols advertised by the discovery source.
    pub protocols: Vec<String>,
}

/// What: Hold explicit bounds for caller-client mirror-status discovery.
///
/// Inputs:
/// - Constructed directly or with [`MirrorDiscoveryLimits::default`].
///
/// Output:
/// - Maximum response bytes and accepted mirror rows for one discovery request.
///
/// Details:
/// - Bounds apply before JSON parsing and while accepting valid rows, keeping
///   remote endpoint responses from causing unbounded resource use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorDiscoveryLimits {
    /// Maximum response-body bytes accepted before JSON parsing.
    pub max_response_bytes: usize,
    /// Maximum valid mirror rows returned to the caller.
    pub max_mirrors: usize,
}

impl Default for MirrorDiscoveryLimits {
    /// What: Provide conservative default bounds for one mirror-status request.
    ///
    /// Inputs: None.
    ///
    /// Output:
    /// - A 512 KiB response bound and 128 returned mirrors.
    ///
    /// Details:
    /// - Callers can choose tighter limits for constrained environments or
    ///   larger explicit limits when their application has reviewed the cost.
    fn default() -> Self {
        Self {
            max_response_bytes: 512 * 1024,
            max_mirrors: 128,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    /// What: Verify `rebuild_name_index` populates `HashMap` correctly.
    ///
    /// Inputs:
    /// - `OfficialIndex` with two packages.
    ///
    /// Output:
    /// - `HashMap` contains lowercase names mapped to correct indices.
    ///
    /// Details:
    /// - Tests that the `HashMap` is built correctly and supports case-insensitive lookups.
    fn rebuild_name_index_populates_hashmap() {
        let mut index = OfficialIndex {
            pkgs: vec![
                OfficialPackage {
                    name: "PackageA".to_string(),
                    repo: "core".to_string(),
                    arch: "x86_64".to_string(),
                    version: "1.0".to_string(),
                    description: "Desc A".to_string(),
                },
                OfficialPackage {
                    name: "PackageB".to_string(),
                    repo: "extra".to_string(),
                    arch: "any".to_string(),
                    version: "2.0".to_string(),
                    description: "Desc B".to_string(),
                },
            ],
            name_to_idx: HashMap::new(),
        };

        index.rebuild_name_index();

        assert_eq!(index.name_to_idx.len(), 2);
        assert_eq!(index.name_to_idx.get("packagea"), Some(&0));
        assert_eq!(index.name_to_idx.get("packageb"), Some(&1));
        // Original case should not be found
        assert_eq!(index.name_to_idx.get("PackageA"), None);
    }

    #[test]
    /// What: Verify `find_package_by_name` uses `HashMap` for O(1) lookup.
    ///
    /// Inputs:
    /// - Seed index with packages and rebuilt `HashMap`.
    ///
    /// Output:
    /// - Package found via case-insensitive name lookup.
    ///
    /// Details:
    /// - Tests that find works with different case variations.
    #[allow(deprecated)]
    fn find_package_by_name_uses_hashmap() {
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
            name_to_idx: HashMap::new(),
        };

        index.rebuild_name_index();

        // Test exact case
        let result = index.find_package_by_name("ripgrep");
        assert!(result.is_some());
        assert_eq!(result.map(|p| p.name.as_str()), Some("ripgrep"));

        // Test different case (HashMap uses lowercase)
        let result_upper = index.find_package_by_name("RIPGREP");
        assert!(result_upper.is_some());
        assert_eq!(result_upper.map(|p| p.name.as_str()), Some("ripgrep"));

        // Test non-existent package
        let not_found = index.find_package_by_name("nonexistent");
        assert!(not_found.is_none());
    }

    #[test]
    /// What: Verify `find_package_by_name` falls back to linear scan when `HashMap` is empty.
    ///
    /// Inputs:
    /// - `OfficialIndex` with packages but empty `name_to_idx`.
    ///
    /// Output:
    /// - Package found via linear scan fallback.
    ///
    /// Details:
    /// - Tests that the fallback mechanism works when index is not rebuilt.
    #[allow(deprecated)]
    fn find_package_by_name_fallback_to_linear_scan() {
        let index = OfficialIndex {
            pkgs: vec![OfficialPackage {
                name: "test-package".to_string(),
                repo: "core".to_string(),
                arch: "x86_64".to_string(),
                version: "1.0".to_string(),
                description: "Test".to_string(),
            }],
            name_to_idx: HashMap::new(),
        };

        // Should still find package via linear scan
        let result = index.find_package_by_name("test-package");
        assert!(result.is_some());
        assert_eq!(result.map(|p| p.name.as_str()), Some("test-package"));

        // Case-insensitive fallback
        let result_upper = index.find_package_by_name("TEST-PACKAGE");
        assert!(result_upper.is_some());
    }

    #[test]
    /// What: Verify serialization and deserialization of `OfficialIndex`.
    ///
    /// Inputs:
    /// - `OfficialIndex` with packages and rebuilt name index.
    ///
    /// Output:
    /// - Deserialized index matches original, and name index can be rebuilt.
    ///
    /// Details:
    /// - Tests that `name_to_idx` is skipped during serialization.
    /// - Verifies that index can be rebuilt after deserialization.
    fn serialization_deserialization() {
        let mut index = OfficialIndex {
            pkgs: vec![
                OfficialPackage {
                    name: "package1".to_string(),
                    repo: "core".to_string(),
                    arch: "x86_64".to_string(),
                    version: "1.0".to_string(),
                    description: "Package 1".to_string(),
                },
                OfficialPackage {
                    name: "package2".to_string(),
                    repo: "extra".to_string(),
                    arch: "any".to_string(),
                    version: "2.0".to_string(),
                    description: "Package 2".to_string(),
                },
            ],
            name_to_idx: HashMap::new(),
        };

        index.rebuild_name_index();

        // Serialize
        let json = serde_json::to_string(&index).expect("Serialization should succeed");
        assert!(!json.contains("name_to_idx")); // Should be skipped

        // Deserialize
        let mut deserialized: OfficialIndex =
            serde_json::from_str(&json).expect("Deserialization should succeed");
        assert_eq!(deserialized.pkgs.len(), 2);
        assert!(deserialized.name_to_idx.is_empty()); // Should be empty after deserialization

        // Rebuild index
        deserialized.rebuild_name_index();
        assert_eq!(deserialized.name_to_idx.len(), 2);
        assert_eq!(deserialized.name_to_idx.get("package1"), Some(&0));
        assert_eq!(deserialized.name_to_idx.get("package2"), Some(&1));

        // Verify find works after rebuild
        let found = deserialized.get("package1");
        assert!(found.is_some());
        assert_eq!(found.map(|p| p.name.as_str()), Some("package1"));
    }

    #[test]
    /// What: Verify `IndexQueryResult` creation and serialization.
    ///
    /// Inputs:
    /// - `IndexQueryResult` with package and optional fuzzy score.
    ///
    /// Output:
    /// - Result can be created and serialized correctly.
    ///
    /// Details:
    /// - Tests both with and without fuzzy score.
    fn index_query_result_creation() {
        let package = OfficialPackage {
            name: "test".to_string(),
            repo: "core".to_string(),
            arch: "x86_64".to_string(),
            version: "1.0".to_string(),
            description: "Test package".to_string(),
        };

        // With fuzzy score
        let result_with_score = IndexQueryResult {
            package: package.clone(),
            fuzzy_score: Some(100),
        };
        assert_eq!(result_with_score.fuzzy_score, Some(100));

        // Without fuzzy score
        let result_without_score = IndexQueryResult {
            package,
            fuzzy_score: None,
        };
        assert_eq!(result_without_score.fuzzy_score, None);

        // Serialization test
        let json = serde_json::to_string(&result_with_score).expect("Should serialize");
        let deserialized: IndexQueryResult =
            serde_json::from_str(&json).expect("Should deserialize");
        assert_eq!(deserialized.fuzzy_score, Some(100));
        assert_eq!(deserialized.package.name, "test");
    }

    #[test]
    /// What: `get` matches names case-insensitively.
    ///
    /// Inputs: `RipGrep` with a built map.
    ///
    /// Output: found for `ripgrep` and `RIPGREP`.
    ///
    /// Details: SON-11.
    fn get_hits_case_insensitively() {
        let index = OfficialIndex::from_packages(vec![pkg("RipGrep", "extra", "14-1")]);
        assert_eq!(
            index.get("ripgrep").map(|p| p.name.as_str()),
            Some("RipGrep")
        );
        assert_eq!(
            index.get("RIPGREP").map(|p| p.name.as_str()),
            Some("RipGrep")
        );
    }

    #[test]
    /// What: With a built map, a miss does not scan `pkgs`.
    ///
    /// Inputs: map built, then a package pushed without a rebuild.
    ///
    /// Output: `get` is `None`; the legacy lookup scans and finds it.
    ///
    /// Details: SON-11, pins the accepted difference (D4).
    #[allow(deprecated)]
    fn get_miss_does_not_scan() {
        let mut index = OfficialIndex::from_packages(vec![pkg("a", "core", "1-1")]);
        index.pkgs.push(pkg("late", "extra", "1-1"));
        assert!(index.get("late").is_none());
        assert!(index.find_package_by_name("late").is_some());
    }

    #[test]
    /// What: A stale map hit is rejected and resolved by a scan.
    ///
    /// Inputs: map built for `[a, b]`, then `pkgs` swapped.
    ///
    /// Output: `get("a")` returns `a`; the legacy lookup returns `b`.
    ///
    /// Details: SON-11.
    #[allow(deprecated)]
    fn get_rejects_stale_hit() {
        let mut index =
            OfficialIndex::from_packages(vec![pkg("a", "core", "1-1"), pkg("b", "core", "1-1")]);
        index.pkgs.swap(0, 1);
        assert_eq!(index.get("a").map(|p| p.name.as_str()), Some("a"));
        assert_eq!(
            index.find_package_by_name("a").map(|p| p.name.as_str()),
            Some("b")
        );
    }

    #[test]
    /// What: With an empty map, `get` returns the first duplicate.
    ///
    /// Inputs: `endeavouros/dracut`, `extra/dracut`, no map.
    ///
    /// Output: the `endeavouros` package.
    ///
    /// Details: pacman search order.
    fn get_empty_map_returns_first_duplicate() {
        let index = OfficialIndex {
            pkgs: vec![
                pkg("dracut", "endeavouros", "113_eos-1"),
                pkg("dracut", "extra", "112-1"),
            ],
            name_to_idx: HashMap::new(),
        };
        assert_eq!(
            index.get("dracut").map(|p| p.repo.as_str()),
            Some("endeavouros")
        );
    }

    #[test]
    /// What: `get` follows the map's duplicate policy.
    ///
    /// Inputs: the same duplicate pair via `from_packages` and via `rebuild_name_index`.
    ///
    /// Output: first-wins and last-wins respectively.
    ///
    /// Details: settles wave 3 OPEN-2 for the new lookup.
    fn get_follows_map_duplicate_policy() {
        let pkgs = vec![
            pkg("dracut", "endeavouros", "113_eos-1"),
            pkg("dracut", "extra", "112-1"),
        ];
        let first = OfficialIndex::from_packages(pkgs.clone());
        assert_eq!(
            first.get("dracut").map(|p| p.repo.as_str()),
            Some("endeavouros")
        );
        let mut last = OfficialIndex {
            pkgs,
            name_to_idx: HashMap::new(),
        };
        last.rebuild_name_index();
        assert_eq!(last.get("dracut").map(|p| p.repo.as_str()), Some("extra"));
    }

    /// What: Build a package for `from_packages` tests.
    ///
    /// Inputs: `name`, `repo`, `version`.
    ///
    /// Output: an `OfficialPackage` with empty arch and description.
    ///
    /// Details: test helper.
    fn pkg(name: &str, repo: &str, version: &str) -> OfficialPackage {
        OfficialPackage {
            name: name.to_string(),
            repo: repo.to_string(),
            arch: String::new(),
            version: version.to_string(),
            description: String::new(),
        }
    }

    #[test]
    /// What: `from_packages` keeps the first package for a case-insensitive duplicate name.
    ///
    /// Inputs: `Dracut` in `endeavouros`, then `dracut` in `extra`.
    ///
    /// Output: lookup of `dracut` returns the `endeavouros` package; both stay in `pkgs`.
    ///
    /// Details: pacman resolves names to the first repository in pacman.conf order.
    fn from_packages_keeps_first_duplicate() {
        let index = OfficialIndex::from_packages(vec![
            pkg("Dracut", "endeavouros", "113_eos-1"),
            pkg("dracut", "extra", "112-1"),
            pkg("vim", "extra", "9.1-1"),
        ]);
        assert_eq!(index.pkgs.len(), 3);
        let found = index.get("dracut");
        assert_eq!(found.map(|p| p.repo.as_str()), Some("endeavouros"));
        assert_eq!(index.name_to_idx.get("dracut"), Some(&0));
        assert_eq!(index.name_to_idx.get("vim"), Some(&2));
    }

    #[test]
    /// What: Legacy `rebuild_name_index` still resolves duplicates last-wins.
    ///
    /// Inputs: the same duplicate pair as above.
    ///
    /// Output: lookup returns the `extra` package.
    ///
    /// Details: OPEN-2 legacy pin; changing it is observable.
    fn rebuild_name_index_still_last_wins() {
        let mut index = OfficialIndex {
            pkgs: vec![
                pkg("Dracut", "endeavouros", "113_eos-1"),
                pkg("dracut", "extra", "112-1"),
            ],
            name_to_idx: HashMap::new(),
        };
        index.rebuild_name_index();
        let found = index.get("dracut");
        assert_eq!(found.map(|p| p.repo.as_str()), Some("extra"));
    }

    #[test]
    /// What: `from_packages` on an empty list gives an empty index.
    ///
    /// Inputs: empty vector.
    ///
    /// Output: no packages and no names.
    ///
    /// Details: edge case.
    fn from_packages_empty() {
        let index = OfficialIndex::from_packages(Vec::new());
        assert_eq!(index.pkgs, Vec::<OfficialPackage>::new());
        assert!(index.name_to_idx.is_empty());
        assert!(index.get("x").is_none());
    }

    #[test]
    /// What: `RepoFetchFailure::new` trims stderr and `Display` follows the documented shape.
    ///
    /// Inputs: an unknown-repository failure with a trailing newline, and an invalid name.
    ///
    /// Output: trimmed stderr; `"{repo}: {kind} ({stderr})"` and `"{repo}: {kind}"`.
    ///
    /// Details: pins the example from the type's documentation.
    fn repo_fetch_failure_new_and_display() {
        let failure = RepoFetchFailure::new(
            "multilib".to_string(),
            RepoFailureKind::UnknownRepository,
            Some(1),
            "error: repository \"multilib\" was not found.\n".to_string(),
        );
        assert_eq!(
            failure.stderr,
            "error: repository \"multilib\" was not found."
        );
        assert_eq!(
            failure.to_string(),
            "multilib: repository is not configured in pacman.conf (error: repository \"multilib\" was not found.)"
        );
        let invalid = RepoFetchFailure::new(
            "-x".to_string(),
            RepoFailureKind::InvalidName,
            None,
            String::new(),
        );
        assert_eq!(invalid.to_string(), "-x: repository name starts with '-'");
    }

    #[test]
    /// What: `IndexFetchOptions` builder and `IndexFetchReport` helpers.
    ///
    /// Inputs: default and strict options; a report with and without failures.
    ///
    /// Output: `is_strict` and `is_complete` reflect the inputs.
    ///
    /// Details: unit coverage of the small accessors.
    fn options_and_report_accessors() {
        assert!(!IndexFetchOptions::new().is_strict());
        assert_eq!(IndexFetchOptions::new(), IndexFetchOptions::default());
        assert!(IndexFetchOptions::new().strict(true).is_strict());
        let complete = IndexFetchReport::new(OfficialIndex::default(), vec!["core".into()], vec![]);
        assert!(complete.is_complete());
        let partial = IndexFetchReport::new(
            OfficialIndex::from_packages(vec![pkg("a", "core", "1")]),
            vec!["core".into()],
            vec![RepoFetchFailure::new(
                "x".into(),
                RepoFailureKind::CommandFailed,
                Some(1),
                String::new(),
            )],
        );
        assert!(!partial.is_complete());
        assert_eq!(partial.into_index().pkgs.len(), 1);
    }

    #[test]
    /// What: `OfficialIndex::get` fast paths match lowercase, mixed-case, long, Unicode, and stale entries.
    ///
    /// Inputs:
    /// - Index containing short ASCII, >128-byte ASCII, and non-ASCII package names.
    ///
    /// Output:
    /// - Exact package matches across all lookup paths, including stale `name_to_idx` recovery.
    ///
    /// Details:
    /// - Covers direct-borrow, stack-lowercased, heap-lowercased, and fallback scan branches.
    fn get_fast_paths_cover_ascii_long_unicode_and_stale() {
        let long_name = "p".repeat(160);
        let long_upper = "P".repeat(160);
        let mut index = OfficialIndex::from_packages(vec![
            pkg("RipGrep", "extra", "14-1"),
            pkg(&long_name, "extra", "1-1"),
            pkg("pkg-Ö", "extra", "2-1"),
        ]);

        assert_eq!(
            index.get("ripgrep").map(|p| p.name.as_str()),
            Some("RipGrep")
        );
        assert_eq!(
            index.get("RIPGREP").map(|p| p.name.as_str()),
            Some("RipGrep")
        );
        assert_eq!(
            index.get(&long_upper).map(|p| p.name.as_str()),
            Some(long_name.as_str())
        );
        assert_eq!(index.get("pkg-ö").map(|p| p.name.as_str()), Some("pkg-Ö"));
        assert_eq!(index.get("PKG-Ö").map(|p| p.name.as_str()), Some("pkg-Ö"));
        assert!(index.get("missing").is_none());

        // Stale index pointing at wrong package must fall back to scan.
        index.name_to_idx.insert("ripgrep".to_string(), 2);
        assert_eq!(
            index.get("RipGrep").map(|p| p.name.as_str()),
            Some("RipGrep")
        );
    }
}
