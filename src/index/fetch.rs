//! Official repository index fetching functions for the index module.

use crate::process::{ToolCommand, overlap};
use std::collections::HashSet;

use crate::cli_operands::is_option_like;
use crate::error::{ArchToolkitError, IndexError, Result};
use crate::types::index::{
    IndexFetchOptions, IndexFetchReport, OfficialIndex, OfficialPackage, RepoFailureKind,
    RepoFetchFailure,
};

#[cfg(feature = "aur")]
use crate::client::{ArchClient, rate_limit_archlinux};

/// Default repositories queried when the caller does not supply a repo list.
const DEFAULT_REPOS: [&str; 3] = ["core", "extra", "multilib"];

/// Upper bound for `pacman -Sl` processes running at the same time.
const MAX_PARALLEL_LISTINGS: usize = 4;

/// What: Fetch the official package index using `pacman -Sl`.
///
/// Inputs:
/// - None: Attempts to fetch via `pacman -Sl` command.
///
/// Output:
/// - `Ok(OfficialIndex)` containing all official packages with name index rebuilt.
/// - `Err` if pacman is unavailable or output cannot be parsed.
///
/// Details:
/// - Uses `pacman -Sl` for fast, local fetching (no network required).
/// - Queries the default repositories (core, extra, multilib) only. On
///   derivative distros (`EndeavourOS`, `CachyOS`, ...) combine
///   [`detect_enabled_repos`] with [`fetch_official_index_for_repos`] instead.
/// - For API fallback, use `fetch_official_index_async()` instead.
/// - Rebuilds name index after fetching for O(1) lookups.
/// - Deprecated: use [`fetch_official_index_with`] with [`detect_enabled_repos`], which
///   follows pacman.conf order and reports repositories it cannot list.
///
/// # Errors
///
/// - Returns `Err(ArchToolkitError::Parse)` if pacman is unavailable or output cannot be parsed.
///
/// # Example
///
/// Migration to the replacement:
///
/// ```no_run
/// use arch_toolkit::index::{IndexFetchOptions, detect_enabled_repos, fetch_official_index_with};
///
/// // Was: let index = fetch_official_index()?;
/// let index = fetch_official_index_with(&detect_enabled_repos(), &IndexFetchOptions::new())?.index;
/// println!("Found {} official packages", index.pkgs.len());
/// # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
/// ```
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::index::fetch_official_index_with` with `arch_toolkit::index::detect_enabled_repos()` instead; this function queries a fixed core/extra/multilib list and fails entirely when one of them is not configured"
)]
pub fn fetch_official_index() -> Result<OfficialIndex> {
    fetch_via_pacman(&DEFAULT_REPOS)
}

/// What: Fetch the official package index for an explicit repository list.
///
/// Inputs:
/// - `repos`: Repository names to query via `pacman -Sl <repo>`, in order.
///
/// Output:
/// - `Ok(OfficialIndex)` containing packages from the given repositories.
/// - `Err` if pacman is unavailable or a repository query fails.
///
/// Details:
/// - Lets callers include derivative-distro repositories (`EndeavourOS`,
///   `CachyOS`, Chaotic-AUR, ...) that the default list omits; discover them
///   with [`detect_enabled_repos`].
/// - Deduplicates by `(repo, name)` and rebuilds the name index, exactly like
///   [`fetch_official_index`].
/// - Deprecated: use [`fetch_official_index_with`], which keeps the caller's repository
///   order and reports an unknown repository instead of failing the whole fetch.
///
/// # Errors
///
/// - Returns `Err(ArchToolkitError::Parse)` if pacman is unavailable, a listed
///   repository is unknown to pacman, or output cannot be parsed.
///
/// # Example
///
/// Migration to the replacement:
///
/// ```no_run
/// use arch_toolkit::index::{IndexFetchOptions, detect_enabled_repos, fetch_official_index_with};
///
/// let repos = detect_enabled_repos();
/// // Was: let index = fetch_official_index_for_repos(&repo_refs)?;
/// let report = fetch_official_index_with(&repos, &IndexFetchOptions::new())?;
/// println!("Found {} packages across {} repos", report.index.pkgs.len(), report.fetched_repos.len());
/// # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
/// ```
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::index::fetch_official_index_with` instead; this function fails entirely when one repository is unknown and orders packages by repository name instead of pacman.conf order"
)]
pub fn fetch_official_index_for_repos(repos: &[&str]) -> Result<OfficialIndex> {
    fetch_via_pacman(repos)
}

/// What: Discover repositories enabled in `/etc/pacman.conf`.
///
/// Inputs:
/// - None: Reads the system pacman configuration.
///
/// Output:
/// - Repository names in declaration order (e.g., `["core", "extra", "multilib", "chaotic-aur"]`).
/// - The default list (core, extra, multilib) when the file cannot be read.
///
/// Details:
/// - Parses `[section]` headers, skipping `[options]`, and follows top-level
///   `Include =` directives one level deep (with simple `*` glob support) so
///   repos declared in included files are found too.
/// - Purely local file parsing; never invokes pacman or the network.
#[must_use]
pub fn detect_enabled_repos() -> Vec<String> {
    detect_enabled_repos_from(std::path::Path::new("/etc/pacman.conf"))
}

/// What: Discover repositories enabled in a specific pacman configuration file.
///
/// Inputs:
/// - `path`: Path to a pacman.conf-style file.
///
/// Output:
/// - Repository names in declaration order; the default list (core, extra,
///   multilib) when the file cannot be read.
///
/// Details:
/// - Same parsing rules as [`detect_enabled_repos`]; exists so callers and
///   tests can target non-system configuration files.
#[must_use]
pub fn detect_enabled_repos_from(path: &std::path::Path) -> Vec<String> {
    let Ok(content) = std::fs::read_to_string(path) else {
        tracing::debug!(path = %path.display(), "pacman.conf unreadable; using default repos");
        return DEFAULT_REPOS.iter().map(ToString::to_string).collect();
    };

    let mut repos: Vec<String> = Vec::new();
    collect_repo_sections(&content, &mut repos, true);
    if repos.is_empty() {
        return DEFAULT_REPOS.iter().map(ToString::to_string).collect();
    }
    repos
}

/// What: Collect repository section names from pacman.conf content.
///
/// Inputs:
/// - `content`: File content to scan.
/// - `repos`: Accumulator preserving declaration order without duplicates.
/// - `follow_includes`: Follow `Include =` directives (one level deep).
///
/// Details:
/// - `[options]` is skipped; comment lines (`#`) are ignored.
/// - Include values support a trailing `*` glob within a single directory,
///   matching pacman's common `Include = /etc/pacman.d/*.conf` usage.
fn collect_repo_sections(content: &str, repos: &mut Vec<String>, follow_includes: bool) {
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let section = section.trim();
            if !section.is_empty()
                && !section.eq_ignore_ascii_case("options")
                && !repos.iter().any(|r| r == section)
            {
                repos.push(section.to_string());
            }
        } else if follow_includes && let Some(value) = line.strip_prefix("Include") {
            let Some(include_path) = value.split('=').nth(1).map(str::trim) else {
                continue;
            };
            for file in expand_include_glob(include_path) {
                if let Ok(included) = std::fs::read_to_string(&file) {
                    collect_repo_sections(&included, repos, false);
                }
            }
        }
    }
}

/// What: Expand a pacman.conf `Include` value into concrete file paths.
///
/// Inputs:
/// - `pattern`: Literal path or a pattern with `*` in the file-name component.
///
/// Output:
/// - Matching paths, sorted for deterministic ordering; the literal path when
///   no glob character is present.
///
/// Details:
/// - Only file-name globs are supported (e.g., `/etc/pacman.d/*.conf`), which
///   covers pacman's common usage without pulling in a glob dependency.
fn expand_include_glob(pattern: &str) -> Vec<std::path::PathBuf> {
    let path = std::path::Path::new(pattern);
    let Some(file_pattern) = path.file_name().and_then(|f| f.to_str()) else {
        return Vec::new();
    };
    if !file_pattern.contains('*') {
        return vec![path.to_path_buf()];
    }
    let Some(parent) = path.parent() else {
        return Vec::new();
    };
    let (prefix, suffix) = file_pattern.split_once('*').unwrap_or((file_pattern, ""));
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut matches: Vec<std::path::PathBuf> = entries
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|f| f.to_str())
                .is_some_and(|name| name.starts_with(prefix) && name.ends_with(suffix))
        })
        .collect();
    matches.sort();
    matches
}

