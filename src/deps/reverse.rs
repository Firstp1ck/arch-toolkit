//! Reverse dependency analysis for removal preflight checks.
//!
//! This module provides functionality to analyze reverse dependencies, finding all packages
//! that depend on packages being removed. It uses breadth-first search (BFS) traversal
//! with `pacman -Qi` queries to build a complete dependency graph.

use crate::cli_operands::is_option_like;
use crate::deps::package_info::unknown_names;
use crate::deps::query::get_installed_packages;
use crate::deps::sync_list::{SyncList, SyncOrigin};
use crate::error::{ArchToolkitError, Result};
use crate::process::{HELPER_TOOL_TIMEOUT, Overlapped, ToolCommand, overlap};
use crate::types::dependency::{
    Dependency, DependencySource, DependencyStatus, PackageRef, ReverseDependencyReport,
    ReverseDependencySummary,
};
use std::collections::{BTreeMap, HashMap, HashSet, hash_map::Entry};
use std::rc::Rc;

/// `pacman -Qi` calls with named packages an analysis makes before it loads one full
/// `pacman -Qi` snapshot. One call costs about 20 ms, the full snapshot 0.4-0.6 s, so small
/// analyses (removing a leaf package) stay fast and large ones pay for one snapshot (OPEN-1).
const SNAPSHOT_AFTER_CALLS: usize = 8;

/// Names looked up before the snapshot is loaded. A batch costs about 0.15 ms per
/// name on top of the call, so 400 names take a fifth of the snapshot's time.
const SNAPSHOT_AFTER_NAMES: usize = 400;

/// Reverse dependency analyzer for removal operations.
///
/// This struct provides the main entry point for analyzing reverse dependencies
/// for packages being removed. It performs BFS traversal to find all packages
/// that depend on the removal targets.
pub struct ReverseDependencyAnalyzer;

impl ReverseDependencyAnalyzer {
    /// What: Create a new reverse dependency analyzer.
    ///
    /// Inputs:
    /// - (none)
    ///
    /// Output:
    /// - Returns a new `ReverseDependencyAnalyzer` instance.
    ///
    /// Details:
    /// - Creates an analyzer with default configuration.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use arch_toolkit::deps::ReverseDependencyAnalyzer;
    ///
    /// let analyzer = ReverseDependencyAnalyzer::new();
    /// ```
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// What: Analyze reverse dependencies for packages being removed.
    ///
    /// Inputs:
    /// - `packages`: A slice of `PackageRef` instances for packages being removed.
    ///
    /// Output:
    /// - Returns a `Result` containing `ReverseDependencyReport` on success, or an `ArchToolkitError` on failure.
    ///
    /// Details:
    /// - Performs breadth-first search (BFS) traversal using `pacman -Qi` metadata. The first
    ///   8 calls ask for one package or one level each; a larger walk then loads one full
    ///   `pacman -Qi` snapshot (per-package queries again if that fails).
    /// - Each dependent's `source` comes from one `pacman -Sl`: `Official { repo }` for a
    ///   package in a sync database (`is_core` for `core`), `Local` for a foreign package or
    ///   when pacman cannot list the sync databases.
    /// - Aggregates per-root relationships to track direct vs transitive dependents.
    /// - Only analyzes installed packages: a root or dependent for which `pacman -Qi` reports
    ///   `error: package '<name>' was not found` is skipped. Any other `pacman -Qi` failure,
    ///   including pacman being unavailable, makes the analysis return `Err`.
    /// - Returns empty report if no packages provided or all packages are uninstalled.
    ///
    /// # Errors
    ///
    /// Returns `ArchToolkitError::Parse` when `pacman -Qi` cannot be run or fails for a reason
    /// other than the package not being installed. Packages that are not installed are skipped.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use arch_toolkit::deps::ReverseDependencyAnalyzer;
    /// use arch_toolkit::{PackageRef, PackageSource};
    ///
    /// let analyzer = ReverseDependencyAnalyzer::new();
    /// let packages = vec![
    ///     PackageRef {
    ///         name: "qt5-base".into(),
    ///         version: "5.15.10".into(),
    ///         source: PackageSource::Official {
    ///             repo: "extra".into(),
    ///             arch: "x86_64".into(),
    ///         },
    ///     },
    /// ];
    ///
    /// let report = analyzer.analyze(&packages)?;
    /// println!("{} packages would be affected", report.dependents.len());
    /// # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
    /// ```
    pub fn analyze(&self, packages: &[PackageRef]) -> Result<ReverseDependencyReport> {
        tracing::info!(
            "Starting reverse dependency resolution for {} target(s)",
            packages.len()
        );

        if packages.is_empty() {
            return Ok(ReverseDependencyReport::default());
        }

        let mut state = ReverseResolverState::new(packages);

        let sync_list = std::thread::scope(|scope| {
            let mut sync_list = None;
            for target in packages {
                let root = target.name.trim();
                if root.is_empty() {
                    continue;
                }
                // The report needs the repositories as soon as there is one dependent.
                walk_root(&mut state, root, || {
                    sync_list.get_or_insert_with(|| overlap(scope, SyncList::load));
                })?;
            }
            Ok::<_, ArchToolkitError>(sync_list.and_then(Overlapped::join))
        })?;
        let ReverseResolverState { aggregated, .. } = state;
        let sync_repos = sync_list.map(|list| {
            let names: HashSet<&str> = aggregated
                .iter()
                .flat_map(|(name, entry)| [name.as_str(), entry.info.name.as_str()])
                .collect();
            list.origins(&names)
                .into_iter()
                .map(|(name, SyncOrigin { repo, .. })| (name.to_string(), repo))
                .collect::<HashMap<String, String>>()
        });

        let mut summary_map: HashMap<String, ReverseDependencySummary> = HashMap::new();
        for entry in aggregated.values() {
            for (root, relation) in &entry.per_root {
                let summary =
                    summary_map
                        .entry(root.clone())
                        .or_insert_with(|| ReverseDependencySummary {
                            package: root.clone(),
                            ..Default::default()
                        });

                if relation.parents.contains(root) || relation.min_depth() == 1 {
                    summary.direct_dependents += 1;
                } else {
                    summary.transitive_dependents += 1;
                }
                summary.total_dependents =
                    summary.direct_dependents + summary.transitive_dependents;
            }
        }

        for target in packages {
            summary_map
                .entry(target.name.clone())
                .or_insert_with(|| ReverseDependencySummary {
                    package: target.name.clone(),
                    ..Default::default()
                });
        }

        let mut summaries: Vec<ReverseDependencySummary> = summary_map.into_values().collect();
        summaries.sort_by(|a, b| a.package.cmp(&b.package));

        let mut dependencies: Vec<Dependency> = aggregated
            .into_iter()
            .map(|(name, entry)| convert_entry(name, entry, sync_repos.as_ref()))
            .collect();
        dependencies.sort_by(|a, b| a.name.cmp(&b.name));

        tracing::info!(
            "Reverse dependency resolution complete ({} impacted packages)",
            dependencies.len()
        );

        Ok(ReverseDependencyReport {
            dependents: dependencies,
            summaries,
        })
    }
}

impl Default for ReverseDependencyAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

/// What: Breadth-first walk of the installed packages that depend on one removal root.
///
/// Inputs:
/// - `state`: Shared traversal state (cache, aggregation, target names).
/// - `root`: Trimmed, non-empty removal target name.
/// - `on_dependents`: Called before the lookups of every level that has dependents.
///
/// Output:
/// - `Ok(())` after recording every reachable dependent in `state`; `Err` on the first
///   `pacman -Qi` failure that is not "package not found".
///
/// Details:
/// - A root that is not installed is skipped with a warning.
/// - Dependents that are not installed are skipped; they are remembered in `state.missing`.
/// - Works level by level, so that one level's lookups can share a pacman call.
fn walk_root(
    state: &mut ReverseResolverState,
    root: &str,
    mut on_dependents: impl FnMut(),
) -> Result<()> {
    if state.pkg_info(root)?.is_none() {
        tracing::warn!(
            "Skipping reverse dependency walk for {} (not installed)",
            root
        );
        return Ok(());
    }

    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(root.to_string());

    let mut level = vec![root.to_string()];
    let mut depth = 0;
    while !level.is_empty() {
        let mut parents = Vec::with_capacity(level.len());
        for name in level {
            if let Some(info) = state.pkg_info(&name)? {
                parents.push((name, info));
            }
        }
        if parents.iter().any(|(_, info)| !info.required_by.is_empty()) {
            on_dependents();
        }
        state.prefetch(
            parents
                .iter()
                .flat_map(|(_, info)| info.required_by.iter())
                .filter(|name| !name.eq_ignore_ascii_case(root)),
        );

        depth += 1;
        level = Vec::new();
        for (parent, info) in &parents {
            for dependent in info.required_by.iter().filter(|name| !name.is_empty()) {
                state.update_entry(dependent, parent, root, depth)?;

                if visited.insert(dependent.clone()) {
                    level.push(dependent.clone());
                }
            }
        }
    }
    Ok(())
}