/// What: Fetch the official package index asynchronously, trying pacman first and falling back to API.
///
/// Inputs:
/// - None: Attempts to fetch via `pacman -Sl` first, then falls back to Arch Packages API.
///
/// Output:
/// - `Result<OfficialIndex>` containing all official packages with name index rebuilt.
///
/// Details:
/// - Tries `pacman -Sl` first (fast, local, no network required).
/// - Falls back to Arch Packages API if pacman is unavailable or fails.
/// - API method requires `aur` feature and network access.
/// - Rebuilds name index after fetching for O(1) lookups.
/// - Deprecated: use [`fetch_official_index_with_async`] with [`detect_enabled_repos`]. The
///   replacement is pacman-only (no archweb API fallback) and reports per-repository failures.
///
/// # Errors
///
/// - Returns `Err(ArchToolkitError::Parse)` if API fetch fails and pacman is unavailable.
///
/// # Example
///
/// Migration to the replacement:
///
/// ```no_run
/// use arch_toolkit::index::{
///     IndexFetchOptions, detect_enabled_repos, fetch_official_index_with_async,
/// };
///
/// # async fn example() -> Result<(), arch_toolkit::error::ArchToolkitError> {
/// // Was: let index = fetch_official_index_async().await?;
/// let index = fetch_official_index_with_async(detect_enabled_repos(), IndexFetchOptions::new())
///     .await?
///     .index;
/// println!("Found {} official packages", index.pkgs.len());
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "index")]
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::index::fetch_official_index_with_async` with `arch_toolkit::index::detect_enabled_repos()` instead; this function queries a fixed core/extra/multilib list, so the pacman attempt fails when one of them is not configured, and it then falls back to the archweb API (with the `aur` feature); the replacement is pacman-only and reports per-repository failures"
)]
pub async fn fetch_official_index_async() -> Result<OfficialIndex> {
    // Try pacman first (fast, local)
    match tokio::task::spawn_blocking(|| fetch_via_pacman(&DEFAULT_REPOS))
        .await
        .map_err(|e| ArchToolkitError::Parse(format!("Blocking task failed: {e}")))?
    {
        Ok(index) => {
            tracing::debug!("Successfully fetched official index via pacman");
            return Ok(index);
        }
        Err(e) => {
            tracing::debug!("Failed to fetch via pacman: {}, falling back to API", e);
        }
    }

    // Fallback to API if pacman unavailable
    #[cfg(feature = "aur")]
    {
        let client = crate::client::ArchClient::new()
            .map_err(|e| ArchToolkitError::Parse(format!("Failed to create HTTP client: {e}")))?;
        fetch_via_api(&client).await
    }

    #[cfg(not(feature = "aur"))]
    {
        Err(ArchToolkitError::Parse(
            "pacman unavailable and API fetch requires 'aur' feature".to_string(),
        ))
    }
}

/// What: Fetch the official package index for an explicit repository list, asynchronously.
///
/// Inputs:
/// - `repos`: Repository names to query via `pacman -Sl <repo>`, in order.
///
/// Output:
/// - `Result<OfficialIndex>` containing packages from the given repositories.
///
/// Details:
/// - Pacman-only: unlike [`fetch_official_index_async`], this never falls back
///   to the network API, so behavior is predictable for offline-first callers.
/// - Runs the blocking pacman queries via `tokio::task::spawn_blocking`.
/// - Deprecated: use [`fetch_official_index_with_async`], which keeps the caller's
///   repository order and reports an unknown repository instead of failing the whole fetch.
///
/// # Errors
///
/// - Returns `Err(ArchToolkitError::Parse)` if pacman is unavailable, a listed
///   repository is unknown to pacman, or the blocking task fails.
///
/// # Example
///
/// Migration to the replacement:
///
/// ```no_run
/// use arch_toolkit::index::{IndexFetchOptions, fetch_official_index_with_async};
///
/// # async fn example() -> Result<(), arch_toolkit::error::ArchToolkitError> {
/// let repos = vec!["core".to_string(), "extra".to_string(), "chaotic-aur".to_string()];
/// // Was: let index = fetch_official_index_for_repos_async(repos).await?;
/// let report = fetch_official_index_with_async(repos, IndexFetchOptions::new()).await?;
/// for failure in &report.failures {
///     eprintln!("skipped {failure}");
/// }
/// println!("Found {} packages", report.index.pkgs.len());
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "index")]
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::index::fetch_official_index_with_async` instead; this function fails entirely when one repository is unknown and orders packages by repository name instead of pacman.conf order"
)]
pub async fn fetch_official_index_for_repos_async(repos: Vec<String>) -> Result<OfficialIndex> {
    tokio::task::spawn_blocking(move || {
        let repo_refs: Vec<&str> = repos.iter().map(String::as_str).collect();
        fetch_via_pacman(&repo_refs)
    })
    .await
    .map_err(|e| ArchToolkitError::Parse(format!("Blocking task failed: {e}")))?
}

/// What: Outcome of one `pacman -Sl -- <repo>` call.
///
/// Inputs:
/// - Produced by [`list_repo`].
///
/// Output:
/// - The listed packages, pacman's rejection, or a refused name.
///
/// Details:
/// - A spawn failure is not a variant; [`list_repo`] returns it as `Err(io::Error)`.
enum RepoListing {
    /// pacman succeeded; packages in pacman's output order.
    Listed(Vec<OfficialPackage>),
    /// pacman exited unsuccessfully.
    Rejected {
        /// Exit code; `None` when killed by a signal.
        status: Option<i32>,
        /// Lossy, untrimmed stderr.
        stderr: String,
    },
    /// The name starts with `-`; pacman was not run.
    InvalidName,
}

/// What: List one repository with `pacman -Sl -- <repo>`.
///
/// Inputs:
/// - `repo`: Repository name.
///
/// Output:
/// - `Ok(RepoListing)` describing the outcome; `Err(io::Error)` when pacman could not be spawned.
///
/// Details:
/// - Option-like names return `InvalidName` without a subprocess (no valid repository name
///   starts with `-`); otherwise `--` ends option parsing before the name.
/// - Sets `LC_ALL=C`/`LANG=C` and a null stdin.
/// - Parses `repo name version [installed]` lines, skipping lines whose repository column
///   differs from `repo`; keeps pacman's output order.
fn list_repo(repo: &str) -> std::io::Result<RepoListing> {
    if is_option_like(repo) {
        tracing::debug!(
            "Skipping pacman -Sl {}: repository name starts with '-'",
            repo
        );
        return Ok(RepoListing::InvalidName);
    }
    tracing::debug!("Running: pacman -Sl {}", repo);
    let output = ToolCommand::pacman().args(["-Sl"]).operands([repo]).run()?;

    if !output.status.success() {
        return Ok(RepoListing::Rejected {
            status: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }

    let text = String::from_utf8_lossy(&output.stdout);
    Ok(RepoListing::Listed(parse_sl_lines(&text, repo)))
}

/// What: List several repositories, a few at the same time.
///
/// Inputs:
/// - `repos`: Repository names, taken only when their group starts.
/// - `parallel`: How many listings may run at once; at least 1.
///
/// Output:
/// - One [`list_repo`] result per name, in the order of `repos`.
///
/// Details:
/// - Lazy per group of `parallel` names, so a caller that stops early starts no further group.
///   `pacman -Sl` only reads the local sync databases.
fn list_repos<'r>(
    mut repos: impl Iterator<Item = &'r str>,
    parallel: usize,
) -> impl Iterator<Item = (&'r str, std::io::Result<RepoListing>)> {
    std::iter::from_fn(move || {
        let group: Vec<&str> = repos.by_ref().take(parallel).collect();
        let (last, others) = group.split_last()?;
        Some(std::thread::scope(|scope| {
            let mut running = Vec::with_capacity(others.len());
            for repo in others {
                running.push((*repo, overlap(scope, move || list_repo(repo))));
            }
            let last = (*last, list_repo(last));
            let mut listings = Vec::with_capacity(group.len());
            for (repo, listing) in running {
                listings.push((repo, listing.join()));
            }
            listings.push(last);
            listings
        }))
    })
    .flatten()
}

/// What: Parse `pacman -Sl` output for one repository.
///
/// Inputs:
/// - `text`: pacman stdout.
/// - `repo`: The repository that was queried.
///
/// Output:
/// - Packages in output order; `arch` and `description` are empty (not in `-Sl` output).
///
/// Details:
/// - Format: `repo pkgname version [installed]`; lines without a name or with a different
///   repository column are skipped; a missing version becomes empty.
fn parse_sl_lines(text: &str, repo: &str) -> Vec<OfficialPackage> {
    let mut pkgs = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(repo_part) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let version = parts.next().unwrap_or("");

        // Verify repo matches expected (sanity check)
        if repo_part != repo {
            continue;
        }

        pkgs.push(OfficialPackage {
            name: name.to_string(),
            repo: repo_part.to_string(),
            arch: String::new(),
            version: version.to_string(),
            description: String::new(),
        });
    }
    pkgs
}

/// What: Fetch official packages using `pacman -Sl` command (legacy semantics).
///
/// Inputs:
/// - `repos`: Repository names to query, in order.
///
/// Output:
/// - `Ok(OfficialIndex)` with packages from pacman output, deduplicated and indexed.
/// - `Err` if pacman command fails or output cannot be parsed.
///
/// Details:
/// - Executes `pacman -Sl -- <repo>` for each given repository; the first failure ends
///   the fetch.
/// - Sorts by `(repo, name)`, deduplicates by `(repo, name)` and rebuilds the name index
///   last-wins. Used by the deprecated fetch functions, whose output wave 0 tests pin.
///
/// # Errors
///
/// - Returns `Err(ArchToolkitError::Parse)` if pacman is unavailable, a repository is
///   rejected or the name starts with `-`.
fn fetch_via_pacman(repos: &[&str]) -> Result<OfficialIndex> {
    let mut pkgs = Vec::new();

    for repo in repos {
        let listing = list_repo(repo).map_err(|e| {
            ArchToolkitError::Parse(format!("Failed to execute pacman -Sl {repo}: {e}"))
        })?;
        match listing {
            RepoListing::Listed(listed) => pkgs.extend(listed),
            RepoListing::Rejected { stderr, .. } => {
                return Err(ArchToolkitError::Parse(format!(
                    "pacman -Sl {repo} failed: {stderr}"
                )));
            }
            RepoListing::InvalidName => {
                return Err(ArchToolkitError::Parse(format!(
                    "pacman -Sl {repo} skipped: repository name starts with '-'"
                )));
            }
        }
    }

    // Deduplicate by (repo, name)
    pkgs.sort_by(|a, b| a.repo.cmp(&b.repo).then(a.name.cmp(&b.name)));
    pkgs.dedup_by(|a, b| a.repo == b.repo && a.name == b.name);

    let mut index = OfficialIndex {
        pkgs,
        name_to_idx: std::collections::HashMap::new(),
    };
    index.rebuild_name_index();

    tracing::debug!("Fetched {} packages via pacman", index.pkgs.len());
    Ok(index)
}

/// What: Classify a `pacman -Sl` rejection from its stderr.
///
/// Inputs:
/// - `repo`: The repository that was queried.
/// - `stderr`: pacman's stderr.
///
/// Output:
/// - `UnknownRepository` when a trimmed line equals `error: repository "<repo>" was not found.`,
///   otherwise `CommandFailed`.
///
/// Details:
/// - pacman exits 1 for every error, so the exit code cannot distinguish the cases; the
///   message is locale-stable because `LC_ALL=C` is set.
fn classify_sl_failure(repo: &str, stderr: &str) -> RepoFailureKind {
    let expected = format!("error: repository \"{repo}\" was not found.");
    if stderr.lines().any(|line| line.trim() == expected) {
        RepoFailureKind::UnknownRepository
    } else {
        RepoFailureKind::CommandFailed
    }
}

/// What: Accumulated state of one [`fetch_official_index_with`] run.
///
/// Inputs:
/// - Filled repository by repository.
///
/// Output:
/// - Packages, listed repositories and failures.
///
/// Details:
/// - Private helper that keeps the per-repository logic out of the main loop.
#[derive(Default)]
struct FetchAccumulator {
    /// Packages in caller repository order, first-seen per `(repo, name)`.
    pkgs: Vec<OfficialPackage>,
    /// Repositories listed successfully.
    fetched_repos: Vec<String>,
    /// Repositories that failed.
    failures: Vec<RepoFetchFailure>,
}

/// What: Record the outcome of listing one repository.
///
/// Inputs:
/// - `acc`: Accumulator for this fetch.
/// - `repo`: The repository that was queried.
/// - `listing`: Its outcome.
/// - `options`: Fetch options (strict mode).
///
/// Output:
/// - `Ok(())` to continue; `Err(RepositoryFailed)` in strict mode when the repository failed.
///
/// Details:
/// - Listed packages are added first-seen by `(repo, name)`; failures are logged at warn level.
fn record_repo_outcome(
    acc: &mut FetchAccumulator,
    repo: &str,
    listing: RepoListing,
    options: &IndexFetchOptions,
) -> std::result::Result<(), IndexError> {
    let failure = match listing {
        RepoListing::Listed(listed) => {
            // Each repository is listed once and `parse_sl_lines` keeps only its own lines, so a
            // duplicate `(repo, name)` can only occur within one listing.
            let mut seen = HashSet::with_capacity(listed.len());
            let first_seen: Vec<bool> = listed.iter().map(|p| seen.insert(&p.name)).collect();
            let unique = listed.into_iter().zip(first_seen);
            acc.pkgs
                .extend(unique.filter_map(|(pkg, first)| first.then_some(pkg)));
            acc.fetched_repos.push(repo.to_string());
            return Ok(());
        }
        RepoListing::Rejected { status, stderr } => {
            let kind = classify_sl_failure(repo, &stderr);
            RepoFetchFailure::new(repo.to_string(), kind, status, stderr)
        }
        RepoListing::InvalidName => RepoFetchFailure::new(
            repo.to_string(),
            RepoFailureKind::InvalidName,
            None,
            String::new(),
        ),
    };
    tracing::warn!(repo, kind = %failure.kind, "skipping repository in official index fetch");
    if options.is_strict() {
        return Err(IndexError::RepositoryFailed { failure });
    }
    acc.failures.push(failure);
    Ok(())
}

/// What: Fetch the official index for `repos` in the given order with per-repository
/// failure reporting.
///
/// Inputs:
/// - `repos`: Repository names in priority order, for example [`detect_enabled_repos`]
///   (pacman.conf order). Repeated names are queried once.
/// - `options`: [`IndexFetchOptions`]; lenient by default.
///
/// Output:
/// - `Ok(IndexFetchReport)` with the index, the listed repositories and the failures.
///
/// Details:
/// - Runs `pacman -Sl -- <repo>` per repository with `LC_ALL=C`; pacman-only, no network.
/// - Packages keep caller repository order and pacman's output order within a repository,
///   deduplicated first-seen by `(repo, name)`. Packages sharing a name across repositories
///   all stay searchable; the name lookup resolves to the first one, as pacman does
///   (built with [`OfficialIndex::from_packages`]).
/// - A repository pacman cannot list (for example one not in pacman.conf) is reported in
///   `failures` and logged; a name starting with `-` is reported as `InvalidName` without
///   running pacman.
///
/// # Errors
///
/// - `IndexError::NoRepositories` when `repos` is empty (pacman is not run).
/// - `IndexError::ToolMissing` when pacman is not installed (partial results are discarded).
/// - `IndexError::Spawn` when pacman cannot be started for another reason.
/// - `IndexError::RepositoryFailed` in strict mode, for the first failing repository.
/// - `IndexError::AllRepositoriesFailed` when no repository could be listed; an empty
///   fetch never comes back as `Ok`.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::{IndexFetchOptions, detect_enabled_repos, fetch_official_index_with};
///
/// let report = fetch_official_index_with(&detect_enabled_repos(), &IndexFetchOptions::new())?;
/// for failure in &report.failures {
///     eprintln!("skipped {failure}");
/// }
/// println!("Found {} packages", report.index.pkgs.len());
/// # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
/// ```
pub fn fetch_official_index_with<S: AsRef<str>>(
    repos: &[S],
    options: &IndexFetchOptions,
) -> std::result::Result<IndexFetchReport, IndexError> {
    if repos.is_empty() {
        return Err(IndexError::NoRepositories);
    }
    let mut queried: HashSet<&str> = HashSet::with_capacity(repos.len());
    let unique = repos
        .iter()
        .map(AsRef::as_ref)
        .filter(|repo| queried.insert(*repo));
    // Strict mode promises not to query anything after the first failure.
    let parallel = if options.is_strict() {
        1
    } else {
        MAX_PARALLEL_LISTINGS
    };
    let mut acc = FetchAccumulator::default();
    for (repo, listing) in list_repos(unique, parallel) {
        let listing = listing.map_err(|source| {
            if source.kind() == std::io::ErrorKind::NotFound {
                IndexError::ToolMissing {
                    tool: "pacman".to_string(),
                }
            } else {
                IndexError::Spawn {
                    command: format!("pacman -Sl -- {repo}"),
                    source,
                }
            }
        })?;
        record_repo_outcome(&mut acc, repo, listing, options)?;
    }
    if acc.fetched_repos.is_empty() {
        return Err(IndexError::AllRepositoriesFailed {
            failures: acc.failures,
        });
    }
    tracing::debug!("Fetched {} packages via pacman", acc.pkgs.len());
    Ok(IndexFetchReport::new(
        OfficialIndex::from_packages(acc.pkgs),
        acc.fetched_repos,
        acc.failures,
    ))
}

/// What: Async twin of [`fetch_official_index_with`].
///
/// Inputs:
/// - `repos`: Repository names in priority order.
/// - `options`: [`IndexFetchOptions`].
///
/// Output:
/// - Same as [`fetch_official_index_with`].
///
/// Details:
/// - Runs the blocking pacman queries in `tokio::task::spawn_blocking`; pacman-only.
///
/// # Errors
///
/// - Every error of [`fetch_official_index_with`], plus `IndexError::TaskFailed` when the
///   blocking task fails to join.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::{
///     IndexFetchOptions, detect_enabled_repos, fetch_official_index_with_async,
/// };
///
/// # async fn example() -> Result<(), arch_toolkit::error::ArchToolkitError> {
/// let report =
///     fetch_official_index_with_async(detect_enabled_repos(), IndexFetchOptions::new()).await?;
/// println!("Found {} packages", report.index.pkgs.len());
/// # Ok(())
/// # }
/// ```
pub async fn fetch_official_index_with_async(
    repos: Vec<String>,
    options: IndexFetchOptions,
) -> std::result::Result<IndexFetchReport, IndexError> {
    tokio::task::spawn_blocking(move || fetch_official_index_with(&repos, &options))
        .await
        .map_err(|e| IndexError::TaskFailed {
            message: e.to_string(),
        })?
}