/// What: Internal working state used while traversing reverse dependencies.
///
/// Inputs:
/// - Constructed from user-selected removal targets and lazily populated with pacman metadata.
///
/// Output:
/// - Retains cached package information, aggregation maps, and bookkeeping sets during traversal.
///
/// Details:
/// - Encapsulates shared collections so helper methods can mutate state without leaking implementation details.
struct ReverseResolverState {
    /// Aggregated reverse dependency entries by package name.
    aggregated: HashMap<String, AggregatedEntry>,
    /// Cache of package information by package name.
    cache: HashMap<String, Rc<PkgInfo>>,
    /// Set of missing package names.
    missing: HashSet<String>,
    /// Set of target package names for reverse dependency resolution.
    target_names: HashSet<String>,
    /// Names looked up so far, one by one or in a batch.
    lookups: usize,
    /// `pacman -Qi` calls with named packages so far.
    calls: usize,
    /// Full `pacman -Qi` snapshot state.
    snapshot: Snapshot,
}

/// What: State of the full `pacman -Qi` snapshot within one analysis.
///
/// Inputs:
/// - Loaded lazily by `ReverseResolverState::pkg_info`.
///
/// Output:
/// - Answers lookups once loaded.
///
/// Details:
/// - `Failed` is never retried within the analysis; lookups then run per package.
enum Snapshot {
    /// Not requested yet.
    NotLoaded,
    /// Every installed package by name.
    Loaded(HashMap<String, Rc<PkgInfo>>),
    /// Loading failed; use per-package queries.
    Failed,
}

impl ReverseResolverState {
    /// What: Initialize traversal state for the provided removal targets.
    ///
    /// Inputs:
    /// - `targets`: Packages selected for removal.
    ///
    /// Output:
    /// - Returns a state object preloaded with target name bookkeeping.
    ///
    /// Details:
    /// - Prepares aggregation maps and caches so subsequent queries can avoid redundant pacman calls.
    fn new(targets: &[PackageRef]) -> Self {
        let target_names = targets.iter().map(|pkg| pkg.name.clone()).collect();
        Self {
            aggregated: HashMap::new(),
            cache: HashMap::new(),
            missing: HashSet::new(),
            target_names,
            lookups: 0,
            calls: 0,
            snapshot: Snapshot::NotLoaded,
        }
    }

    /// What: Look up the dependents of one level before they are recorded.
    ///
    /// Inputs:
    /// - `names`: Dependents the walk is about to ask for; repeats and known names are fine.
    ///
    /// Output:
    /// - Fills `cache`, `missing` or `snapshot`; names that could not be answered stay unknown.
    ///
    /// Details:
    /// - Does nothing once the snapshot is loaded or has failed.
    /// - Only saves pacman calls: [`Self::pkg_info`] asks again for every unanswered name and
    ///   reports its error.
    fn prefetch<'n>(&mut self, names: impl Iterator<Item = &'n String>) {
        if !matches!(self.snapshot, Snapshot::NotLoaded) {
            return;
        }
        let mut seen = HashSet::new();
        let unknown: Vec<&str> = names
            .map(String::as_str)
            .filter(|name| {
                !name.is_empty()
                    && !is_option_like(name)
                    && !self.cache.contains_key(*name)
                    && !self.missing.contains(*name)
                    && seen.insert(*name)
            })
            .collect();
        if unknown.is_empty() {
            return;
        }
        self.fetch_level(&unknown);
    }

    /// What: Answer one level's lookups with a snapshot or one batched query.
    ///
    /// Inputs:
    /// - `names`: Distinct names that are neither cached nor known to be missing.
    ///
    /// Output:
    /// - Updates `snapshot`, `cache`, `missing`, `lookups` and `calls`.
    ///
    /// Details:
    /// - Loads the snapshot when [`SNAPSHOT_AFTER_CALLS`] calls were made or these names would
    ///   pass [`SNAPSHOT_AFTER_NAMES`]. One process answers a whole level, so all its records
    ///   come from one database state.
    /// - A single name is left to [`Self::pkg_info`].
    fn fetch_level(&mut self, names: &[&str]) {
        if self.calls >= SNAPSHOT_AFTER_CALLS || self.lookups + names.len() > SNAPSHOT_AFTER_NAMES {
            self.load_snapshot();
            return;
        }
        if names.len() < 2 {
            return;
        }
        self.calls += 1;
        let Some((found, missing)) = fetch_pkg_infos(names) else {
            return;
        };
        self.lookups += found.len() + missing.len();
        for info in found {
            self.cache.insert(info.name.clone(), Rc::new(info));
        }
        self.missing.extend(missing);
    }

    /// What: Load the snapshot, once per analysis.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Updates `snapshot`.
    ///
    /// Details:
    /// - None.
    fn load_snapshot(&mut self) {
        self.snapshot = load_snapshot().map_or(Snapshot::Failed, Snapshot::Loaded);
    }

    /// What: Ask pacman or the snapshot for one package.
    ///
    /// Inputs:
    /// - `name`: Package that is neither cached nor known to be missing.
    ///
    /// Output:
    /// - The lookup result, or `Err` when the query failed.
    ///
    /// Details:
    /// - `pacman -Qi rust` answers with its provider `rustup`, the snapshot only knows exact
    ///   names. Since 0.4.0 the ninth and every later lookup reads the snapshot, so a provider's
    ///   record found that late is checked against it. Batches would otherwise change which
    ///   roots count as installed.
    fn look_up(&mut self, name: &str) -> Result<PkgInfoLookup> {
        self.lookups += 1;
        if matches!(self.snapshot, Snapshot::NotLoaded) {
            if self.calls < SNAPSHOT_AFTER_CALLS {
                self.calls += 1;
                let lookup = fetch_pkg_info(name)?;
                let by_provider =
                    matches!(&lookup, PkgInfoLookup::Found(info) if info.name != name);
                if !by_provider || self.lookups <= SNAPSHOT_AFTER_CALLS {
                    return Ok(lookup);
                }
            }
            self.load_snapshot();
        }
        match &self.snapshot {
            Snapshot::Loaded(map) => Ok(map.get(name).map_or(PkgInfoLookup::NotFound, |info| {
                PkgInfoLookup::Found(Rc::clone(info))
            })),
            Snapshot::NotLoaded | Snapshot::Failed => fetch_pkg_info(name),
        }
    }

    /// What: Fetch and cache package information for a given name.
    ///
    /// Inputs:
    /// - `name`: Package whose metadata should be retrieved.
    ///
    /// Output:
    /// - `Ok(Some(info))` when installed, `Ok(None)` when not installed, `Err` when the
    ///   query failed for another reason.
    ///
    /// Details:
    /// - Memoizes hits and "not installed" misses across the traversal.
    /// - The first [`SNAPSHOT_AFTER_CALLS`] calls name their packages; the next one
    ///   loads a full `pacman -Qi` snapshot, which then answers every lookup (a name absent
    ///   from it is not installed). If the snapshot fails, lookups stay per package.
    /// - Failures are not memoized; the caller stops the analysis on the first one.
    fn pkg_info(&mut self, name: &str) -> Result<Option<Rc<PkgInfo>>> {
        if let Some(info) = self.cache.get(name) {
            return Ok(Some(Rc::clone(info)));
        }
        if self.missing.contains(name) {
            return Ok(None);
        }

        match self.look_up(name)? {
            PkgInfoLookup::Found(info) => {
                self.cache.insert(name.to_string(), Rc::clone(&info));
                Ok(Some(info))
            }
            PkgInfoLookup::NotFound => {
                tracing::debug!("pacman -Qi {}: package not installed", name);
                self.missing.insert(name.to_string());
                Ok(None)
            }
        }
    }

    /// What: Update aggregation records to reflect a discovered reverse dependency relationship.
    ///
    /// Inputs:
    /// - `dependent`: Package that depends on the current node.
    /// - `parent`: Immediate package causing the dependency (may be empty).
    /// - `root`: Root removal target currently being explored.
    /// - `depth`: Distance from the root in the traversal.
    ///
    /// Output:
    /// - Mutates internal maps to capture per-root relationships and selection flags.
    /// - Returns `Err` when the dependent's `pacman -Qi` query fails (not "not installed").
    ///
    /// Details:
    /// - Consolidates metadata per dependent package while preserving shortest depth and parent sets per root.
    /// - A dependent that is not installed is skipped.
    fn update_entry(
        &mut self,
        dependent: &str,
        parent: &str,
        root: &str,
        depth: usize,
    ) -> Result<()> {
        if dependent.eq_ignore_ascii_case(root) {
            return Ok(());
        }

        let Some(info) = self.pkg_info(dependent)? else {
            return Ok(());
        };

        let selected = self.target_names.contains(dependent);
        match self.aggregated.entry(dependent.to_owned()) {
            Entry::Occupied(mut entry) => {
                let data = entry.get_mut();
                data.info = info;
                if selected {
                    data.selected_for_removal = true;
                }
                let relation = data
                    .per_root
                    .entry(root.to_string())
                    .or_insert_with(RootRelation::new);
                relation.record(parent, depth);
            }
            Entry::Vacant(slot) => {
                let mut data = AggregatedEntry {
                    info,
                    per_root: HashMap::new(),
                    selected_for_removal: selected,
                };
                data.per_root
                    .entry(root.to_string())
                    .or_insert_with(RootRelation::new)
                    .record(parent, depth);
                slot.insert(data);
            }
        }
        Ok(())
    }
}