/// archweb package search endpoint.
#[cfg(feature = "aur")]
const ARCHWEB_SEARCH_URL: &str = "https://archlinux.org/packages/search/json/";

/// (pacman repository name, archweb `repo` filter value). archweb rejects lowercase values with
/// `valid: false` (checked live 2026-11-30, D7).
#[cfg(feature = "aur")]
const ARCHWEB_REPOS: [(&str, &str); 3] = [
    ("core", "Core"),
    ("extra", "Extra"),
    ("multilib", "Multilib"),
];

/// Architectures queried per repository.
#[cfg(feature = "aur")]
const ARCHWEB_ARCHS: [&str; 2] = ["x86_64", "any"];

/// Results per archweb page (the API maximum).
#[cfg(feature = "aur")]
const ARCHWEB_PAGE_LIMIT: &str = "250";

/// Most pages accepted per repository and architecture (`extra`/`x86_64` is about 60 today).
#[cfg(feature = "aur")]
const MAX_ARCHWEB_PAGES: u64 = 200;

/// Largest accepted page body; one 250-result page is well under 1 MiB.
#[cfg(feature = "aur")]
const MAX_ARCHWEB_PAGE_BYTES: usize = 8 * 1024 * 1024;

/// What: Fetch official packages from the archweb package search API.
///
/// Inputs:
/// - `client`: HTTP client (requires the `aur` feature).
///
/// Output:
/// - `Ok(OfficialIndex)` with packages from the API, deduplicated and indexed.
/// - `Err` if API requests fail or responses cannot be parsed.
///
/// Details:
/// - Queries `https://archlinux.org/packages/search/json/` for core, extra and multilib; see
///   [`fetch_via_api_from`].
///
/// # Errors
///
/// - Returns `Err(ArchToolkitError::Parse)` if HTTP requests fail, archweb rejects the query,
///   the page count exceeds the cap, or the response structure is invalid.
/// - Returns `Err(ArchToolkitError::InputTooLong)` for an oversized page.
#[cfg(feature = "aur")]
async fn fetch_via_api(client: &ArchClient) -> Result<OfficialIndex> {
    fetch_via_api_from(
        client.http_client(),
        ARCHWEB_SEARCH_URL,
        &ARCHWEB_REPOS,
        &ARCHWEB_ARCHS,
    )
    .await
}

/// What: Fetch official packages from an archweb-compatible search endpoint.
///
/// Inputs:
/// - `http`: HTTP client.
/// - `search_url`: Search endpoint URL.
/// - `repos`: `(pacman repository name, archweb repo filter)` pairs.
/// - `archs`: Architectures to query.
///
/// Output:
/// - `Ok(OfficialIndex)` sorted and deduplicated by `(repo, name)`, with the name index built.
///
/// Details:
/// - Paginates per repository and architecture with rate limiting, bounded page bodies and a
///   page-count cap. `valid: false` (rejected filter) is an error instead of an empty result.
///   Packages carry the pacman repository name.
///
/// # Errors
///
/// Same as [`fetch_via_api`].
#[cfg(feature = "aur")]
async fn fetch_via_api_from(
    http: &reqwest::Client,
    search_url: &str,
    repos: &[(&str, &str)],
    archs: &[&str],
) -> Result<OfficialIndex> {
    let mut pkgs = Vec::new();
    for &repo in repos {
        for &arch in archs {
            fetch_archweb_repo(http, search_url, repo, arch, &mut pkgs).await?;
        }
    }

    // Deduplicate by (repo, name)
    pkgs.sort_by(|a, b| a.repo.cmp(&b.repo).then(a.name.cmp(&b.name)));
    pkgs.dedup_by(|a, b| a.repo == b.repo && a.name == b.name);

    let mut index = OfficialIndex {
        pkgs,
        name_to_idx: std::collections::HashMap::new(),
    };
    index.rebuild_name_index();

    tracing::debug!("Fetched {} packages via API", index.pkgs.len());
    Ok(index)
}

/// What: Fetch every page of one repository and architecture.
///
/// Inputs:
/// - `http`, `search_url`: Client and endpoint.
/// - `repo`: `(pacman name, archweb filter)`.
/// - `arch`: Architecture.
/// - `pkgs`: Output list.
///
/// Output:
/// - Appends the packages; `Err` on the first failed page.
///
/// Details:
/// - The page count from page 1 is checked against [`MAX_ARCHWEB_PAGES`] before page 2.
#[cfg(feature = "aur")]
async fn fetch_archweb_repo(
    http: &reqwest::Client,
    search_url: &str,
    repo: (&str, &str),
    arch: &str,
    pkgs: &mut Vec<OfficialPackage>,
) -> Result<()> {
    let (pacman_repo, repo_filter) = repo;
    let mut page: u64 = 1;
    loop {
        let json = fetch_archweb_page(http, search_url, repo_filter, arch, page).await?;
        push_archweb_results(&json, pacman_repo, arch, page, pkgs)?;
        let num_pages = json
            .get("num_pages")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1);
        if num_pages > MAX_ARCHWEB_PAGES {
            return Err(ArchToolkitError::Parse(format!(
                "archweb reported {num_pages} pages for repo={repo_filter} arch={arch}; refusing more than {MAX_ARCHWEB_PAGES} pages"
            )));
        }
        if page >= num_pages {
            return Ok(());
        }
        page += 1;
    }
}

/// What: Request and decode one archweb search page.
///
/// Inputs:
/// - `http`, `search_url`: Client and endpoint.
/// - `repo_filter`: archweb `repo` filter value.
/// - `arch`: Architecture.
/// - `page`: 1-based page number.
///
/// Output:
/// - The page's JSON value.
///
/// Details:
/// - Holds the archlinux.org rate-limit permit for the request. A body above
///   [`MAX_ARCHWEB_PAGE_BYTES`] is refused; `valid: false` is an error naming the request URL.
#[cfg(feature = "aur")]
async fn fetch_archweb_page(
    http: &reqwest::Client,
    search_url: &str,
    repo_filter: &str,
    arch: &str,
    page: u64,
) -> Result<serde_json::Value> {
    tracing::debug!(
        repo = %repo_filter,
        arch = %arch,
        page,
        "Fetching package page from API"
    );
    let _permit = rate_limit_archlinux().await;
    let mut request_url = reqwest::Url::parse(search_url).map_err(|e| {
        ArchToolkitError::Parse(format!("invalid archweb search URL {search_url}: {e}"))
    })?;
    request_url
        .query_pairs_mut()
        .append_pair("repo", repo_filter)
        .append_pair("arch", arch)
        .append_pair("limit", ARCHWEB_PAGE_LIMIT)
        .append_pair("page", &page.to_string());
    let response = http.get(request_url).send().await.map_err(|e| {
        ArchToolkitError::Parse(format!(
            "Failed to fetch packages from API (repo={repo_filter}, arch={arch}, page={page}): {e}"
        ))
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(ArchToolkitError::Parse(format!(
            "API returned error status {status} for repo={repo_filter}, arch={arch}, page={page}"
        )));
    }
    let url = response.url().to_string();
    let body = crate::http::read_bounded_response_text(
        response,
        MAX_ARCHWEB_PAGE_BYTES,
        &format!("archweb package search (repo={repo_filter}, arch={arch}, page={page})"),
        |e| ArchToolkitError::Parse(format!("failed to read archweb response: {e}")),
    )
    .await?;
    let json: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| ArchToolkitError::Parse(format!("Failed to parse JSON response: {e}")))?;
    if json.get("valid").and_then(serde_json::Value::as_bool) == Some(false) {
        return Err(ArchToolkitError::Parse(format!(
            "archweb rejected the package search for repo={repo_filter} arch={arch} ({url}); the repository filter is not accepted"
        )));
    }
    Ok(json)
}