/// What: Snapshot of metadata retrieved from pacman's local database for traversal decisions.
///
/// Inputs:
/// - Filled by `fetch_pkg_info`, capturing fields relevant to reverse dependency aggregation.
///
/// Output:
/// - Provides reusable package details to avoid multiple CLI invocations.
///
/// Details:
/// - Stores only the subset of fields necessary for summarising conflicts and dependencies.
#[derive(Clone, Debug)]
struct PkgInfo {
    /// Package name.
    name: String,
    /// Package version.
    #[allow(dead_code)] // Version is fetched but not currently used in convert_entry
    version: String,
    /// Repository name (None for AUR packages).
    repo: Option<String>,
    /// Package groups.
    groups: Vec<String>,
    /// Packages that require this package.
    required_by: Vec<String>,
    /// Whether package was explicitly installed.
    explicit: bool,
}

/// What: Aggregated view of a dependent package across all removal roots.
///
/// Inputs:
/// - Populated incrementally as `update_entry` discovers new relationships.
///
/// Output:
/// - Captures per-root metadata along with selection status for downstream conversion.
///
/// Details:
/// - Maintains deduplicated parent sets for each root to explain conflict chains clearly.
#[derive(Clone, Debug)]
struct AggregatedEntry {
    /// Package information (shared with the lookup cache).
    info: Rc<PkgInfo>,
    /// Relationship information per removal root.
    per_root: HashMap<String, RootRelation>,
    /// Whether this package is selected for removal.
    selected_for_removal: bool,
}

/// What: Relationship summary between a dependent package and a particular removal root.
///
/// Inputs:
/// - Updated as traversal discovers parents contributing to the dependency.
///
/// Output:
/// - Tracks unique parent names and the minimum depth from the root.
///
/// Details:
/// - Used to distinguish direct versus transitive dependents in the final summary.
#[derive(Clone, Debug)]
struct RootRelation {
    /// Set of parent package names that contribute to this dependency.
    parents: HashSet<String>,
    /// Minimum depth from the removal root to this package.
    min_depth: usize,
}

impl RootRelation {
    /// What: Construct an empty relation ready to collect parent metadata.
    ///
    /// Inputs:
    /// - (none): Starts with default depth and empty parent set.
    ///
    /// Output:
    /// - Returns a relation with `usize::MAX` depth and no parents recorded.
    ///
    /// Details:
    /// - The sentinel depth ensures first updates always win when computing minimum distance.
    fn new() -> Self {
        Self {
            parents: HashSet::new(),
            min_depth: usize::MAX,
        }
    }

    /// What: Record a traversal parent contributing to the dependency chain.
    ///
    /// Inputs:
    /// - `parent`: Name of the package one level closer to the root.
    /// - `depth`: Current depth from the root target.
    ///
    /// Output:
    /// - Updates internal parent set and minimum depth as appropriate.
    ///
    /// Details:
    /// - Ignores empty parent identifiers and keeps the shallowest depth observed for summarisation.
    fn record(&mut self, parent: &str, depth: usize) {
        if !parent.is_empty() {
            self.parents.insert(parent.to_string());
        }
        if depth < self.min_depth {
            self.min_depth = depth;
        }
    }

    /// What: Report the closest distance from this dependent to the root target.
    ///
    /// Inputs:
    /// - (none): Uses previously recorded depth values.
    ///
    /// Output:
    /// - Returns the smallest depth stored during traversal.
    ///
    /// Details:
    /// - Allows callers to classify dependencies as direct when the minimum depth is one.
    const fn min_depth(&self) -> usize {
        self.min_depth
    }
}

/// What: Convert an aggregated reverse dependency entry into UI-facing metadata.
///
/// Inputs:
/// - `name`: Canonical dependent package name.
/// - `entry`: Aggregated structure containing metadata and per-root relations.
/// - `sync_repos`: Package name to sync repository (`pacman -Sl`), when available.
///
/// Output:
/// - Returns a `Dependency` tailored for preflight summaries with conflict reasoning.
///
/// Details:
/// - Merges parent sets, sorts presentation fields, and infers system/core flags for display.
/// - With `sync_repos`, a dependent in a sync database is `Official { repo }` (`is_core` for
///   `core`), and one absent from it is foreign (`Local`). Without it, the `Repository`
///   field of `pacman -Qi` is used, which pacman does not print for installed packages.
fn convert_entry(
    name: String,
    entry: AggregatedEntry,
    sync_repos: Option<&HashMap<String, String>>,
) -> Dependency {
    let AggregatedEntry {
        info,
        per_root,
        selected_for_removal,
    } = entry;

    let PkgInfo {
        name: pkg_name,
        version: _,
        repo,
        groups,
        required_by: _,
        explicit,
    } = Rc::unwrap_or_clone(info);

    let mut required_by: Vec<String> = per_root.keys().cloned().collect();
    required_by.sort();

    let mut all_parents: HashSet<String> = HashSet::new();
    for relation in per_root.values() {
        all_parents.extend(relation.parents.iter().cloned());
    }
    let mut depends_on: Vec<String> = all_parents.into_iter().collect();
    depends_on.sort();

    let mut reason_parts: Vec<String> = Vec::new();
    for (root, relation) in &per_root {
        let depth = relation.min_depth();
        let mut parents: Vec<String> = relation.parents.iter().cloned().collect();
        parents.sort();

        if depth <= 1 {
            reason_parts.push(format!("requires {root}"));
        } else {
            let via = if parents.is_empty() {
                "unknown".to_string()
            } else {
                parents.join(", ")
            };
            reason_parts.push(format!("blocks {root} (depth {depth} via {via})"));
        }
    }

    if selected_for_removal {
        reason_parts.push("already selected for removal".to_string());
    }
    if explicit {
        reason_parts.push("explicitly installed".to_string());
    }

    reason_parts.sort();
    let reason = if reason_parts.is_empty() {
        "required by removal targets".to_string()
    } else {
        reason_parts.join("; ")
    };

    let repo = sync_repos.map_or(repo, |map| {
        map.get(&pkg_name).or_else(|| map.get(&name)).cloned()
    });
    let source = match repo.as_deref() {
        Some(repo) if repo.eq_ignore_ascii_case("local") || repo.is_empty() => {
            DependencySource::Local
        }
        Some(repo) => DependencySource::Official {
            repo: repo.to_string(),
        },
        None => DependencySource::Local,
    };

    let is_core = repo
        .as_deref()
        .is_some_and(|r| r.eq_ignore_ascii_case("core"));
    let is_system = groups
        .iter()
        .any(|g| matches!(g.as_str(), "base" | "base-devel"));

    let display_name = if pkg_name.is_empty() { name } else { pkg_name };

    Dependency {
        name: display_name,
        version_req: String::new(), // Reverse deps don't have version requirements
        status: DependencyStatus::Conflict { reason },
        source,
        required_by,
        depends_on,
        is_core,
        is_system,
    }
}

/// What: Outcome of one `pacman -Qi` lookup that did not fail.
///
/// Inputs:
/// - Produced by `fetch_pkg_info`.
///
/// Output:
/// - `Found` with the parsed metadata, or `NotFound` when the package is not installed.
///
/// Details:
/// - Query failures are reported separately as `Err`, so callers can fail closed.
enum PkgInfoLookup {
    /// The package is installed; parsed `pacman -Qi` metadata.
    Found(Rc<PkgInfo>),
    /// The package is not installed (or its name cannot be a package operand).
    NotFound,
}

/// What: Check whether pacman's stderr says this exact package is not installed.
///
/// Inputs:
/// - `stderr`: Captured `pacman -Qi` stderr (`LC_ALL=C`).
/// - `name`: Package name that was queried.
///
/// Output:
/// - `true` when a trimmed line equals `error: package '<name>' was not found`.
///
/// Details:
/// - Text observed from pacman 7.1.0; a not-found line for another name does not count.
fn is_package_not_found(stderr: &str, name: &str) -> bool {
    let expected = format!("error: package '{name}' was not found");
    stderr.lines().any(|line| line.trim() == expected)
}

/// What: Query pacman for detailed information about an installed package.
///
/// Inputs:
/// - `name`: Package name passed to `pacman -Qi`.
///
/// Output:
/// - `Ok(Found)` with a `PkgInfo` snapshot, `Ok(NotFound)` when the package is not
///   installed, or `Err` when pacman cannot run or fails for another reason.
///
/// Details:
/// - Parses key-value fields such as repository, groups, and required-by lists for downstream processing.
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
/// - An option-like name is `NotFound` without running pacman: no package name starts with '-'.
fn fetch_pkg_info(name: &str) -> Result<PkgInfoLookup> {
    if is_option_like(name) {
        tracing::debug!("Skipping pacman -Qi {}: operand starts with '-'", name);
        return Ok(PkgInfoLookup::NotFound);
    }
    tracing::debug!("Running: pacman -Qi {}", name);
    let output = ToolCommand::pacman()
        .args(["-Qi"])
        .operands([name])
        .run()
        .map_err(|e| ArchToolkitError::Parse(format!("pacman -Qi {name} failed: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_package_not_found(&stderr, name) {
            return Ok(PkgInfoLookup::NotFound);
        }
        return Err(ArchToolkitError::Parse(format!(
            "pacman -Qi {name} exited with {:?}: {}",
            output.status, stderr
        )));
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let map = parse_key_value_output(&text);
    Ok(PkgInfoLookup::Found(Rc::new(pkg_info_from_map(&map, name))))
}

/// What: Build a `PkgInfo` from one parsed `pacman -Qi` record.
///
/// Inputs:
/// - `map`: Fields of one record (from `parse_key_value_output`).
/// - `fallback_name`: Name to use when the record has no `Name` field.
///
/// Output:
/// - The extracted `PkgInfo`.
///
/// Details:
/// - Shared by the per-package query and the full snapshot.
fn pkg_info_from_map(map: &BTreeMap<String, String>, fallback_name: &str) -> PkgInfo {
    let install_reason = map
        .get("Install Reason")
        .cloned()
        .unwrap_or_default()
        .to_lowercase();
    PkgInfo {
        name: map
            .get("Name")
            .cloned()
            .unwrap_or_else(|| fallback_name.to_string()),
        version: map.get("Version").cloned().unwrap_or_default(),
        repo: map.get("Repository").cloned(),
        groups: split_ws_or_none(map.get("Groups")),
        required_by: split_ws_or_none(map.get("Required By")),
        explicit: install_reason.contains("explicit"),
    }
}

/// What: Split full `pacman -Qi` output into package records.
///
/// Inputs:
/// - `text`: Output of `pacman -Qi` without operands (`LC_ALL=C`).
///
/// Output:
/// - One `PkgInfo` per record that has a `Name` field, in output order.
///
/// Details:
/// - pacman separates records with a blank line. Records without `Name` are skipped.
fn parse_pkg_info_records(text: &str) -> Vec<PkgInfo> {
    let mut records = Vec::new();
    let mut current = String::new();
    for line in text.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            if !current.is_empty() {
                let map = parse_key_value_output(&current);
                if map.contains_key("Name") {
                    records.push(pkg_info_from_map(&map, ""));
                }
                current.clear();
            }
        } else {
            current.push_str(line);
            current.push('\n');
        }
    }
    records
}

/// What: Query several installed packages with one `pacman -Qi`.
///
/// Inputs:
/// - `names`: Distinct names, none starting with `-`.
///
/// Output:
/// - Records of the asked names and the names that are not installed, or `None` when pacman
///   failed in any other way.
///
/// Details:
/// - A provider's record (`pacman -Qi rust` prints `rustup`) belongs to no asked name and is
///   dropped, so that name is in neither list.
fn fetch_pkg_infos(names: &[&str]) -> Option<(Vec<PkgInfo>, Vec<String>)> {
    tracing::debug!("Running: pacman -Qi ({} packages)", names.len());
    let output = ToolCommand::pacman()
        .args(["-Qi"])
        .operands(names)
        .run()
        .ok()?;
    let missing = if output.status.success() {
        HashSet::new()
    } else {
        unknown_names(&output, names)?
    };
    let asked: HashSet<&str> = names.iter().copied().collect();
    let mut found = parse_pkg_info_records(&String::from_utf8_lossy(&output.stdout));
    found.retain(|info| asked.contains(info.name.as_str()));
    Some((
        found,
        missing.into_iter().map(ToString::to_string).collect(),
    ))
}

/// What: Load every installed package for the rest of the analysis.
///
/// Inputs:
/// - None.
///
/// Output:
/// - `Some(map)` by package name, or `None` when pacman failed, timed out or was missing.
///
/// Details:
/// - One process, so that all records and their `Required By` come from one database state.
/// - Uses the helper deadline (30 s) because the output covers the whole local database.
/// - Failure is logged at `warn!`; the caller falls back to per-package queries.
fn load_snapshot() -> Option<HashMap<String, Rc<PkgInfo>>> {
    tracing::debug!("Running: pacman -Qi (full snapshot)");
    let output = ToolCommand::pacman()
        .args(["-Qi"])
        .timeout(HELPER_TOOL_TIMEOUT)
        .run();
    let failure = match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            let records = parse_pkg_info_records(&text);
            return Some(
                records
                    .into_iter()
                    .map(|info| (info.name.clone(), Rc::new(info)))
                    .collect(),
            );
        }
        Ok(output) => format!(
            "exit {:?}: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(e) => e.to_string(),
    };
    tracing::warn!(
        "full pacman -Qi snapshot failed ({failure}); falling back to per-package queries"
    );
    None
}

/// What: Parse pacman key-value output into a searchable map.
///
/// Inputs:
/// - `text`: Multi-line output containing colon-separated fields with optional wrapped lines.
///
/// Output:
/// - Returns a `BTreeMap` mapping field names to their consolidated string values.
///
/// Details:
/// - Handles indented continuation lines by appending them to the most recently parsed key.
fn parse_key_value_output(text: &str) -> BTreeMap<String, String> {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    let mut last_key: Option<String> = None;

    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }

        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            last_key = Some(key.clone());
            map.insert(key, val);
        } else if (line.starts_with(' ') || line.starts_with('\t'))
            && let Some(key) = &last_key
        {
            let entry = map.entry(key.clone()).or_default();
            if !entry.ends_with(' ') {
                entry.push(' ');
            }
            entry.push_str(line.trim());
        }
    }

    map
}

/// What: Break a whitespace-separated field into individual tokens, ignoring sentinel values.
///
/// Inputs:
/// - `field`: Optional string obtained from pacman metadata.
///
/// Output:
/// - Returns a vector of tokens or an empty vector when the field is missing or marked as "None".
///
/// Details:
/// - Trims surrounding whitespace before evaluating the contents to avoid spurious blank entries.
fn split_ws_or_none(field: Option<&String>) -> Vec<String> {
    field.map_or_else(Vec::new, |value| {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            Vec::new()
        } else {
            trimmed
                .split_whitespace()
                .map(ToString::to_string)
                .collect()
        }
    })
}

/// What: Query the installed names and one package's record at the same time.
///
/// Inputs:
/// - `name`: Package name.
///
/// Output:
/// - Results of [`get_installed_packages`] and [`fetch_pkg_info`].
///
/// Details:
/// - None.
fn installed_and_info(name: &str) -> (Result<HashSet<String>>, Result<PkgInfoLookup>) {
    std::thread::scope(|scope| {
        let installed = overlap(scope, get_installed_packages);
        let info = fetch_pkg_info(name);
        (installed.join(), info)
    })
}

/// What: Check if a package has any installed packages in its "Required By" field.
///
/// Inputs:
/// - `name`: Package name to check.
///
/// Output:
/// - Returns `true` if the package has at least one installed package in its "Required By" field, `false` otherwise.
///
/// Details:
/// - Runs `pacman -Qi` to query package information and parses the "Required By" field.
/// - Checks each package in "Required By" against the installed package cache.
/// - Returns `false` if the package is not installed or if querying fails.
/// - Gracefully degrades when pacman is unavailable (returns `false`).
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::has_installed_required_by;
///
/// if has_installed_required_by("glibc") {
///     println!("glibc has installed dependents");
/// }
/// ```
#[must_use]
pub fn has_installed_required_by(name: &str) -> bool {
    let (installed, info) = installed_and_info(name);
    let Ok(installed) = installed else {
        tracing::debug!("Failed to get installed packages for has_installed_required_by");
        return false;
    };

    match info {
        Ok(PkgInfoLookup::Found(info)) => info
            .required_by
            .iter()
            .any(|pkg| installed.contains(pkg.as_str())),
        Ok(PkgInfoLookup::NotFound) => false,
        Err(err) => {
            tracing::debug!("Failed to query pacman -Qi {}: {}", name, err);
            false
        }
    }
}