/// What: Convert one page's `results` into packages.
///
/// Inputs:
/// - `json`: Page value.
/// - `pacman_repo`: Repository name recorded on every package.
/// - `arch`: Fallback architecture.
/// - `page`: Page number for error messages.
/// - `pkgs`: Output list.
///
/// Output:
/// - Appends packages; `Err` when `results` or a `pkgname` is missing.
///
/// Details:
/// - The repository is the pacman name whatever case archweb returns, so the index matches
///   `pacman -Sl` naming.
#[cfg(feature = "aur")]
fn push_archweb_results(
    json: &serde_json::Value,
    pacman_repo: &str,
    arch: &str,
    page: u64,
    pkgs: &mut Vec<OfficialPackage>,
) -> Result<()> {
    let results = json
        .get("results")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            ArchToolkitError::Parse(format!(
                "Invalid API response: missing 'results' array for repo={pacman_repo}, arch={arch}, page={page}"
            ))
        })?;
    for result in results {
        let field = |key: &str| result.get(key).and_then(|v| v.as_str());
        let pkgname = field("pkgname").ok_or_else(|| {
            ArchToolkitError::Parse("Invalid API response: missing 'pkgname' field".to_string())
        })?;
        let version = field("pkgver")
            .map(|ver| match field("pkgrel").unwrap_or("") {
                "" => ver.to_string(),
                rel => format!("{ver}-{rel}"),
            })
            .unwrap_or_default();
        pkgs.push(OfficialPackage {
            name: pkgname.to_string(),
            repo: pacman_repo.to_string(),
            arch: field("arch").unwrap_or(arch).to_string(),
            version,
            description: field("pkgdesc").unwrap_or_default().to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    /// What: Verify `detect_enabled_repos_from` parses section headers and skips `[options]`.
    ///
    /// Inputs:
    /// - Temporary pacman.conf with options, standard repos, and a derivative repo.
    ///
    /// Output:
    /// - Repo names in declaration order, without `options`, without duplicates.
    ///
    /// Details:
    /// - Also verifies the default-list fallback for unreadable paths.
    fn detect_enabled_repos_parses_sections() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let conf = dir.path().join("pacman.conf");
        std::fs::write(
            &conf,
            "# comment\n[options]\nHoldPkg = pacman\n\n[core]\nInclude = /nonexistent/mirrorlist\n[extra]\n[multilib]\n[chaotic-aur]\n[core]\n",
        )
        .expect("write conf");

        let repos = detect_enabled_repos_from(&conf);
        assert_eq!(repos, ["core", "extra", "multilib", "chaotic-aur"]);

        let missing = detect_enabled_repos_from(std::path::Path::new("/nonexistent/pacman.conf"));
        assert_eq!(missing, DEFAULT_REPOS.map(String::from));
    }

    /// What: Collect `(repo, name, version)` triples from an index for exact comparisons.
    ///
    /// Inputs:
    /// - `index`: Index produced by a fetch function.
    ///
    /// Output:
    /// - Triples in index order.
    ///
    /// Details:
    /// - Also asserts that `-Sl` never fills `arch` or `description`.
    #[cfg(unix)]
    fn triples(index: &OfficialIndex) -> Vec<(String, String, String)> {
        index
            .pkgs
            .iter()
            .map(|p| {
                assert_eq!(p.arch, "", "-Sl output has no arch column");
                assert_eq!(p.description, "", "-Sl output has no description column");
                (p.repo.clone(), p.name.clone(), p.version.clone())
            })
            .collect()
    }

    /// What: Argument lists of every fake `pacman` call with standalone `--` removed.
    ///
    /// Inputs:
    /// - `tools`: Fake tool directory.
    ///
    /// Output:
    /// - One argument list per call, in call order.
    ///
    /// Details:
    /// - Filtering `--` keeps these assertions valid when call sites add it.
    #[cfg(unix)]
    fn pacman_calls(tools: &crate::test_support::FakeTools) -> Vec<Vec<String>> {
        tools
            .invocations("pacman")
            .into_iter()
            .map(|args| args.into_iter().filter(|a| a != "--").collect())
            .collect()
    }

    /// What: Owned argument lists for comparisons with [`pacman_calls`].
    ///
    /// Inputs:
    /// - `calls`: Borrowed argument lists.
    ///
    /// Output:
    /// - The same lists as owned strings.
    ///
    /// Details:
    /// - None.
    #[cfg(unix)]
    fn owned_calls(calls: &[&[&str]]) -> Vec<Vec<String>> {
        calls
            .iter()
            .map(|args| args.iter().map(|a| (*a).to_string()).collect())
            .collect()
    }

    /// What: Install a fake `pacman` answering `-Sl` for the three default repositories.
    ///
    /// Inputs:
    /// - `tools`: Fake tool directory.
    ///
    /// Output:
    /// - None (writes the fake executable).
    ///
    /// Details:
    /// - One package per repository; any other call fails with status 1.
    #[cfg(unix)]
    fn default_repos_fake(tools: &crate::test_support::FakeTools) {
        use crate::test_support::FakeReply;
        tools.canned(
            "pacman",
            &[
                ("-Sl core", FakeReply::ok("core glibc 2.40-1\n")),
                ("-Sl extra", FakeReply::ok("extra vim 9.1-1 [installed]\n")),
                (
                    "-Sl multilib",
                    FakeReply::ok("multilib lib32-glibc 2.40-1\n"),
                ),
            ],
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
    }

    #[cfg(unix)]
    #[test]
    /// What: Verify `fetch_via_pacman` parses documented `pacman -Sl` lines from a fake pacman.
    ///
    /// Inputs:
    /// - Fake `-Sl core`/`-Sl extra` output with installed markers, a blank line,
    ///   name-only lines and a line from a foreign repository.
    ///
    /// Output:
    /// - Exactly the expected `(repo, name, version)` triples, sorted by repo then name.
    ///
    /// Details:
    /// - Expected values follow the documented line format `repo name version [installed]`.
    /// - The legacy order (repo, then name) is pinned on purpose; caller order is a later wave.
    fn fetch_via_pacman_parses_sl_lines_with_fake_pacman() {
        use crate::test_support::{FakeReply, FakeTools};
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[
                (
                    "-Sl core",
                    FakeReply::ok(
                        "core glibc 2.40-1\ncore zlib 1:1.3.1-2 [installed]\n\ncore lonely\nextra stray 1-1\ncore onlyname\n",
                    ),
                ),
                (
                    "-Sl extra",
                    FakeReply::ok("extra vim 9.1-1 [installed: 9.0-1]\nextra glibc 2.39-1\n"),
                ),
            ],
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
        let _path = tools.isolate_path();

        let index = fetch_via_pacman(&["extra", "core"]).expect("fake pacman fetch");

        let expected: Vec<(String, String, String)> = [
            ("core", "glibc", "2.40-1"),
            ("core", "lonely", ""),
            ("core", "onlyname", ""),
            ("core", "zlib", "1:1.3.1-2"),
            ("extra", "glibc", "2.39-1"),
            ("extra", "vim", "9.1-1"),
        ]
        .iter()
        .map(|(r, n, v)| ((*r).to_string(), (*n).to_string(), (*v).to_string()))
        .collect();
        assert_eq!(triples(&index), expected);
        assert!(index.get("vim").is_some());
    }

    #[cfg(unix)]
    #[test]
    /// What: Verify duplicate `(repo, name)` lines collapse to one package.
    ///
    /// Inputs:
    /// - Fake `-Sl core` output repeating the same line.
    ///
    /// Output:
    /// - One package.
    ///
    /// Details:
    /// - Pins the documented deduplication by `(repo, name)`.
    fn fetch_via_pacman_dedups_repo_name_pairs() {
        use crate::test_support::{FakeReply, FakeTools};
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[("-Sl core", FakeReply::ok("core a 1-1\ncore a 1-1\n"))],
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
        let _path = tools.isolate_path();

        let index = fetch_via_pacman(&["core"]).expect("fake pacman fetch");

        assert_eq!(index.pkgs.len(), 1, "got {:?}", index.pkgs);
    }

    #[cfg(unix)]
    #[test]
    /// What: Verify an unknown repository fails the whole fetch with pacman's message.
    ///
    /// Inputs:
    /// - Fake pacman knowing only `core`; request `["core", "nope"]`.
    ///
    /// Output:
    /// - `Err(Parse)` naming `pacman -Sl nope failed` and pacman's stderr.
    ///
    /// Details:
    /// - Current documented behavior of `fetch_official_index_for_repos`.
    /// - Asserts both calls happened, so a failure at the first repo cannot pass.
    fn fetch_via_pacman_unknown_repo_fails_whole_fetch() {
        use crate::test_support::{FakeReply, FakeTools};
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[("-Sl core", FakeReply::ok("core glibc 2.40-1\n"))],
            &FakeReply::fail(1, "error: repository \"nope\" was not found.\n"),
        );
        let _path = tools.isolate_path();

        let result = fetch_via_pacman(&["core", "nope"]);

        let Err(ArchToolkitError::Parse(msg)) = result else {
            panic!("expected Parse error, got {result:?}");
        };
        assert!(msg.contains("pacman -Sl nope failed"), "{msg}");
        assert!(msg.contains("was not found"), "{msg}");
        assert_eq!(
            pacman_calls(&tools),
            owned_calls(&[&["-Sl", "core"], &["-Sl", "nope"]])
        );
    }

    #[cfg(unix)]
    #[test]
    /// What: Verify graceful degradation when pacman is not installed.
    ///
    /// Inputs:
    /// - `PATH` containing only an empty directory.
    ///
    /// Output:
    /// - `Err(Parse)` naming the failed `pacman -Sl core` spawn.
    ///
    /// Details:
    /// - Independent of the host: host pacman is invisible under the isolated `PATH`.
    #[allow(deprecated)]
    fn fetch_official_index_without_pacman_returns_parse_error() {
        let tools = crate::test_support::FakeTools::new();
        let _path = tools.isolate_path();

        let result = fetch_official_index();

        let Err(ArchToolkitError::Parse(msg)) = result else {
            panic!("expected Parse error, got {result:?}");
        };
        assert!(msg.contains("Failed to execute pacman -Sl core"), "{msg}");
    }

    #[cfg(unix)]
    #[test]
    /// What: Verify `fetch_official_index` queries core, extra and multilib in that order.
    ///
    /// Inputs:
    /// - Fake pacman answering the three default repositories.
    ///
    /// Output:
    /// - Three `-Sl` calls in order and one package per repository.
    ///
    /// Details:
    /// - `--` is filtered from the recorded calls, so the test survives a later `--` fix.
    #[allow(deprecated)]
    fn fetch_official_index_queries_default_repos_in_order() {
        let tools = crate::test_support::FakeTools::new();
        default_repos_fake(&tools);
        let _path = tools.isolate_path();

        let index = fetch_official_index().expect("fake pacman fetch");

        assert_eq!(index.pkgs.len(), 3, "got {:?}", index.pkgs);
        assert_eq!(
            pacman_calls(&tools),
            owned_calls(&[&["-Sl", "core"], &["-Sl", "extra"], &["-Sl", "multilib"]])
        );
    }

    #[cfg(all(unix, feature = "index"))]
    #[tokio::test]
    /// What: Verify `fetch_official_index_async` uses pacman and never reaches the API fallback.
    ///
    /// Inputs:
    /// - Fake pacman answering the three default repositories.
    ///
    /// Output:
    /// - `Ok` with the three fake packages after exactly three pacman calls.
    ///
    /// Details:
    /// - Because pacman succeeds, the network fallback is not reached.
    #[allow(deprecated)]
    async fn fetch_official_index_async_prefers_pacman_without_network() {
        let tools = crate::test_support::FakeTools::new();
        default_repos_fake(&tools);
        let _path = tools.isolate_path();

        let index = fetch_official_index_async()
            .await
            .expect("fake pacman fetch");

        assert_eq!(index.pkgs.len(), 3, "got {:?}", index.pkgs);
        assert_eq!(tools.invocation_count("pacman"), 3);
    }

    /// What: `(repo, name)` pairs of an index in index order.
    ///
    /// Inputs:
    /// - `index`: Index to inspect.
    ///
    /// Output:
    /// - Owned pairs.
    ///
    /// Details:
    /// - Test helper for order assertions.
    #[cfg(unix)]
    fn repo_names(index: &OfficialIndex) -> Vec<(String, String)> {
        index
            .pkgs
            .iter()
            .map(|p| (p.repo.clone(), p.name.clone()))
            .collect()
    }

    /// What: Owned `(repo, name)` pairs for comparisons with [`repo_names`].
    ///
    /// Inputs:
    /// - `pairs`: Borrowed pairs.
    ///
    /// Output:
    /// - Owned pairs.
    ///
    /// Details:
    /// - Test helper.
    #[cfg(unix)]
    fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(r, n)| ((*r).to_string(), (*n).to_string()))
            .collect()
    }

    /// What: Fake pacman knowing `core` and `extra`; every other `-Sl` is an unknown repo.
    ///
    /// Inputs:
    /// - `tools`: Fake tool directory.
    /// - `unknown`: Repository name used in the fallback "not found" message.
    ///
    /// Output:
    /// - None (writes the fake executable).
    ///
    /// Details:
    /// - The fallback text matches pacman 7.1.0 with `LC_ALL=C`.
    #[cfg(unix)]
    fn core_extra_fake(tools: &crate::test_support::FakeTools, unknown: &str) {
        use crate::test_support::FakeReply;
        tools.canned(
            "pacman",
            &[
                ("-Sl core", FakeReply::ok("core glibc 2.40-1\n")),
                ("-Sl extra", FakeReply::ok("extra vim 9.1-1 [installed]\n")),
            ],
            &FakeReply::fail(
                1,
                &format!("error: repository \"{unknown}\" was not found.\n"),
            ),
        );
    }

    #[cfg(unix)]
    #[test]
    #[allow(deprecated)]
    /// What: An unknown repository is reported while the others are fetched (SON-02).
    ///
    /// Inputs:
    /// - Repos `["core", "extra", "notyetapplied"]`; pacman rejects the third.
    ///
    /// Output:
    /// - `Ok` with core and extra packages and one `UnknownRepository` failure.
    ///
    /// Details:
    /// - Legacy pin: the deprecated `fetch_official_index_for_repos` still fails entirely.
    fn fetch_with_reports_unknown_repo_and_keeps_others() {
        let tools = crate::test_support::FakeTools::new();
        core_extra_fake(&tools, "notyetapplied");
        let _path = tools.isolate_path();

        let report = fetch_official_index_with(
            &["core", "extra", "notyetapplied"],
            &IndexFetchOptions::new(),
        )
        .expect("lenient fetch");

        assert_eq!(
            repo_names(&report.index),
            pairs(&[("core", "glibc"), ("extra", "vim")])
        );
        assert_eq!(report.fetched_repos, ["core", "extra"]);
        assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
        let failure = &report.failures[0];
        assert_eq!(failure.repo, "notyetapplied");
        assert_eq!(failure.kind, RepoFailureKind::UnknownRepository);
        assert_eq!(failure.status, Some(1));
        assert!(failure.stderr.contains("was not found"), "{failure:?}");
        assert!(!report.is_complete());

        let legacy = fetch_official_index_for_repos(&["core", "extra", "notyetapplied"]);
        assert!(
            matches!(legacy, Err(ArchToolkitError::Parse(_))),
            "{legacy:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[allow(deprecated)]
    /// What: Caller repository order is kept and duplicate names resolve first-wins (SON-03).
    ///
    /// Inputs:
    /// - Repos `["zzz-first", "endeavouros", "extra"]` where `dracut` and `aaa` exist twice.
    ///
    /// Output:
    /// - Packages in caller order; `dracut` resolves to `endeavouros`, `aaa` to `zzz-first`.
    ///
    /// Details:
    /// - Reference: pacman.conf(5) "repositories are searched in the order listed"; on the
    ///   host `pacman -Si dracut` lists endeavouros first. Legacy pin: alphabetical, last-wins.
    fn fetch_with_keeps_caller_order_and_first_wins() {
        use crate::test_support::{FakeReply, FakeTools};
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[
                (
                    "-Sl endeavouros",
                    FakeReply::ok("endeavouros dracut 113_eos-1 [installed]\n"),
                ),
                (
                    "-Sl extra",
                    FakeReply::ok("extra dracut 112-1 [installed: 113_eos-1]\nextra aaa 1-1\n"),
                ),
                ("-Sl zzz-first", FakeReply::ok("zzz-first aaa 9-9\n")),
            ],
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
        let _path = tools.isolate_path();
        let repos = ["zzz-first", "endeavouros", "extra"];

        let report =
            fetch_official_index_with(&repos, &IndexFetchOptions::new()).expect("fetch with");

        assert_eq!(
            repo_names(&report.index),
            pairs(&[
                ("zzz-first", "aaa"),
                ("endeavouros", "dracut"),
                ("extra", "dracut"),
                ("extra", "aaa"),
            ])
        );
        let dracut = report.index.get("dracut");
        assert_eq!(
            dracut.map(|p| (p.repo.as_str(), p.version.as_str())),
            Some(("endeavouros", "113_eos-1"))
        );
        let aaa = report.index.get("aaa");
        assert_eq!(
            aaa.map(|p| (p.repo.as_str(), p.version.as_str())),
            Some(("zzz-first", "9-9"))
        );

        let legacy = fetch_official_index_for_repos(&repos).expect("legacy fetch");
        assert_eq!(
            repo_names(&legacy),
            pairs(&[
                ("endeavouros", "dracut"),
                ("extra", "aaa"),
                ("extra", "dracut"),
                ("zzz-first", "aaa"),
            ])
        );
        assert_eq!(legacy.get("dracut").map(|p| p.repo.as_str()), Some("extra"));
    }

    #[cfg(unix)]
    #[test]
    /// What: Repeated repositories are queried once and repeated lines keep the first.
    ///
    /// Inputs:
    /// - Repos `["core", "core"]`; `-Sl core` lists `a` twice with different versions.
    ///
    /// Output:
    /// - One package with version `1-1`; one pacman call.
    ///
    /// Details:
    /// - First-seen dedup by `(repo, name)`.
    fn fetch_with_dedups_first_seen() {
        use crate::test_support::{FakeReply, FakeTools};
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[("-Sl core", FakeReply::ok("core a 1-1\ncore a 2-1\n"))],
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
        let _path = tools.isolate_path();

        let report =
            fetch_official_index_with(&["core", "core"], &IndexFetchOptions::new()).expect("fetch");

        assert_eq!(report.index.pkgs.len(), 1, "{:?}", report.index.pkgs);
        assert_eq!(report.index.pkgs[0].version, "1-1");
        assert_eq!(report.fetched_repos, ["core"]);
        assert_eq!(tools.invocation_count("pacman"), 1);
    }

    #[cfg(unix)]
    #[test]
    /// What: Overlapped listings are reported in the caller's order, whichever finishes first.
    ///
    /// Inputs:
    /// - Six repositories (more than one parallel group): the first answers last, the third is
    ///   unknown, the fifth looks like an option.
    ///
    /// Output:
    /// - Packages, listed repositories and failures in caller order; five pacman calls.
    ///
    /// Details:
    /// - A failing repository must not lose the ones listed next to it.
    fn fetch_with_overlapped_listings_keep_order() {
        let tools = crate::test_support::FakeTools::new();
        tools.script(
            "pacman",
            r#"case "$3" in
r1) /usr/bin/sleep 0.2 ;;
r3) echo 'error: repository "r3" was not found.' >&2; exit 1 ;;
esac
echo "$3 pkg-$3 1-1""#,
        );
        let _path = tools.isolate_path();

        let report = fetch_official_index_with(
            &["r1", "r2", "r3", "r4", "-r5", "r6"],
            &IndexFetchOptions::new(),
        )
        .expect("lenient fetch");

        assert_eq!(
            repo_names(&report.index),
            pairs(&[
                ("r1", "pkg-r1"),
                ("r2", "pkg-r2"),
                ("r4", "pkg-r4"),
                ("r6", "pkg-r6"),
            ])
        );
        assert_eq!(report.fetched_repos, ["r1", "r2", "r4", "r6"]);
        let failures: Vec<_> = report
            .failures
            .iter()
            .map(|failure| (failure.repo.as_str(), failure.kind))
            .collect();
        assert_eq!(
            failures,
            [
                ("r3", RepoFailureKind::UnknownRepository),
                ("-r5", RepoFailureKind::InvalidName),
            ]
        );
        assert_eq!(tools.invocation_count("pacman"), 5);
    }

    #[cfg(unix)]
    #[test]
    /// What: Strict mode stops at the first failing repository.
    ///
    /// Inputs:
    /// - Repos `["core", "notyetapplied", "extra"]` with `strict(true)`.
    ///
    /// Output:
    /// - `Err(RepositoryFailed)` for `notyetapplied`; `extra` is never queried.
    ///
    /// Details:
    /// - The raw invocations also show `--` before each repository.
    fn fetch_with_strict_stops_at_first_failure() {
        let tools = crate::test_support::FakeTools::new();
        core_extra_fake(&tools, "notyetapplied");
        let _path = tools.isolate_path();

        let result = fetch_official_index_with(
            &["core", "notyetapplied", "extra"],
            &IndexFetchOptions::new().strict(true),
        );

        let Err(IndexError::RepositoryFailed { failure, .. }) = result else {
            panic!("expected RepositoryFailed, got {result:?}");
        };
        assert_eq!(failure.repo, "notyetapplied");
        assert_eq!(failure.kind, RepoFailureKind::UnknownRepository);
        assert_eq!(
            tools.invocations("pacman"),
            owned_calls(&[&["-Sl", "--", "core"], &["-Sl", "--", "notyetapplied"]])
        );
    }

    #[cfg(unix)]
    #[test]
    /// What: Strict mode does not even read repository names behind the first failure.
    ///
    /// Inputs:
    /// - An option-like name, then one that panics when it is read.
    ///
    /// Output:
    /// - `RepositoryFailed`.
    ///
    /// Details:
    /// - `repos` takes any `AsRef<str>`, which may run caller code.
    fn strict_mode_reads_names_lazily() {
        struct Name(Option<&'static str>);
        impl AsRef<str> for Name {
            fn as_ref(&self) -> &str {
                self.0.expect("read after the first failure")
            }
        }
        let result = fetch_official_index_with(
            &[Name(Some("--bad")), Name(None)],
            &IndexFetchOptions::new().strict(true),
        );
        assert!(matches!(result, Err(IndexError::RepositoryFailed { .. })));
    }

    #[test]
    /// What: When every repository fails, the fetch is an error, never an empty success.
    ///
    /// Inputs:
    /// - Repos `["nope1", "nope2"]`, both unknown.
    ///
    /// Output:
    /// - `Err(AllRepositoriesFailed)` with two failures.
    ///
    /// Details:
    /// - Lenient mode.
    fn fetch_with_all_failed_is_err() {
        let tools = crate::test_support::FakeTools::new();
        core_extra_fake(&tools, "nope");
        let _path = tools.isolate_path();

        let result = fetch_official_index_with(&["nope1", "nope2"], &IndexFetchOptions::new());

        let Err(IndexError::AllRepositoriesFailed { failures, .. }) = result else {
            panic!("expected AllRepositoriesFailed, got {result:?}");
        };
        assert_eq!(failures.len(), 2, "{failures:?}");
    }

    #[cfg(unix)]
    #[test]
    /// What: An empty repository list is rejected without running pacman.
    ///
    /// Inputs:
    /// - `&[]`.
    ///
    /// Output:
    /// - `Err(NoRepositories)` and zero pacman calls.
    ///
    /// Details:
    /// - None.
    fn fetch_with_empty_list_is_err() {
        let tools = crate::test_support::FakeTools::new();
        core_extra_fake(&tools, "x");
        let _path = tools.isolate_path();

        let result = fetch_official_index_with(&[] as &[&str], &IndexFetchOptions::new());

        assert!(
            matches!(result, Err(IndexError::NoRepositories)),
            "{result:?}"
        );
        assert_eq!(tools.invocation_count("pacman"), 0);
    }

    #[cfg(unix)]
    #[test]
    /// What: A missing pacman gives `ToolMissing`, which converts to `Parse` mentioning pacman.
    ///
    /// Inputs:
    /// - Isolated empty `PATH`.
    ///
    /// Output:
    /// - `Err(ToolMissing { tool: "pacman" })`.
    ///
    /// Details:
    /// - Graceful degradation without pacman.
    fn fetch_with_without_pacman_is_tool_missing() {
        let tools = crate::test_support::FakeTools::new();
        let _path = tools.isolate_path();

        let result = fetch_official_index_with(&["core"], &IndexFetchOptions::new());

        let Err(error) = result else {
            panic!("expected an error, got {result:?}");
        };
        assert!(
            matches!(&error, IndexError::ToolMissing { tool, .. } if tool == "pacman"),
            "{error:?}"
        );
        let converted = ArchToolkitError::from(error);
        assert!(
            matches!(&converted, ArchToolkitError::Parse(m) if m.contains("pacman")),
            "{converted:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    /// What: An option-like repository name is reported and pacman is not run for it (SON-08).
    ///
    /// Inputs:
    /// - Repos `["--help", "core"]`.
    ///
    /// Output:
    /// - One `InvalidName` failure with no status; the only call is `-Sl -- core`.
    ///
    /// Details:
    /// - Keeps wave 1's `--` and early-return guard.
    fn fetch_with_option_like_repo_is_reported_not_run() {
        let tools = crate::test_support::FakeTools::new();
        core_extra_fake(&tools, "x");
        let _path = tools.isolate_path();

        let report = fetch_official_index_with(&["--help", "core"], &IndexFetchOptions::new())
            .expect("core still fetched");

        assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
        assert_eq!(report.failures[0].repo, "--help");
        assert_eq!(report.failures[0].kind, RepoFailureKind::InvalidName);
        assert_eq!(report.failures[0].status, None);
        assert_eq!(report.failures[0].stderr, "");
        assert_eq!(
            tools.invocations("pacman"),
            owned_calls(&[&["-Sl", "--", "core"]])
        );
    }

    #[cfg(unix)]
    #[test]
    /// What: A rejection with a different message is classified `CommandFailed`.
    ///
    /// Inputs:
    /// - pacman fails `-Sl` for `broken` with `error: failed to prepare transaction`.
    ///
    /// Output:
    /// - One `CommandFailed` failure.
    ///
    /// Details:
    /// - Also checks a "not found" line for a different repository is not `UnknownRepository`.
    fn fetch_with_command_failure_kind() {
        use crate::test_support::{FakeReply, FakeTools};
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[("-Sl core", FakeReply::ok("core glibc 2.40-1\n"))],
            &FakeReply::fail(1, "error: failed to prepare transaction\n"),
        );
        let _path = tools.isolate_path();

        let report =
            fetch_official_index_with(&["core", "broken"], &IndexFetchOptions::new()).expect("ok");

        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].kind, RepoFailureKind::CommandFailed);
        assert_eq!(
            classify_sl_failure("a", "error: repository \"b\" was not found.\n"),
            RepoFailureKind::CommandFailed
        );
    }
    /// archweb fallback tests (SON-12) against a loopback wiremock server.
    #[cfg(feature = "aur")]
    mod archweb_tests {
        use super::super::fetch_via_api_from;
        use crate::error::ArchToolkitError;
        use crate::types::index::OfficialIndex;
        use wiremock::matchers::{method, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        /// What: One valid archweb page (fixture B) with the given page count and package.
        ///
        /// Inputs:
        /// - `num_pages`: Reported page count.
        /// - `page`: Page number.
        /// - `pkgname`: Package name.
        ///
        /// Output:
        /// - JSON body in the archweb search format.
        ///
        /// Details:
        /// - `repo` is lowercase as archweb returns it.
        fn page_body(num_pages: u64, page: u64, pkgname: &str) -> serde_json::Value {
            serde_json::json!({
                "version": 2, "limit": 250, "valid": true, "num_pages": num_pages, "page": page,
                "results": [{
                    "pkgname": pkgname, "pkgbase": pkgname, "repo": "core", "arch": "x86_64",
                    "pkgver": "7.1.0", "pkgrel": "1", "epoch": 0,
                    "pkgdesc": "A library-based package manager with dependency support"
                }]
            })
        }

        /// What: Run the fallback against the mock server for `Core`/`x86_64`.
        ///
        /// Inputs:
        /// - `server`: Mock server.
        ///
        /// Output:
        /// - Fetch result.
        ///
        /// Details:
        /// - None.
        async fn fetch(server: &MockServer) -> crate::error::Result<OfficialIndex> {
            fetch_via_api_from(
                &reqwest::Client::new(),
                &format!("{}/packages/search/json/", server.uri()),
                &[("core", "Core")],
                &["x86_64"],
            )
            .await
        }

        /// What: T-SON12-1, the repository filter is sent capitalized.
        ///
        /// Inputs:
        /// - Mock matching `repo=Core`, `arch=x86_64`, `limit=250`, `page=1`.
        ///
        /// Output:
        /// - One package `core/pacman 7.1.0-1`.
        ///
        /// Details:
        /// - 0.3.0 sent `repo=core`, which archweb rejects.
        #[tokio::test]
        async fn api_queries_capitalized_repo() {
            let _limiter = crate::client::LimiterReset::new();
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(query_param("repo", "Core"))
                .and(query_param("arch", "x86_64"))
                .and(query_param("limit", "250"))
                .and(query_param("page", "1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(page_body(1, 1, "pacman")))
                .expect(1)
                .mount(&server)
                .await;
            let index = fetch(&server).await.expect("fetch");
            let summary: Vec<(String, String, String)> = index
                .pkgs
                .iter()
                .map(|p| (p.repo.clone(), p.name.clone(), p.version.clone()))
                .collect();
            assert_eq!(
                summary,
                [(
                    "core".to_string(),
                    "pacman".to_string(),
                    "7.1.0-1".to_string()
                )]
            );
        }

        /// What: T-SON12-2, `valid: false` is an error naming the filter and URL.
        ///
        /// Inputs:
        /// - Fixture A `{"valid": false, "results": []}` (observed live for `repo=core`).
        ///
        /// Output:
        /// - `Err(Parse)` containing `repo=Core` and the server URI.
        ///
        /// Details:
        /// - 0.3.0 returned `Ok` with no packages.
        #[tokio::test]
        async fn api_valid_false_is_err() {
            let _limiter = crate::client::LimiterReset::new();
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"valid": false, "results": []})),
                )
                .mount(&server)
                .await;
            match fetch(&server).await {
                Err(ArchToolkitError::Parse(message)) => {
                    assert!(message.contains("repo=Core"), "{message}");
                    assert!(message.contains(&server.uri()), "{message}");
                }
                other => panic!("expected Parse error, got {other:?}"),
            }
        }

        /// What: T-SON12-3, an absurd page count is refused before page 2.
        ///
        /// Inputs:
        /// - Page 1 reporting `num_pages: 1000000`.
        ///
        /// Output:
        /// - `Err` mentioning `1000000` and `200`; exactly one request.
        ///
        /// Details:
        /// - None.
        #[tokio::test]
        async fn api_caps_num_pages() {
            let _limiter = crate::client::LimiterReset::new();
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(page_body(1_000_000, 1, "pacman")),
                )
                .expect(1)
                .mount(&server)
                .await;
            let error = fetch(&server).await.expect_err("page cap");
            let message = error.to_string();
            assert!(
                message.contains("1000000") && message.contains("200"),
                "{message}"
            );
        }

        /// What: T-SON12-4, an oversized page body is refused.
        ///
        /// Inputs:
        /// - A body one byte above 8 MiB.
        ///
        /// Output:
        /// - `Err(InputTooLong)`.
        ///
        /// Details:
        /// - Bounded by `read_bounded_response_text`.
        #[tokio::test]
        async fn api_rejects_oversized_body() {
            let _limiter = crate::client::LimiterReset::new();
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_bytes(vec![b' '; 8 * 1024 * 1024 + 1]),
                )
                .mount(&server)
                .await;
            let result = fetch(&server).await;
            assert!(
                matches!(result, Err(ArchToolkitError::InputTooLong { .. })),
                "{result:?}"
            );
        }

        /// What: T-SON12-5, all pages are fetched.
        ///
        /// Inputs:
        /// - Two pages (`num_pages: 2`) with one package each.
        ///
        /// Output:
        /// - Both packages.
        ///
        /// Details:
        /// - None.
        #[tokio::test]
        async fn api_paginates() {
            let _limiter = crate::client::LimiterReset::new();
            let server = MockServer::start().await;
            for (page, name) in [(1, "pacman"), (2, "zstd")] {
                Mock::given(method("GET"))
                    .and(query_param("page", page.to_string()))
                    .respond_with(
                        ResponseTemplate::new(200).set_body_json(page_body(2, page, name)),
                    )
                    .expect(1)
                    .mount(&server)
                    .await;
            }
            let index = fetch(&server).await.expect("fetch");
            let names: Vec<&str> = index.pkgs.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(names, ["pacman", "zstd"]);
        }
    }
}