/// What: Get the list of installed packages that depend on a package.
///
/// Inputs:
/// - `name`: Package name to check.
///
/// Output:
/// - Returns a vector of package names that are installed and depend on the package, or an empty vector on failure.
///
/// Details:
/// - Runs `pacman -Qi` to query package information and parses the "Required By" field.
/// - Filters the "Required By" list to only include installed packages.
/// - Returns an empty vector if the package is not installed or if querying fails.
/// - Gracefully degrades when pacman is unavailable (returns empty vector).
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::get_installed_required_by;
///
/// let dependents = get_installed_required_by("glibc");
/// println!("Found {} installed dependents", dependents.len());
/// ```
#[must_use]
pub fn get_installed_required_by(name: &str) -> Vec<String> {
    let (installed, info) = installed_and_info(name);
    let Ok(installed) = installed else {
        tracing::debug!("Failed to get installed packages for get_installed_required_by");
        return Vec::new();
    };

    match info {
        Ok(PkgInfoLookup::Found(info)) => info
            .required_by
            .iter()
            .filter(|pkg| installed.contains(pkg.as_str()))
            .cloned()
            .collect(),
        Ok(PkgInfoLookup::NotFound) => Vec::new(),
        Err(err) => {
            tracing::debug!("Failed to query pacman -Qi {}: {}", name, err);
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::dependency::PackageSource;

    fn pkg_ref(name: &str) -> PackageRef {
        PackageRef {
            name: name.into(),
            version: "1.0".into(),
            source: PackageSource::Official {
                repo: "extra".into(),
                arch: "x86_64".into(),
            },
        }
    }

    fn pkg_info_stub(name: &str) -> PkgInfo {
        PkgInfo {
            name: name.into(),
            version: "2.0".into(),
            repo: Some("extra".into()),
            groups: Vec::new(),
            required_by: Vec::new(),
            explicit: false,
        }
    }

    #[test]
    /// What: Verify `update_entry` marks target packages and records per-root relations correctly.
    ///
    /// Inputs:
    /// - `targets`: Root and dependent package items forming the resolver seed.
    /// - `state`: Fresh `ReverseResolverState` with cached info for the dependent package.
    ///
    /// Output:
    /// - Aggregated entry reflects selection, contains relation for the root, and tracks parents.
    ///
    /// Details:
    /// - Ensures depth calculation and parent recording occur when updating the entry for a target
    ///   package linked to a specified root.
    fn update_entry_tracks_root_relations_and_selection() {
        let targets = vec![pkg_ref("root"), pkg_ref("app")];
        let mut state = ReverseResolverState::new(&targets);
        state
            .cache
            .insert("app".into(), Rc::new(pkg_info_stub("app")));

        state
            .update_entry("app", "root", "root", 1)
            .expect("update_entry");

        let entry = state
            .aggregated
            .get("app")
            .expect("aggregated entry populated");
        assert!(entry.selected_for_removal, "target membership flagged");
        assert_eq!(entry.info.name, "app");
        let relation = entry
            .per_root
            .get("root")
            .expect("relation stored for root");
        assert_eq!(relation.min_depth(), 1);
        assert!(relation.parents.contains("root"));
    }

    #[test]
    /// What: Confirm `convert_entry` surfaces conflict reasons, metadata, and flags accurately.
    ///
    /// Inputs:
    /// - `entry`: Aggregated dependency entry with multiple root relations and metadata toggles.
    ///
    /// Output:
    /// - Resulting `Dependency` carries conflict status, sorted relations, and flag booleans.
    ///
    /// Details:
    /// - Validates that reasons mention blocking roots, selection state, explicit install, and core/system
    ///   classification while preserving alias names and parent ordering.
    fn convert_entry_produces_conflict_reason_and_flags() {
        let mut relation_a = RootRelation::new();
        relation_a.record("root", 1);
        let mut relation_b = RootRelation::new();
        relation_b.record("parent_x", 2);
        relation_b.record("parent_y", 2);

        let entry = AggregatedEntry {
            info: Rc::new(PkgInfo {
                name: "dep_alias".into(),
                version: "3.1".into(),
                repo: Some("core".into()),
                groups: vec!["base".into()],
                required_by: Vec::new(),
                explicit: true,
            }),
            per_root: HashMap::from([("root".into(), relation_a), ("other".into(), relation_b)]),
            selected_for_removal: true,
        };

        let info = convert_entry("dep".into(), entry, None);
        let DependencyStatus::Conflict { reason } = &info.status else {
            panic!("expected conflict status");
        };
        assert!(reason.contains("requires root"));
        assert!(reason.contains("blocks other"));
        assert!(reason.contains("already selected for removal"));
        assert!(reason.contains("explicitly installed"));
        assert_eq!(info.required_by, vec!["other", "root"]);
        assert_eq!(info.depends_on, vec!["parent_x", "parent_y", "root"]);
        assert!(info.is_core);
        assert!(info.is_system);
        assert_eq!(info.name, "dep_alias");
    }

    #[test]
    /// What: Ensure pacman-style key/value parsing merges wrapped descriptions.
    ///
    /// Inputs:
    /// - `sample`: Multi-line text where description continues on the next indented line.
    ///
    /// Output:
    /// - Parsed map flattens wrapped lines and retains other keys verbatim.
    ///
    /// Details:
    /// - Simulates `pacman -Qi` output to verify `parse_key_value_output` concatenates continuation
    ///   lines into a single value.
    fn parse_key_value_output_merges_wrapped_lines() {
        let sample = "Name            : pkg\nDescription     : Short desc\n                continuation line\nRequired By     : foo bar\nInstall Reason  : Explicitly installed\n";
        let map = parse_key_value_output(sample);
        assert_eq!(map.get("Name"), Some(&"pkg".to_string()));
        assert_eq!(
            map.get("Description"),
            Some(&"Short desc continuation line".to_string())
        );
        assert_eq!(map.get("Required By"), Some(&"foo bar".to_string()));
    }

    #[test]
    /// What: Validate whitespace splitting helper ignores empty and "none" values.
    ///
    /// Inputs:
    /// - `field`: Optional strings containing "None", whitespace, words, or `None`.
    ///
    /// Output:
    /// - Returns empty vector for none-like inputs and splits valid whitespace-separated tokens.
    ///
    /// Details:
    /// - Covers uppercase "None", blank strings, regular word lists, and the absence of a value.
    fn split_ws_or_none_handles_none_and_empty() {
        assert!(
            split_ws_or_none(Some(&"None".to_string())).is_empty(),
            "split_ws_or_none must yield no items"
        );
        assert!(
            split_ws_or_none(Some(&"   ".to_string())).is_empty(),
            "split_ws_or_none must yield no items"
        );
        let list = split_ws_or_none(Some(&"foo bar".to_string()));
        assert_eq!(list, vec!["foo", "bar"]);
        assert!(
            split_ws_or_none(None).is_empty(),
            "split_ws_or_none must yield no items"
        );
    }

    #[test]
    /// What: Test `RootRelation` depth tracking and parent recording.
    ///
    /// Inputs:
    /// - `relation`: Fresh `RootRelation` instance.
    ///
    /// Output:
    /// - Relation correctly tracks minimum depth and parent sets.
    ///
    /// Details:
    /// - Verifies that depth is updated to minimum value and parents are accumulated.
    fn root_relation_tracks_depth_and_parents() {
        let mut relation = RootRelation::new();
        assert_eq!(relation.min_depth(), usize::MAX);

        relation.record("parent1", 2);
        assert_eq!(relation.min_depth(), 2);
        assert!(relation.parents.contains("parent1"));

        relation.record("parent2", 1);
        assert_eq!(relation.min_depth(), 1);
        assert!(relation.parents.contains("parent1"));
        assert!(relation.parents.contains("parent2"));

        relation.record("", 3); // Empty parent should be ignored
        assert_eq!(relation.min_depth(), 1);
        assert_eq!(relation.parents.len(), 2);
    }
}

#[cfg(all(test, unix))]
mod pacman_tests {
    use super::*;
    use crate::test_support::{FakeReply, FakeTools};
    use crate::types::dependency::PackageSource;

    /// What: Build an official-repository `PackageRef` for analyzer input.
    ///
    /// Inputs:
    /// - `name`: Package name.
    ///
    /// Output:
    /// - `PackageRef` in `extra` for `x86_64`.
    ///
    /// Details:
    /// - The analyzer only reads the name; source and version are placeholders.
    fn official(name: &str) -> PackageRef {
        PackageRef {
            name: name.into(),
            version: "1.0-1".into(),
            source: PackageSource::Official {
                repo: "extra".into(),
                arch: "x86_64".into(),
            },
        }
    }

    /// What: `pacman -Qi` stdout for an installed package.
    ///
    /// Inputs:
    /// - `name`: Package name.
    /// - `required_by`: Value of the "Required By" field.
    ///
    /// Output:
    /// - A `FakeReply` that exits 0 with the formatted fields.
    ///
    /// Details:
    /// - Mirrors the `LC_ALL=C` pacman 7 field layout.
    fn installed(name: &str, required_by: &str) -> FakeReply {
        FakeReply::ok(&format!(
            "Name            : {name}\nVersion         : 1.0-1\nGroups          : None\nRequired By     : {required_by}\nInstall Reason  : Explicitly installed\n"
        ))
    }

    /// What: `pacman -Qi` reply for a package that is not installed.
    ///
    /// Inputs:
    /// - `name`: Package name.
    ///
    /// Output:
    /// - A `FakeReply` that exits 1 with pacman's not-found message.
    ///
    /// Details:
    /// - Text observed from pacman 7.1.0 with `LC_ALL=C`.
    fn not_found(name: &str) -> FakeReply {
        FakeReply::fail(1, &format!("error: package '{name}' was not found\n"))
    }

    #[test]
    /// What: A dependent whose `pacman -Qi` fails for another reason fails the analysis.
    ///
    /// Inputs:
    /// - `root` installed and required by `editor`; `-Qi editor` fails with a database error.
    ///
    /// Output:
    /// - `analyze` returns `Err` naming `editor` and the pacman message.
    ///
    /// Details:
    /// - Before AST-05 this reported zero dependents, which made removal look safe.
    fn analyze_errs_when_dependent_query_fails() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[
                ("-Qi root", installed("root", "editor")),
                (
                    "-Qi editor",
                    FakeReply::fail(1, "error: database read failure (simulated)\n"),
                ),
            ],
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
        let _path = tools.isolate_path();

        let result = ReverseDependencyAnalyzer::new().analyze(&[official("root")]);
        let message = result.expect_err("dependent query failure").to_string();
        assert!(message.contains("editor"), "{message}");
        assert!(message.contains("database read failure"), "{message}");
    }

    #[test]
    /// What: A missing pacman binary fails the analysis.
    ///
    /// Inputs:
    /// - Empty fake-tool directory as the whole `PATH`.
    ///
    /// Output:
    /// - `analyze` returns `Err`.
    ///
    /// Details:
    /// - Graceful degradation means an actionable error, not "no dependents".
    fn analyze_errs_when_pacman_missing() {
        let tools = FakeTools::new();
        let _path = tools.isolate_path();

        let result = ReverseDependencyAnalyzer::new().analyze(&[official("root")]);
        assert!(result.is_err(), "expected Err, got {result:?}");
    }

    #[test]
    /// What: A root that is not installed is skipped.
    ///
    /// Inputs:
    /// - `-Qi ghost` answers with pacman's not-found message.
    ///
    /// Output:
    /// - `Ok` with no dependents and zero totals in every summary.
    ///
    /// Details:
    /// - Regression guard for D3: "not installed" stays a skip.
    fn analyze_skips_root_not_installed() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[("-Qi ghost", not_found("ghost"))],
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
        let _path = tools.isolate_path();

        let report = ReverseDependencyAnalyzer::new()
            .analyze(&[official("ghost")])
            .expect("not-installed root is skipped");
        assert_eq!(report.dependents.len(), 0);
        assert!(report.summaries.iter().all(|s| s.total_dependents == 0));
    }

    #[test]
    /// What: A dependent that is not installed is skipped.
    ///
    /// Inputs:
    /// - `root` required by `gone`; `-Qi gone` answers not-found.
    ///
    /// Output:
    /// - `Ok` with no dependents.
    ///
    /// Details:
    /// - Stale "Required By" entries must not fail the analysis.
    fn analyze_skips_dependent_not_found() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[
                ("-Qi root", installed("root", "gone")),
                ("-Qi gone", not_found("gone")),
            ],
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
        let _path = tools.isolate_path();

        let report = ReverseDependencyAnalyzer::new()
            .analyze(&[official("root")])
            .expect("not-found dependent is skipped");
        assert_eq!(report.dependents.len(), 0);
    }

    #[test]
    /// What: Installed dependents are reported.
    ///
    /// Inputs:
    /// - `root` required by `editor`; `editor` installed with no dependents.
    ///
    /// Output:
    /// - `Ok` naming `editor`, root summary with one direct dependent.
    ///
    /// Details:
    /// - Regression guard for the success path.
    fn analyze_reports_dependents_on_success() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[
                ("-Qi root", installed("root", "editor")),
                ("-Qi editor", installed("editor", "None")),
            ],
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
        let _path = tools.isolate_path();

        let report = ReverseDependencyAnalyzer::new()
            .analyze(&[official("root")])
            .expect("analysis succeeds");
        let names: Vec<&str> = report.dependents.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["editor"]);
        let root = report
            .summaries
            .iter()
            .find(|s| s.package == "root")
            .expect("root summary");
        assert_eq!(root.direct_dependents, 1);
    }

    #[test]
    /// What: An option-like root is skipped without running pacman.
    ///
    /// Inputs:
    /// - Root named `--help`.
    ///
    /// Output:
    /// - `Ok`, and pacman was never invoked.
    ///
    /// Details:
    /// - Wave 1's guard is classified as "not installed".
    fn analyze_option_like_root_skipped_without_subprocess() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[],
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
        let _path = tools.isolate_path();

        let result = ReverseDependencyAnalyzer::new().analyze(&[official("--help")]);
        assert!(result.is_ok(), "expected Ok, got {result:?}");
        assert_eq!(tools.invocation_count("pacman"), 0);
    }

    #[test]
    /// What: Exit 1 without the exact not-found line for this name is a failure.
    ///
    /// Inputs:
    /// - `-Qi x` fails with a database error; `-Qi z` fails with a not-found line for `y`.
    ///
    /// Output:
    /// - Both lookups return `Err`.
    ///
    /// Details:
    /// - Only `error: package '<name>' was not found` for the queried name means "not installed".
    fn fetch_pkg_info_other_exit_1_is_failure() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[
                (
                    "-Qi x",
                    FakeReply::fail(1, "error: could not open database\n"),
                ),
                ("-Qi z", not_found("y")),
            ],
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
        let _path = tools.isolate_path();

        assert!(fetch_pkg_info("x").is_err());
        assert!(fetch_pkg_info("z").is_err());
    }
}

#[cfg(all(test, unix))]
mod snapshot_tests {
    use super::*;
    use crate::test_support::{FakeReply, FakeTools};
    use crate::types::dependency::PackageSource;

    /// Packages in the `chain20` fixture.
    const CHAIN: usize = 20;

    /// What: Official `PackageRef` for analyzer input.
    ///
    /// Inputs:
    /// - `name`: Package name.
    ///
    /// Output:
    /// - `PackageRef` in `extra`.
    ///
    /// Details:
    /// - The analyzer reads only the name.
    fn target(name: &str) -> PackageRef {
        PackageRef {
            name: name.into(),
            version: "1-1".into(),
            source: PackageSource::Official {
                repo: "extra".into(),
                arch: "x86_64".into(),
            },
        }
    }

    /// What: Name of chain package `i`.
    ///
    /// Inputs:
    /// - `i`: Index.
    ///
    /// Output:
    /// - `pNN`.
    ///
    /// Details:
    /// - None.
    fn chain_name(i: usize) -> String {
        format!("p{i:02}")
    }

    /// What: `pacman -Qi` record for one package.
    ///
    /// Inputs:
    /// - `name`: Package name.
    /// - `required_by`: "Required By" value.
    ///
    /// Output:
    /// - Record text without a trailing blank line.
    ///
    /// Details:
    /// - `LC_ALL=C` pacman 7 layout.
    fn record(name: &str, required_by: &str) -> String {
        format!(
            "Name            : {name}\nVersion         : 1-1\nGroups          : None\nRequired By     : {required_by}\nInstall Reason  : Installed as a dependency for another package\n"
        )
    }

    /// What: Record of chain package `i` (`p(i)` is required by `p(i+1)`).
    ///
    /// Inputs:
    /// - `i`: Index.
    ///
    /// Output:
    /// - Record text.
    ///
    /// Details:
    /// - `p19` has `Required By : None`.
    fn chain_record(i: usize) -> String {
        let required_by = if i + 1 < CHAIN {
            chain_name(i + 1)
        } else {
            "None".to_string()
        };
        record(&chain_name(i), &required_by)
    }

    /// What: Full `pacman -Qi` output of the chain.
    ///
    /// Inputs:
    /// - `skip`: Index to leave out, if any.
    ///
    /// Output:
    /// - Records joined by blank lines.
    ///
    /// Details:
    /// - pacman ends every record with a blank line.
    fn chain_snapshot(skip: Option<usize>) -> String {
        (0..CHAIN)
            .filter(|i| Some(*i) != skip)
            .map(|i| chain_record(i) + "\n")
            .collect()
    }

    /// What: Install a fake pacman serving the chain.
    ///
    /// Inputs:
    /// - `tools`: Fake-tool directory.
    /// - `snapshot`: Reply to bare `-Qi`.
    /// - `overrides`: Per-package replies replacing the chain record.
    ///
    /// Output:
    /// - None.
    ///
    /// Details:
    /// - `-Sl` falls through to the fallback failure (sync repos unknown).
    fn install_chain(tools: &FakeTools, snapshot: FakeReply, overrides: &[(&str, FakeReply)]) {
        let mut replies: Vec<(String, FakeReply)> = (0..CHAIN)
            .map(|i| {
                let name = chain_name(i);
                let reply = overrides
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map_or_else(|| FakeReply::ok(&chain_record(i)), |(_, r)| r.clone());
                (format!("-Qi {name}"), reply)
            })
            .collect();
        replies.push(("-Qi".to_string(), snapshot));
        let borrowed: Vec<(&str, FakeReply)> = replies
            .iter()
            .map(|(k, r)| (k.as_str(), r.clone()))
            .collect();
        tools.canned(
            "pacman",
            &borrowed,
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
    }

    /// What: Split pacman invocations into per-package and bare `-Qi` counts.
    ///
    /// Inputs:
    /// - `tools`: Fake-tool directory.
    ///
    /// Output:
    /// - `(per_package, bare)`.
    ///
    /// Details:
    /// - None.
    fn qi_counts(tools: &FakeTools) -> (usize, usize) {
        let calls = tools.invocations("pacman");
        let per_package = calls
            .iter()
            .filter(|c| c.len() == 3 && c[0] == "-Qi" && c[1] == "--")
            .count();
        let bare = calls
            .iter()
            .filter(|c| *c == &vec!["-Qi".to_string()])
            .count();
        (per_package, bare)
    }

    /// What: Assert the expected chain report for root `p00`.
    ///
    /// Inputs:
    /// - `report`: Analyzer report.
    /// - `dependents`: Expected dependent count.
    ///
    /// Output:
    /// - Panics on mismatch.
    ///
    /// Details:
    /// - Expected values derived by hand from the chain: one direct dependent (`p01`), the
    ///   rest transitive.
    fn assert_chain_report(report: &ReverseDependencyReport, dependents: usize) {
        let names: Vec<&str> = report.dependents.iter().map(|d| d.name.as_str()).collect();
        let expected: Vec<String> = (1..=dependents).map(chain_name).collect();
        assert_eq!(names, expected);
        let summary = report
            .summaries
            .iter()
            .find(|s| s.package == "p00")
            .expect("p00 summary");
        assert_eq!(summary.direct_dependents, 1);
        assert_eq!(summary.transitive_dependents, dependents - 1);
        assert_eq!(summary.total_dependents, dependents);
    }

    /// What: T-AST15-1, a large walk loads one snapshot after 8 per-package lookups.
    ///
    /// Inputs:
    /// - chain20, root `p00`.
    ///
    /// Output:
    /// - Same report as per-package; 8 `-Qi -- pNN` calls and one bare `-Qi`.
    ///
    /// Details:
    /// - Before AST-15: 20 per-package calls.
    #[test]
    fn analyze_uses_one_snapshot_for_large_walk() {
        let tools = FakeTools::new();
        install_chain(&tools, FakeReply::ok(&chain_snapshot(None)), &[]);
        let _path = tools.isolate_path();
        let report = ReverseDependencyAnalyzer::new()
            .analyze(&[target("p00")])
            .expect("analyze");
        assert_chain_report(&report, 19);
        assert_eq!(qi_counts(&tools), (8, 1));
    }

    /// What: T-AST15-2, a small walk spawns no snapshot.
    ///
    /// Inputs:
    /// - chain20, root `p17`.
    ///
    /// Output:
    /// - 2 dependents, 3 per-package calls, no bare `-Qi`.
    ///
    /// Details:
    /// - None.
    #[test]
    fn analyze_small_walk_spawns_no_snapshot() {
        let tools = FakeTools::new();
        install_chain(&tools, FakeReply::ok(&chain_snapshot(None)), &[]);
        let _path = tools.isolate_path();
        let report = ReverseDependencyAnalyzer::new()
            .analyze(&[target("p17")])
            .expect("analyze");
        assert_eq!(report.dependents.len(), 2);
        assert_eq!(qi_counts(&tools), (3, 0));
    }

    /// What: T-AST15-3, a failed snapshot falls back to per-package queries.
    ///
    /// Inputs:
    /// - chain20, bare `-Qi` fails.
    ///
    /// Output:
    /// - Same report; 20 per-package calls plus one snapshot attempt.
    ///
    /// Details:
    /// - The snapshot is not retried within one analysis.
    #[test]
    fn snapshot_failure_falls_back_per_package() {
        let tools = FakeTools::new();
        install_chain(&tools, FakeReply::fail(1, "error: simulated\n"), &[]);
        let _path = tools.isolate_path();
        let report = ReverseDependencyAnalyzer::new()
            .analyze(&[target("p00")])
            .expect("analyze");
        assert_chain_report(&report, 19);
        assert_eq!(qi_counts(&tools), (20, 1));
    }

    /// What: T-AST15-4, a name missing from a loaded snapshot is "not installed".
    ///
    /// Inputs:
    /// - chain20 without `p19` in the snapshot; `-Qi p19` answers not-found.
    ///
    /// Output:
    /// - `Ok` with 18 dependents.
    ///
    /// Details:
    /// - Wave 3 `NotFound` classification is kept.
    #[test]
    fn snapshot_absent_name_is_not_found() {
        let tools = FakeTools::new();
        install_chain(
            &tools,
            FakeReply::ok(&chain_snapshot(Some(19))),
            &[(
                "p19",
                FakeReply::fail(1, "error: package 'p19' was not found\n"),
            )],
        );
        let _path = tools.isolate_path();
        let report = ReverseDependencyAnalyzer::new()
            .analyze(&[target("p00")])
            .expect("analyze");
        assert_eq!(report.dependents.len(), 18);
    }

    /// What: T-AST15-5, a per-package failure after a failed snapshot is `Err` (D3).
    ///
    /// Inputs:
    /// - chain20, snapshot fails, `-Qi p12` fails with a database error.
    ///
    /// Output:
    /// - `Err`.
    ///
    /// Details:
    /// - None.
    #[test]
    fn per_package_failure_after_failed_snapshot_is_err() {
        let tools = FakeTools::new();
        install_chain(
            &tools,
            FakeReply::fail(1, "error: simulated\n"),
            &[(
                "p12",
                FakeReply::fail(1, "error: could not open database\n"),
            )],
        );
        let _path = tools.isolate_path();
        let result = ReverseDependencyAnalyzer::new().analyze(&[target("p00")]);
        assert!(result.is_err(), "expected Err, got {result:?}");
    }

    /// What: Install a fake pacman for root `root` with leaf dependents and a `-Sl` reply.
    ///
    /// Inputs:
    /// - `tools`: Fake-tool directory.
    /// - `root`: Root package.
    /// - `dependents`: Leaf dependents of the root.
    /// - `sync_list`: Reply to `pacman -Sl`.
    ///
    /// Output:
    /// - None.
    ///
    /// Details:
    /// - None.
    fn install_origin(tools: &FakeTools, root: &str, dependents: &[&str], sync_list: FakeReply) {
        let mut replies: Vec<(String, FakeReply)> = vec![(
            format!("-Qi {root}"),
            FakeReply::ok(&record(root, &dependents.join(" "))),
        )];
        for dependent in dependents {
            replies.push((
                format!("-Qi {dependent}"),
                FakeReply::ok(&record(dependent, "None")),
            ));
        }
        replies.push(("-Sl".to_string(), sync_list));
        let borrowed: Vec<(&str, FakeReply)> = replies
            .iter()
            .map(|(k, r)| (k.as_str(), r.clone()))
            .collect();
        tools.canned(
            "pacman",
            &borrowed,
            &FakeReply::fail(1, "error: unexpected call\n"),
        );
    }

    /// What: `(source, is_core)` of a named dependent in a report.
    ///
    /// Inputs:
    /// - `report`: Analyzer report.
    /// - `name`: Dependent name.
    ///
    /// Output:
    /// - Source and `is_core`.
    ///
    /// Details:
    /// - Panics when absent.
    fn origin(report: &ReverseDependencyReport, name: &str) -> (DependencySource, bool) {
        let dep = report
            .dependents
            .iter()
            .find(|d| d.name == name)
            .expect("dependent present");
        (dep.source.clone(), dep.is_core)
    }

    /// What: `parse_pkg_info_records` splits the 20-record chain snapshot.
    ///
    /// Inputs:
    /// - Full chain20 snapshot text.
    ///
    /// Output:
    /// - 20 records with matching names and `Required By` lists.
    ///
    /// Details:
    /// - New-helper unit test; a record without `Name` is skipped.
    #[test]
    fn parse_pkg_info_records_splits_chain() {
        let text = chain_snapshot(None) + "Version : 1\n";
        let records = parse_pkg_info_records(&text);
        assert_eq!(records.len(), CHAIN);
        for (i, info) in records.iter().enumerate() {
            assert_eq!(info.name, chain_name(i));
            let expected: Vec<String> = if i + 1 < CHAIN {
                vec![chain_name(i + 1)]
            } else {
                Vec::new()
            };
            assert_eq!(info.required_by, expected);
            assert!(!info.explicit);
        }
    }

    /// What: T-AST18-4, dependents carry their sync repository; foreign ones are `Local`.
    ///
    /// Inputs:
    /// - Root `glibc` required by `aurpkg vim bash`; `-Sl` lists glibc/bash in core, vim in extra.
    ///
    /// Output:
    /// - `aurpkg` Local/false, `bash` core/true, `vim` extra/false.
    ///
    /// Details:
    /// - Before AST-18 every dependent was Local with `is_core == false`.
    #[test]
    fn reverse_dependents_use_sync_repository() {
        let tools = FakeTools::new();
        install_origin(
            &tools,
            "glibc",
            &["aurpkg", "vim", "bash"],
            FakeReply::ok(
                "core glibc 2.44-1 [installed]\ncore bash 5.3-1 [installed]\nextra vim 9.1-1 [installed]\n",
            ),
        );
        let _path = tools.isolate_path();
        let report = ReverseDependencyAnalyzer::new()
            .analyze(&[target("glibc")])
            .expect("analyze");
        assert_eq!(origin(&report, "aurpkg"), (DependencySource::Local, false));
        assert_eq!(
            origin(&report, "bash"),
            (
                DependencySource::Official {
                    repo: "core".into()
                },
                true
            )
        );
        assert_eq!(
            origin(&report, "vim"),
            (
                DependencySource::Official {
                    repo: "extra".into()
                },
                false
            )
        );
    }

    /// What: T-AST18-5, the first repository in `-Sl` order wins.
    ///
    /// Inputs:
    /// - `-Sl` lists `endeavouros dracut` before `extra dracut`.
    ///
    /// Output:
    /// - `dracut` is `Official { repo: "endeavouros" }`.
    ///
    /// Details:
    /// - pacman prints repositories in pacman.conf order.
    #[test]
    fn reverse_duplicate_repo_takes_first() {
        let tools = FakeTools::new();
        install_origin(
            &tools,
            "systemd",
            &["dracut"],
            FakeReply::ok(
                "core systemd 258-1 [installed]\nendeavouros dracut 107-1 [installed]\nextra dracut 107-2\n",
            ),
        );
        let _path = tools.isolate_path();
        let report = ReverseDependencyAnalyzer::new()
            .analyze(&[target("systemd")])
            .expect("analyze");
        assert_eq!(
            origin(&report, "dracut"),
            (
                DependencySource::Official {
                    repo: "endeavouros".into()
                },
                false
            )
        );
    }

    /// What: T-AST18-6, a failing `-Sl` leaves every dependent `Local`.
    ///
    /// Inputs:
    /// - `-Sl` fails.
    ///
    /// Output:
    /// - `Ok`; all dependents Local/false.
    ///
    /// Details:
    /// - Pins the degradation path.
    #[test]
    fn reverse_sync_list_failure_is_local() {
        let tools = FakeTools::new();
        install_origin(
            &tools,
            "glibc",
            &["vim", "bash"],
            FakeReply::fail(1, "error: failed to initialize alpm library\n"),
        );
        let _path = tools.isolate_path();
        let report = ReverseDependencyAnalyzer::new()
            .analyze(&[target("glibc")])
            .expect("analyze");
        for name in ["vim", "bash"] {
            assert_eq!(origin(&report, name), (DependencySource::Local, false));
        }
    }

    /// Number of `pacman -Qi` calls with any number of operands.
    fn all_qi_calls(tools: &FakeTools) -> usize {
        tools
            .invocations("pacman")
            .iter()
            .filter(|args| args.first().is_some_and(|arg| arg == "-Qi"))
            .count()
    }

    /// What: A level is read by one pacman process: a batch, or the full list when very wide.
    ///
    /// Inputs:
    /// - Fake pacman modelling `root` with 399 or 400 dependents; `d009` is missing from `-Qq`.
    ///
    /// Output:
    /// - Every dependent, `d009` included; one more `-Qi` call after the one for `root`.
    ///
    /// Details:
    /// - `(1, 0)` and `(1, 1)` count single-name and full `-Qi` calls.
    #[test]
    fn level_is_read_by_one_process() {
        for (width, single_and_full) in [(399, (1, 0)), (400, (1, 1))] {
            let tools = FakeTools::new();
            tools.script(
                "pacman",
                &r#"names=$(printf 'd%03d ' {1..WIDTH})
case "$1" in
  -Qq) printf '%s\n' root ${names/d009/}; exit 0 ;;
  -Sl) for n in $names; do echo "extra $n 1-1 [installed]"; done; exit 0 ;;
  -Qi) shift; [[ $# -gt 0 ]] && shift; [[ $# -eq 0 ]] && set -- root $names
    for n in "$@"; do
      [[ $n == root ]] && by=$names || by=None
      printf 'Name : %s\nVersion : 1-1\nRequired By : %s\nInstall Reason : Explicitly installed\n\n' "$n" "$by"
    done; exit 0 ;;
esac
exit 1"#
                    .replace("WIDTH", &width.to_string()),
            );
            let _path = tools.isolate_path();
            let report = ReverseDependencyAnalyzer::new()
                .analyze(&[target("root")])
                .expect("analyze");
            assert_eq!(report.dependents.len(), width);
            assert_eq!(qi_counts(&tools), single_and_full);
            assert_eq!(all_qi_calls(&tools), 2);
        }
    }

    /// What: Batches do not change whether a root resolves through its provider.
    ///
    /// Inputs:
    /// - Roots `root` and `rust`; only `rustup`, needed by `tail`, is installed for `rust`;
    ///   `root` has 6 to 10 dependents.
    ///
    /// Output:
    /// - `tail` is reported while `rust` is at most the eighth lookup.
    ///
    /// Details:
    /// - Pins the 0.4.0 result, where the ninth lookup was read from the snapshot.
    #[test]
    fn provider_root_result_does_not_depend_on_batches() {
        for (width, tail_reported) in [(6, true), (7, false), (8, false), (10, false)] {
            let tools = FakeTools::new();
            tools.script(
                "pacman",
                &r#"names=$(printf 'd%02d ' {1..WIDTH})
case "$1" in
  -Qq) printf '%s\n' root rustup tail $names; exit 0 ;;
  -Qi) shift; [[ $# -gt 0 ]] && shift; [[ $# -eq 0 ]] && set -- root rustup tail $names
    for n in "$@"; do
      by=None
      [[ $n == root ]] && by=$names
      [[ $n == rust || $n == rustup ]] && n=rustup by=tail
      printf 'Name : %s\nVersion : 1-1\nRequired By : %s\nInstall Reason : Explicitly installed\n\n' "$n" "$by"
    done; exit 0 ;;
esac
exit 1"#
                    .replace("WIDTH", &width.to_string()),
            );
            let _path = tools.isolate_path();
            let report = ReverseDependencyAnalyzer::new()
                .analyze(&[target("root"), target("rust")])
                .expect("analyze");
            let reported = report.dependents.iter().any(|dep| dep.name == "tail");
            assert_eq!(reported, tail_reported, "{width} dependents");
        }
    }

    /// What: After a failed snapshot every package is asked for on its own.
    ///
    /// Inputs:
    /// - A chain `p0` to `p8`, then a level with `a`, `b` and `c`; the full `-Qi` fails.
    ///
    /// Output:
    /// - 11 dependents; 12 single-name calls, one full call, no batch.
    ///
    /// Details:
    /// - None.
    #[test]
    fn failed_snapshot_stops_batches() {
        let tools = FakeTools::new();
        tools.script(
            "pacman",
            r#"[[ $1 == -Qi && $# -eq 3 ]] || exit 1
case "$3" in
  p8) by='a b c' ;;
  p*) by=p$(( ${3#p} + 1 )) ;;
  *) by=None ;;
esac
printf 'Name : %s\nVersion : 1-1\nRequired By : %s\nInstall Reason : Explicitly installed\n' "$3" "$by""#,
        );
        let _path = tools.isolate_path();
        let report = ReverseDependencyAnalyzer::new()
            .analyze(&[target("p0")])
            .expect("analyze");
        assert_eq!(report.dependents.len(), 11);
        assert_eq!(qi_counts(&tools), (12, 1));
        assert_eq!(all_qi_calls(&tools), 13);
    }

    /// What: A small level is asked for with one call, and a failed batch per package.
    ///
    /// Inputs:
    /// - `root` with dependents `a` and `b`; the batch answers, or fails.
    ///
    /// Output:
    /// - The same two dependents; 2 `-Qi` calls with the batch, 4 without.
    ///
    /// Details:
    /// - None.
    #[test]
    fn small_level_is_batched_with_fallback() {
        let both = record("a", "None") + "\n" + &record("b", "None");
        for (batch, calls) in [
            (FakeReply::ok(&both), 2),
            (FakeReply::fail(1, "error: simulated\n"), 4),
        ] {
            let tools = FakeTools::new();
            tools.canned(
                "pacman",
                &[
                    ("-Qi root", FakeReply::ok(&record("root", "a b"))),
                    ("-Qi a b", batch),
                    ("-Qi a", FakeReply::ok(&record("a", "None"))),
                    ("-Qi b", FakeReply::ok(&record("b", "None"))),
                ],
                &FakeReply::fail(1, "error: unexpected call\n"),
            );
            let _path = tools.isolate_path();
            let report = ReverseDependencyAnalyzer::new()
                .analyze(&[target("root")])
                .expect("analyze");
            let names: Vec<&str> = report.dependents.iter().map(|d| d.name.as_str()).collect();
            assert_eq!(names, ["a", "b"]);
            assert_eq!(all_qi_calls(&tools), calls);
        }
    }
}
