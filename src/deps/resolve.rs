//! Core dependency resolution logic for individual packages.
//!
//! This module provides functions to resolve dependencies for packages, determine
//! dependency status, and handle batch operations for efficient dependency resolution.

use crate::deps::deptest::DepTest;
use crate::deps::graph::{
    DependencyMetadataProvider, intersect_requirement, resolve_dependency_graph,
};
use crate::deps::host_facts::{HostFacts, HostState};
use crate::deps::package_info::{batch_fetch_official_info, conflict_specs, fetch_root_info};
use crate::deps::parse::parse_dep_spec;
use crate::deps::query::{get_available_full_version, query_installed_package};
use crate::deps::run_deptest;
use crate::deps::source::is_system_package;
use crate::deps::version::version_satisfies;
use crate::error::Result;
use crate::types::dependency::{
    Dependency, DependencyConstraintRange, DependencyGraphConfig, DependencyGraphResolution,
    DependencySource, DependencyStatus, PackageRef, PackageSource, ResolverConfig,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::BuildHasher;

/// What: Evaluate a dependency's installation status relative to required versions.
///
/// Inputs:
/// - `name`: Dependency package identifier.
/// - `version_req`: Optional version constraint string (e.g., `>=1.2`).
/// - `installed`: Set of names currently installed on the system.
/// - `provided`: Set of package names provided by installed packages.
/// - `upgradable`: Set of names pacman reports as upgradable.
///
/// Output:
/// - Returns a `DependencyStatus` describing whether installation, upgrade, or no action is needed.
///
/// Details:
/// - Reads the full installed version (`[epoch:]pkgver-pkgrel`) of the package named `name`
///   (as [`get_installed_full_version`](crate::deps::get_installed_full_version) does, but a
///   provider's line is ignored) and checks the
///   requirement with [`version_satisfies`](crate::deps::version_satisfies) (alpm rules).
/// - Asks one batched `pacman -T` only for what local data cannot decide: presence of a name
///   that is neither in the caller sets nor installed under that name, and a requirement the
///   installed version does not satisfy (another package may provide it).
/// - A requirement that neither the installed version nor `pacman -T` confirms yields
///   `ToUpgrade { current, required }`, never `Installed`; `current` is `"installed"` when no
///   package of that exact name is installed.
/// - Upgradable dependencies report the full repository version from
///   [`get_available_full_version`](crate::deps::get_available_full_version).
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::determine_status;
/// use std::collections::HashSet;
///
/// let installed = HashSet::from(["glibc".to_string()]);
/// let provided = HashSet::new();
/// let upgradable = HashSet::new();
///
/// let status = determine_status("glibc", "", &installed, &provided, &upgradable);
/// println!("Status: {:?}", status);
/// ```
pub fn determine_status<S: BuildHasher>(
    name: &str,
    version_req: &str,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    upgradable: &HashSet<String, S>,
) -> DependencyStatus {
    let in_sets = installed.contains(name) || provided.contains(name);
    // pacman -Q falls back to a provider (`pacman -Q rust` → `rustup …`); a provider's
    // version says nothing about the dependency's version, so only an exact-name line counts.
    let installed_version = query_installed_package(name)
        .ok()
        .and_then(|(package, version)| (package == name).then_some(version));
    let ask = status_questions(name, version_req, in_sets, installed_version.as_deref());
    let facts = StatusFacts {
        in_sets,
        installed_version: installed_version.as_deref(),
        upgradable: upgradable.contains(name),
        deptest: &run_deptest(&ask),
    };
    classify_status(name, version_req, &facts, || {
        get_available_full_version(name)
    })
}

/// What: Host data that decides a dependency's status.
///
/// Inputs:
/// - Filled by [`determine_status`] for one dependency and by the resolver for many.
///
/// Output:
/// - Read by [`classify_status`].
///
/// Details:
/// - None.
pub(super) struct StatusFacts<'a> {
    /// Whether the name is in the installed or provided set.
    pub in_sets: bool,
    /// Full version of the installed package with exactly this name.
    pub installed_version: Option<&'a str>,
    /// Whether pacman reports the package as upgradable.
    pub upgradable: bool,
    /// Answers to [`status_questions`].
    pub deptest: &'a DepTest,
}

/// What: Whether the installed version alone satisfies a requirement.
///
/// Inputs:
/// - `version_req`: Requirement, or empty.
/// - `installed_version`: Full version of the package with that exact name.
///
/// Output:
/// - `true` without a requirement or when the version satisfies it.
///
/// Details:
/// - None.
fn locally_satisfied(version_req: &str, installed_version: Option<&str>) -> bool {
    version_req.is_empty()
        || installed_version.is_some_and(|version| version_satisfies(version, version_req))
}

/// What: Specs that only `pacman -T` can decide for one dependency.
///
/// Inputs:
/// - `name`, `version_req`: The dependency.
/// - `in_sets`: Whether the name is in the installed or provided set.
/// - `installed_version`: Full version of the package with that exact name.
///
/// Output:
/// - The name, the full spec, both or neither.
///
/// Details:
/// - Another package may provide a name that is not installed, or a version the installed
///   package does not have.
pub(super) fn status_questions(
    name: &str,
    version_req: &str,
    in_sets: bool,
    installed_version: Option<&str>,
) -> Vec<String> {
    let mut ask = Vec::new();
    if !in_sets && installed_version.is_none() {
        ask.push(name.to_string());
    }
    if !locally_satisfied(version_req, installed_version) {
        ask.push(format!("{name}{version_req}"));
    }
    ask
}

/// What: Decide a dependency's status from host data.
///
/// Inputs:
/// - `name`, `version_req`: The dependency.
/// - `facts`: Host data, including the answers to [`status_questions`].
/// - `available`: Looks up the repository version; called only for an upgradable package.
///
/// Output:
/// - The status described at [`determine_status`].
///
/// Details:
/// - None.
pub(super) fn classify_status(
    name: &str,
    version_req: &str,
    facts: &StatusFacts<'_>,
    available: impl FnOnce() -> Option<String>,
) -> DependencyStatus {
    let present = facts.in_sets
        || facts.installed_version.is_some()
        || facts.deptest.satisfied(name) == Some(true);
    if !present {
        return DependencyStatus::ToInstall;
    }
    let current = facts.installed_version.unwrap_or("installed").to_string();
    if !locally_satisfied(version_req, facts.installed_version)
        && facts.deptest.satisfied(&format!("{name}{version_req}")) != Some(true)
    {
        return DependencyStatus::ToUpgrade {
            current,
            required: version_req.to_string(),
        };
    }
    if facts.upgradable {
        return DependencyStatus::ToUpgrade {
            current,
            required: available().unwrap_or_else(|| "newer".to_string()),
        };
    }
    DependencyStatus::Installed { version: current }
}

/// What: Batch fetch dependency lists for multiple official packages using `pacman -Si`.
///
/// Inputs:
/// - `names`: Package names to query (must be official packages, not local).
///
/// Output:
/// - `HashMap` mapping package name to its dependency list (`Vec<String>`).
///
/// Details:
/// - Batches queries into chunks of 50 to avoid command-line length limits.
/// - Parses multi-package `pacman -Si` output (packages separated by blank lines).
/// - Gracefully handles command failures by returning partial results.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::batch_fetch_official_deps;
///
/// let packages = vec!["firefox", "vim"];
/// let deps = batch_fetch_official_deps(&packages);
/// println!("Found dependencies for {} packages", deps.len());
/// ```
#[must_use]
pub fn batch_fetch_official_deps(names: &[&str]) -> HashMap<String, Vec<String>> {
    batch_fetch_official_info(names)
        .into_iter()
        .map(|(name, categories)| (name, categories.depends))
        .collect()
}

/// What: Check if a package name should be filtered out (virtual package or self-reference).
///
/// Inputs:
/// - `pkg_name`: Package name to check.
/// - `parent_name`: Name of the parent package (to detect self-references).
///
/// Output:
/// - Returns true if the package should be filtered out.
///
/// Details:
/// - Filters out .so files (virtual packages) and self-references.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
fn should_filter_dependency(pkg_name: &str, parent_name: &str) -> bool {
    let pkg_lower = pkg_name.to_lowercase();
    pkg_name == parent_name
        || pkg_lower.ends_with(".so")
        || pkg_lower.contains(".so.")
        || pkg_lower.contains(".so=")
}

/// What: Parse a package's dependency specs and drop the ones that are not packages to resolve.
///
/// Inputs:
/// - `dep_specs`: Dependency specs, may include version requirements.
/// - `parent_name`: Package that lists them.
///
/// Output:
/// - `(name, version requirement)` pairs in input order.
///
/// Details:
/// - See [`should_filter_dependency`].
fn relevant_specs(dep_specs: &[String], parent_name: &str) -> Vec<(String, String)> {
    dep_specs
        .iter()
        .map(|dep_spec| parse_dep_spec(dep_spec))
        .filter(|spec| {
            let skip = should_filter_dependency(&spec.name, parent_name);
            if skip {
                tracing::debug!(
                    "Skipping virtual package or self-reference {} of {parent_name}",
                    spec.name
                );
            }
            !skip
        })
        .map(|spec| (spec.name, spec.version_req))
        .collect()
}

/// What: Build the `Dependency` record of one dependency.
///
/// Inputs:
/// - `name`, `version_req`: The dependency.
/// - `parent_name`: Package that requires it.
/// - `facts`: Host facts covering the dependency.
///
/// Output:
/// - Record with status, source and system flags.
///
/// Details:
/// - None.
fn dependency_record(
    name: String,
    version_req: String,
    parent_name: &str,
    facts: &HostFacts,
) -> Dependency {
    let (source, is_core) = facts.source(&name);
    Dependency {
        status: facts.status(&name, &version_req),
        source,
        required_by: vec![parent_name.to_string()],
        depends_on: Vec::new(),
        is_core,
        is_system: is_core || is_system_package(&name),
        name,
        version_req,
    }
}

/// What: Fetch conflicts for a package from pacman or AUR sources.
///
/// Inputs:
/// - `name`: Package identifier.
/// - `source`: Source enum describing whether the package is official or AUR.
///
/// Output:
/// - Returns a vector of conflicting package names, or empty vector on error.
///
/// Details:
/// - For official packages, uses `pacman -Si` to get conflicts.
/// - For AUR packages, tries paru/yay first, then falls back to .SRCINFO.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::fetch_package_conflicts;
/// use arch_toolkit::PackageSource;
///
/// let conflicts = fetch_package_conflicts(
///     "firefox",
///     &PackageSource::Official {
///         repo: "extra".into(),
///         arch: "x86_64".into(),
///     },
/// );
/// println!("Found {} conflicts", conflicts.len());
/// ```
// Keep the 0.3.0 signature: adding `#[must_use]` would emit new warnings downstream.
#[allow(clippy::must_use_candidate)]
pub fn fetch_package_conflicts(name: &str, source: &PackageSource) -> Vec<String> {
    let mut seen = HashSet::new();
    conflict_specs(name, source)
        .into_iter()
        .map(|spec| parse_dep_spec(&spec).name)
        .filter(|conflict| seen.insert(conflict.clone()))
        .collect()
}

/// What: Get priority value for dependency status (lower = more urgent).
///
/// Inputs:
/// - `status`: Dependency status to get priority for.
///
/// Output:
/// - Returns a numeric priority where lower numbers indicate higher urgency.
///
/// Details:
/// - Priority order: Conflict (0) < Missing (1) < `ToInstall` (2) < `ToUpgrade` (3) < Installed (4).
const fn dependency_priority(status: &DependencyStatus) -> u8 {
    status.priority()
}

/// What: Whether a parsed conflict applies to an installed package or a root of the transaction.
///
/// Inputs:
/// - `conflict_name`: Package name from the conflict spec.
/// - `conflict_req`: Version constraint from the spec (`<1`), or empty.
/// - `host`: Installed packages.
/// - `roots`: Packages being resolved.
///
/// Output:
/// - `true` when the conflict holds for an installed package or a root.
///
/// Details:
/// - Installed: an unknown installed version counts as conflicting (conservative).
/// - Root: an empty `PackageRef.version` counts as conflicting (conservative).
/// - Unversioned conflicts behave as in 0.3.0.
fn conflict_applies(
    conflict_name: &str,
    conflict_req: &str,
    host: &HostState,
    roots: &[PackageRef],
) -> bool {
    let installed_hit = host.is_installed(conflict_name)
        && (conflict_req.is_empty()
            || host
                .installed_version(conflict_name)
                .is_none_or(|version| version_satisfies(&version, conflict_req)));
    installed_hit
        || roots.iter().any(|root| {
            root.name == conflict_name
                && (conflict_req.is_empty()
                    || root.version.is_empty()
                    || version_satisfies(&root.version, conflict_req))
        })
}

/// What: Conflicts declared by the root packages that hold on this host.
///
/// Inputs:
/// - `packages`: Root packages.
/// - `specs`: Conflict specs per root package, in the same order.
/// - `host`: Installed packages.
///
/// Output:
/// - `(root name, Conflict entry)` for every applying conflict, in order.
///
/// Details:
/// - Versioned conflicts (`foo<1`) are checked through [`conflict_applies`].
fn root_conflicts<'p>(
    packages: &'p [PackageRef],
    specs: &[Vec<String>],
    host: &HostState,
) -> Vec<(&'p str, Dependency)> {
    let mut applying = Vec::new();
    for (package, specs) in packages.iter().zip(specs) {
        for spec in specs {
            let parsed = parse_dep_spec(spec);
            if !conflict_applies(&parsed.name, &parsed.version_req, host, packages) {
                continue;
            }
            let dep = Dependency {
                name: parsed.name,
                version_req: String::new(),
                status: DependencyStatus::Conflict {
                    reason: format!("Conflicts with {}", package.name),
                },
                source: DependencySource::Local,
                required_by: vec![package.name.clone()],
                depends_on: Vec::new(),
                is_core: false,
                is_system: false,
            };
            applying.push((package.name.as_str(), dep));
        }
    }
    applying
}

/// What: Strip the pkgrel from a requirement, keeping its operator.
///
/// Inputs:
/// - `requirement`: Operator and version, such as `>=1.0-2`.
///
/// Output:
/// - The release-less requirement (`>=1.0`); unchanged when there is no pkgrel.
///
/// Details:
/// - The pkgrel follows the last `-` of the version, as in libalpm `parseEVR`.
fn release_less_requirement(requirement: &str) -> String {
    let version_start = requirement
        .find(|c: char| !matches!(c, '<' | '>' | '='))
        .unwrap_or(requirement.len());
    let (operator, version) = requirement.split_at(version_start);
    version.rsplit_once('-').map_or_else(
        || requirement.to_string(),
        |(pkgver, _)| format!("{operator}{pkgver}"),
    )
}

/// What: Whether a set of requirements has a common satisfying version.
///
/// Inputs:
/// - `requirements`: Operator-and-version requirements.
///
/// Output:
/// - `true` when the folded interval is non-empty.
///
/// Details:
/// - Uses the graph interval algebra (`intersect_requirement`).
fn requirements_compatible<'a>(requirements: impl IntoIterator<Item = &'a str>) -> bool {
    requirements
        .into_iter()
        .try_fold(
            DependencyConstraintRange::default(),
            |range, requirement| intersect_requirement(&range, requirement),
        )
        .is_some()
}

/// What: Describe the requirements on one dependency when they contradict each other.
///
/// Inputs:
/// - `name`: Dependency name (for diagnostics).
/// - `requirements`: `(version_req, parent)` pairs collected during resolution.
///
/// Output:
/// - `Some((">=2 (r1), <2 (r2)", ["bar>=2", "bar<2"]))` when no version satisfies all of
///   them, with the well-formed specs for a `pacman -T` check; `None` otherwise.
///
/// Details:
/// - Malformed requirements are skipped (debug log) so garbage cannot create a conflict.
/// - Pairs are sorted by parent, then requirement, so the answer and text do not depend on
///   input order.
/// - The full fold being empty is not enough: a release-less provide (`bar=1.0`) satisfies
///   `>=1.0-2` and `<=1.0-1` at once, so the release-less projection must be empty too.
fn incompatible_requirement_list(
    name: &str,
    requirements: &[(String, String)],
) -> Option<(String, Vec<String>)> {
    let mut usable: Vec<&(String, String)> = requirements
        .iter()
        .filter(|(requirement, parent)| {
            let well_formed =
                intersect_requirement(&DependencyConstraintRange::default(), requirement).is_some();
            if !well_formed {
                tracing::debug!(
                    dependency = name,
                    parent = parent.as_str(),
                    requirement = requirement.as_str(),
                    "skipping malformed version requirement"
                );
            }
            well_formed
        })
        .collect();
    usable.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    usable.dedup();
    let distinct: HashSet<&str> = usable
        .iter()
        .map(|(requirement, _)| requirement.as_str())
        .collect();
    if distinct.len() < 2 || requirements_compatible(usable.iter().map(|(r, _)| r.as_str())) {
        return None;
    }
    let projected: Vec<String> = usable
        .iter()
        .map(|(requirement, _)| release_less_requirement(requirement))
        .collect();
    if requirements_compatible(projected.iter().map(String::as_str)) {
        return None;
    }
    let list = usable
        .iter()
        .map(|(requirement, parent)| format!("{requirement} ({parent})"))
        .collect::<Vec<_>>()
        .join(", ");
    let specs = distinct
        .iter()
        .map(|requirement| format!("{name}{requirement}"))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    Some((list, specs))
}

/// What: Mark dependencies whose requirements from different parents contradict each other.
///
/// Inputs:
/// - `deps`: Merged dependency map.
/// - `requirements`: Dependency name → `(version_req, parent)` pairs.
/// - `conflicts`: Conflicting names; contradicted dependencies are appended if absent.
///
/// Output:
/// - Sets `Conflict { "Incompatible version requirements: ..." }` on contradicted entries that
///   are not already a conflict.
///
/// Details:
/// - `BTreeMap` iteration keeps `conflicts` deterministic. `version_req` stays as merged.
/// - Different installed packages can provide different versions of one virtual dependency
///   (`java-runtime=17` and `java-runtime=27`), so contradictions are confirmed with one
///   batched `pacman -T`: when pacman satisfies every spec, the dependency is not a
///   conflict. Without an answer (no pacman, failure) the contradiction stands.
fn mark_incompatible_requirements(
    deps: &mut HashMap<String, Dependency>,
    requirements: &BTreeMap<String, Vec<(String, String)>>,
    conflicts: &mut Vec<String>,
) {
    let candidates: Vec<(&String, String, Vec<String>)> = requirements
        .iter()
        .filter_map(|(name, pairs)| {
            incompatible_requirement_list(name, pairs).map(|(list, specs)| (name, list, specs))
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    let all_specs: Vec<String> = candidates
        .iter()
        .flat_map(|(_, _, specs)| specs.iter().cloned())
        .collect();
    let deptest = run_deptest(&all_specs);
    for (name, list, specs) in candidates {
        if specs
            .iter()
            .all(|spec| deptest.satisfied(spec) == Some(true))
        {
            tracing::debug!(
                dependency = name.as_str(),
                "installed providers satisfy every version requirement"
            );
            continue;
        }
        let Some(entry) = deps.get_mut(name) else {
            continue;
        };
        if !matches!(entry.status, DependencyStatus::Conflict { .. }) {
            entry.status = DependencyStatus::Conflict {
                reason: format!("Incompatible version requirements: {list}"),
            };
        }
        if !conflicts.contains(name) {
            conflicts.push(name.clone());
        }
    }
}

/// What: Merge a dependency into the dependency map.
///
/// Inputs:
/// - `dep`: Dependency to merge.
/// - `parent_name`: Name of the package that requires this dependency.
/// - `status_of`: Status of a dependency name for a version requirement.
/// - `deps`: Mutable reference to the dependency map to update.
///
/// Output:
/// - Updates the `deps` map with the merged dependency.
///
/// Details:
/// - Merges status (keeps worst), version requirements (keeps more restrictive), and `required_by` lists.
fn merge_dependency(
    dep: &Dependency,
    parent_name: &str,
    status_of: impl Fn(&str, &str) -> DependencyStatus,
    deps: &mut HashMap<String, Dependency>,
) {
    let dep_name = dep.name.clone();

    // Check if dependency already exists and get its current state
    let needs_required_by_update = deps
        .get(&dep_name)
        .is_none_or(|e| !e.required_by.contains(&parent_name.to_string()));

    // Update or create dependency entry
    let entry = deps.entry(dep_name.clone()).or_insert_with(|| Dependency {
        name: dep_name.clone(),
        version_req: dep.version_req.clone(),
        status: dep.status.clone(),
        source: dep.source.clone(),
        required_by: vec![parent_name.to_string()],
        depends_on: Vec::new(),
        is_core: dep.is_core,
        is_system: dep.is_system,
    });

    // Update required_by (add the parent if not already present)
    if needs_required_by_update {
        entry.required_by.push(parent_name.to_string());
    }

    // Merge status (keep worst)
    // But never overwrite a Conflict status - conflicts take precedence
    if !matches!(entry.status, DependencyStatus::Conflict { .. }) {
        let existing_priority = dependency_priority(&entry.status);
        let new_priority = dependency_priority(&dep.status);
        if new_priority < existing_priority {
            entry.status = dep.status.clone();
        }
    }

    // Merge version requirements (keep more restrictive)
    // But never overwrite a Conflict status - conflicts take precedence
    if !dep.version_req.is_empty() && dep.version_req != entry.version_req {
        // If entry is already a conflict, don't overwrite it with dependency status
        if matches!(entry.status, DependencyStatus::Conflict { .. }) {
            // Still update version if needed, but keep conflict status
            if entry.version_req.is_empty() {
                entry.version_req.clone_from(&dep.version_req);
            }
            return;
        }

        if entry.version_req.is_empty() {
            entry.version_req.clone_from(&dep.version_req);
        } else {
            // Check which version requirement is more restrictive
            let existing_status = status_of(&entry.name, &entry.version_req);
            let new_status = status_of(&entry.name, &dep.version_req);
            let existing_req_priority = dependency_priority(&existing_status);
            let new_req_priority = dependency_priority(&new_status);

            if new_req_priority < existing_req_priority {
                entry.version_req.clone_from(&dep.version_req);
                entry.status = new_status;
            }
        }
    }
}

/// Dependency resolver for batch package operations.
///
/// Provides a high-level API for resolving dependencies for multiple packages,
/// handling batch operations, conflict detection, and dependency merging.
pub struct DependencyResolver {
    /// Resolver configuration.
    config: ResolverConfig,
}

impl DependencyResolver {
    /// What: Create a new dependency resolver with default configuration.
    ///
    /// Inputs:
    /// - (none)
    ///
    /// Output:
    /// - Returns a new `DependencyResolver` with default configuration.
    ///
    /// Details:
    /// - Uses `ResolverConfig::default()` for configuration.
    /// - Default config: direct dependencies only, no optional/make/check deps, no AUR checking.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use arch_toolkit::deps::DependencyResolver;
    ///
    /// let resolver = DependencyResolver::new();
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: ResolverConfig::default(),
        }
    }

    /// What: Create a resolver with custom configuration.
    ///
    /// Inputs:
    /// - `config`: Custom resolver configuration.
    ///
    /// Output:
    /// - Returns a new `DependencyResolver` with the provided configuration.
    ///
    /// Details:
    /// - Allows customization of dependency resolution behavior.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use arch_toolkit::deps::DependencyResolver;
    /// use arch_toolkit::types::dependency::ResolverConfig;
    ///
    /// let config = ResolverConfig {
    ///     include_optdepends: true,
    ///     include_makedepends: false,
    ///     include_checkdepends: false,
    ///     max_depth: 0,
    ///     pkgbuild_cache: None,
    ///     check_aur: false,
    /// };
    /// let resolver = DependencyResolver::with_config(config);
    /// ```
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // ResolverConfig contains function pointer, can't be const
    pub fn with_config(config: ResolverConfig) -> Self {
        Self { config }
    }

    /// What: Resolve a bounded deterministic dependency graph through injected `.SRCINFO` metadata.
    ///
    /// Inputs:
    /// - `packages`: Root package references to expand.
    /// - `provider`: Mockable metadata provider returning verified raw `.SRCINFO` text.
    /// - `graph_config`: Explicit graph depth, node, timeout, and batch-concurrency bounds.
    ///
    /// Output:
    /// - Returns a graph with lexical nodes/edges and non-fatal structured diagnostics.
    ///
    /// # Errors
    ///
    /// Returns `Err(ArchToolkitError::InvalidInput)` when node, timeout, or provider batch bounds
    /// are zero.
    ///
    /// Details:
    /// - This additive path preserves `resolve` as the synchronous direct-only host resolver.
    /// - It is available with `deps` alone and does not execute helpers, pacman, or network I/O.
    /// - Metadata is cached only for this call; rendering is available separately through
    ///   `DependencyGraphResolution::render_tree`.
    pub fn resolve_graph<P: DependencyMetadataProvider>(
        &self,
        packages: &[PackageRef],
        provider: &P,
        graph_config: DependencyGraphConfig,
    ) -> Result<DependencyGraphResolution> {
        resolve_dependency_graph(
            packages,
            provider,
            graph_config,
            self.config.include_optdepends,
            self.config.include_makedepends,
            self.config.include_checkdepends,
        )
    }

    /// What: Resolve dependencies for a list of packages.
    ///
    /// Inputs:
    /// - `packages`: Slice of `PackageRef` records to resolve dependencies for.
    ///
    /// Output:
    /// - Returns `Ok(DependencyResolution)` with resolved dependencies, conflicts, and missing packages.
    /// - Returns `Err(ArchToolkitError)` if resolution fails.
    ///
    /// Details:
    /// - Resolves ONLY direct dependencies (non-recursive) for each package.
    /// - Merges duplicates by name, retaining the most severe status across all requesters.
    /// - Detects conflicts between packages being installed and already installed packages.
    /// - Sorts dependencies by priority (conflicts first, then missing, then to-install, then installed).
    /// - Uses batch fetching for official packages to reduce pacman command overhead; a failed
    ///   batch falls back to per-package queries.
    /// - `include_optdepends`, `include_makedepends` and `include_checkdepends` add those
    ///   categories where the source lists them: optional deps from pacman and AUR helpers,
    ///   make/check deps from AUR helper `-Si` output and cached PKGBUILDs.
    ///
    /// # Errors
    ///
    /// Returns `Err(ArchToolkitError::Parse)` if pacman commands fail or output cannot be parsed.
    /// Returns `Err(ArchToolkitError::PackageNotFound)` if required packages are not found.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use arch_toolkit::deps::DependencyResolver;
    /// use arch_toolkit::{PackageRef, PackageSource};
    ///
    /// let resolver = DependencyResolver::new();
    /// let packages = vec![
    ///     PackageRef {
    ///         name: "firefox".into(),
    ///         version: "121.0".into(),
    ///         source: PackageSource::Official {
    ///             repo: "extra".into(),
    ///             arch: "x86_64".into(),
    ///         },
    ///     },
    /// ];
    ///
    /// let result = resolver.resolve(&packages)?;
    /// println!("Found {} dependencies", result.dependencies.len());
    /// # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
    /// ```
    pub fn resolve(
        &self,
        packages: &[PackageRef],
    ) -> Result<crate::types::dependency::DependencyResolution> {
        use crate::types::dependency::DependencyResolution;

        if packages.is_empty() {
            tracing::warn!("No packages provided for dependency resolution");
            return Ok(DependencyResolution::default());
        }

        let mut deps: HashMap<String, Dependency> = HashMap::new();
        let mut conflicts: Vec<String> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        let mut requirements: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

        let (host, roots) = HostState::load_during(|| fetch_root_info(packages, &self.config));
        let (conflict_specs, depends): (Vec<_>, Vec<_>) = roots
            .into_iter()
            .map(|root| (root.conflicts, root.depends))
            .unzip();
        let root_conflicts = root_conflicts(packages, &conflict_specs, &host);

        // Resolve ONLY direct dependencies (non-recursive)
        // This is faster and avoids resolving transitive dependencies which can be slow and error-prone
        let depends: Vec<_> = packages
            .iter()
            .zip(depends)
            .map(|(package, specs)| specs.map(|specs| relevant_specs(&specs, &package.name)))
            .collect();
        let facts = host.facts(&depends.iter().flatten().flatten().cloned().collect());

        for (parent, dep) in &root_conflicts {
            if !conflicts.contains(&dep.name) {
                conflicts.push(dep.name.clone());
            }
            merge_dependency(dep, parent, |name, req| facts.status(name, req), &mut deps);
        }
        for (package, specs) in packages.iter().zip(depends) {
            let specs = match specs {
                Ok(specs) => specs,
                Err(reason) => {
                    tracing::warn!(
                        "  Failed to resolve dependencies for {}: {reason}",
                        package.name
                    );
                    if !missing.contains(&package.name) {
                        missing.push(package.name.clone());
                    }
                    continue;
                }
            };
            tracing::debug!("  Found {} dependencies for {}", specs.len(), package.name);
            for (name, version_req) in specs {
                let dep = dependency_record(name, version_req, &package.name, &facts);
                if matches!(dep.status, DependencyStatus::Missing) && !missing.contains(&dep.name) {
                    missing.push(dep.name.clone());
                }
                if !dep.version_req.is_empty() {
                    requirements
                        .entry(dep.name.clone())
                        .or_default()
                        .push((dep.version_req.clone(), package.name.clone()));
                }
                merge_dependency(
                    &dep,
                    &package.name,
                    |name, req| facts.status(name, req),
                    &mut deps,
                );
            }
        }

        mark_incompatible_requirements(&mut deps, &requirements, &mut conflicts);

        let mut result: Vec<Dependency> = deps.into_values().collect();
        tracing::info!("Total unique dependencies found: {}", result.len());

        // Sort dependencies: conflicts first, then missing, then to-install, then installed
        result.sort_by(|a, b| {
            let priority_a = dependency_priority(&a.status);
            let priority_b = dependency_priority(&b.status);
            priority_a
                .cmp(&priority_b)
                .then_with(|| a.name.cmp(&b.name))
        });

        Ok(DependencyResolution {
            dependencies: result,
            conflicts,
            missing,
        })
    }
}

impl Default for DependencyResolver {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::dependency::DependencyStatus;

    #[test]
    fn test_should_filter_dependency() {
        assert!(should_filter_dependency("libfoo.so", "package"));
        assert!(should_filter_dependency("libfoo.so.1", "package"));
        assert!(should_filter_dependency("libfoo.so=1", "package"));
        assert!(should_filter_dependency("package", "package")); // self-reference
        assert!(!should_filter_dependency("glibc", "package"));
        assert!(!should_filter_dependency("firefox", "package"));
    }

    #[test]
    fn test_determine_status_not_installed() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        let installed = HashSet::new();
        let provided = HashSet::new();
        let upgradable = HashSet::new();

        let status = determine_status("nonexistent", "", &installed, &provided, &upgradable);
        assert!(matches!(status, DependencyStatus::ToInstall));
    }

    /// What: Build a `(version_req, parent)` list for requirement tests.
    ///
    /// Inputs:
    /// - `pairs`: `(requirement, parent)` string pairs.
    ///
    /// Output:
    /// - Owned pairs.
    ///
    /// Details:
    /// - None.
    fn requirement_pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(requirement, parent)| ((*requirement).to_string(), (*parent).to_string()))
            .collect()
    }

    #[test]
    /// What: AST-14: malformed requirements never create a conflict.
    ///
    /// Inputs:
    /// - `~1` (r1) next to `>=2` (r2).
    ///
    /// Output:
    /// - No incompatibility.
    ///
    /// Details:
    /// - `~1` has no supported operator and is skipped.
    fn ast14_malformed_requirement_is_skipped() {
        let pairs = requirement_pairs(&[("~1", "r1"), (">=2", "r2")]);
        assert_eq!(incompatible_requirement_list("bar", &pairs), None);
    }

    #[test]
    /// What: AST-14: `=1.0` and `>=1.0-1` are compatible.
    ///
    /// Inputs:
    /// - `=1.0` (r1), `>=1.0-1` (r2).
    ///
    /// Output:
    /// - No incompatibility (vercmp `1.0 1.0-1` = 0, inclusive).
    ///
    /// Details:
    /// - None.
    fn ast14_pkgver_only_equality_is_compatible() {
        let pairs = requirement_pairs(&[("=1.0", "r1"), (">=1.0-1", "r2")]);
        assert_eq!(incompatible_requirement_list("bar", &pairs), None);
    }

    #[test]
    /// What: AST-14: contradiction text is sorted by parent, independent of input order.
    ///
    /// Inputs:
    /// - `<2` (r2) and `>=2` (r1) in both orders.
    ///
    /// Output:
    /// - `">=2 (r1), <2 (r2)"`.
    ///
    /// Details:
    /// - None.
    fn ast14_incompatible_list_is_order_independent() {
        let forward = requirement_pairs(&[(">=2", "r1"), ("<2", "r2")]);
        let reverse = requirement_pairs(&[("<2", "r2"), (">=2", "r1")]);
        let expected = Some((
            ">=2 (r1), <2 (r2)".to_string(),
            vec!["bar<2".to_string(), "bar>=2".to_string()],
        ));
        assert_eq!(incompatible_requirement_list("bar", &forward), expected);
        assert_eq!(incompatible_requirement_list("bar", &reverse), expected);
    }

    #[test]
    /// What: Release-less projection keeps the operator and epoch.
    ///
    /// Inputs:
    /// - Requirements with and without pkgrel.
    ///
    /// Output:
    /// - pkgrel removed only when present.
    ///
    /// Details:
    /// - None.
    fn release_less_requirement_strips_pkgrel() {
        assert_eq!(release_less_requirement(">=1.0-2"), ">=1.0");
        assert_eq!(release_less_requirement("<=1:2.0-1"), "<=1:2.0");
        assert_eq!(release_less_requirement("=1.0"), "=1.0");
    }

    #[test]
    /// What: AST-14: a contradicted entry becomes a conflict and is listed once.
    ///
    /// Inputs:
    /// - `bar` with `>=2` (r1) and `<2` (r2); `bar` already listed in `conflicts`.
    ///
    /// Output:
    /// - Status `Conflict`, `conflicts == ["bar"]`.
    ///
    /// Details:
    /// - Fake `pacman -T` reports both specs unsatisfied, so the contradiction stands; one
    ///   batched call is made.
    #[cfg(unix)]
    fn ast14_mark_incompatible_requirements_sets_conflict() {
        let tools = crate::test_support::FakeTools::new();
        tools.canned(
            "pacman",
            &[(
                "-T bar<2 bar>=2",
                crate::test_support::FakeReply::new(127, "bar<2\nbar>=2\n", ""),
            )],
            &crate::test_support::FakeReply::fail(1, "unexpected\n"),
        );
        let _path_guard = tools.isolate_path();
        let mut deps = HashMap::new();
        deps.insert(
            "bar".to_string(),
            Dependency {
                name: "bar".to_string(),
                version_req: ">=2".to_string(),
                status: DependencyStatus::ToInstall,
                source: DependencySource::Local,
                required_by: vec!["r1".to_string(), "r2".to_string()],
                depends_on: Vec::new(),
                is_core: false,
                is_system: false,
            },
        );
        let mut requirements = BTreeMap::new();
        requirements.insert(
            "bar".to_string(),
            requirement_pairs(&[(">=2", "r1"), ("<2", "r2")]),
        );
        let mut conflicts = vec!["bar".to_string()];
        mark_incompatible_requirements(&mut deps, &requirements, &mut conflicts);
        assert_eq!(tools.invocation_count("pacman"), 1);
        assert_eq!(conflicts, vec!["bar".to_string()]);
        assert_eq!(
            deps.get("bar").map(|dep| dep.status.clone()),
            Some(DependencyStatus::Conflict {
                reason: "Incompatible version requirements: >=2 (r1), <2 (r2)".to_string()
            })
        );
        assert_eq!(
            deps.get("bar").map(|dep| dep.version_req.as_str()),
            Some(">=2")
        );
    }

    #[test]
    fn test_dependency_priority() {
        assert_eq!(
            dependency_priority(&DependencyStatus::Conflict {
                reason: "test".to_string(),
            }),
            0
        );
        assert_eq!(dependency_priority(&DependencyStatus::Missing), 1);
        assert_eq!(dependency_priority(&DependencyStatus::ToInstall), 2);
        assert_eq!(
            dependency_priority(&DependencyStatus::ToUpgrade {
                current: "1.0".to_string(),
                required: "2.0".to_string(),
            }),
            3
        );
        assert_eq!(
            dependency_priority(&DependencyStatus::Installed {
                version: "1.0".to_string(),
            }),
            4
        );
    }

    #[test]
    fn test_dependency_resolver_new() {
        let resolver = DependencyResolver::new();
        // Just verify it can be created
        assert!(matches!(resolver.config.max_depth, 0));
    }

    #[test]
    fn test_dependency_resolver_with_config() {
        let config = ResolverConfig {
            include_optdepends: true,
            include_makedepends: true,
            include_checkdepends: true,
            max_depth: 2,
            pkgbuild_cache: None,
            check_aur: true,
        };
        let resolver = DependencyResolver::with_config(config);
        assert_eq!(resolver.config.max_depth, 2);
        assert!(resolver.config.include_optdepends);
        assert!(resolver.config.check_aur);
    }

    #[test]
    fn test_dependency_resolver_resolve_empty() {
        let resolver = DependencyResolver::new();
        let result = resolver
            .resolve(&[])
            .expect("resolve should succeed for empty packages");
        assert_eq!(result.dependencies.len(), 0);
        assert_eq!(result.conflicts.len(), 0);
        assert_eq!(result.missing.len(), 0);
    }

    // Integration tests that require pacman - these are ignored by default
    #[test]
    #[ignore = "Requires pacman to be available"]
    fn test_dependency_resolver_resolve_integration() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        let resolver = DependencyResolver::new();
        let packages = vec![PackageRef {
            name: "pacman".to_string(),
            version: "6.1.0".to_string(),
            source: PackageSource::Official {
                repo: "core".to_string(),
                arch: "x86_64".to_string(),
            },
        }];

        if let Ok(result) = resolver.resolve(&packages) {
            // Should find some dependencies for pacman
            println!("Found {} dependencies", result.dependencies.len());
            assert!(!result.dependencies.is_empty());
        }
    }

    /// What: T-AST16-6, `resolve` returns when the AUR helper stalls.
    ///
    /// Inputs:
    /// - Fake `pacman` (empty system), `paru` answering `--version` but sleeping on `-Si`,
    ///   no `yay`, deadline 300 ms.
    ///
    /// Output:
    /// - `Ok` within 10 s with no dependencies.
    ///
    /// Details:
    /// - Before the runner the call never returned.
    #[cfg(unix)]
    #[test]
    fn resolve_returns_when_helper_stalls() {
        use crate::test_support::{FakeReply, FakeTools};
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[("-Qq", FakeReply::ok(""))],
            &FakeReply::fail(1, ""),
        );
        tools.script(
            "paru",
            r#"[ "$1" = --version ] && { echo paru; exit 0; }; exec sleep 3600"#,
        );
        let _path = tools.isolate_path();
        let _timeout = crate::process::override_timeouts(std::time::Duration::from_millis(300));
        let started = std::time::Instant::now();
        let resolution = DependencyResolver::new()
            .resolve(&[PackageRef::aur("stalled", "1-1")])
            .expect("resolve");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert!(resolution.dependencies.is_empty());
    }
    /// `(include_optdepends, include_makedepends, include_checkdepends, expected names)` rows.
    #[cfg(unix)]
    const CATEGORY_TABLE: &[(bool, bool, bool, &[&str])] = &[
        (false, false, false, &["glibc"]),
        (false, true, false, &["cmake", "glibc"]),
        (false, false, true, &["check", "glibc"]),
        (true, false, false, &["cups", "glibc"]),
        (true, true, true, &["check", "cmake", "cups", "glibc"]),
    ];

    /// What: Fake tools for an empty system without AUR helpers.
    ///
    /// Inputs:
    /// - `extra`: Additional canned `pacman` replies.
    ///
    /// Output:
    /// - Fake tool directory (keep it alive while resolving).
    ///
    /// Details:
    /// - `-Qq` answers no installed packages; everything else fails.
    #[cfg(unix)]
    fn empty_system(
        extra: &[(&str, crate::test_support::FakeReply)],
    ) -> crate::test_support::FakeTools {
        use crate::test_support::{FakeReply, FakeTools};
        let tools = FakeTools::new();
        let mut replies = vec![("-Qq", FakeReply::ok(""))];
        replies.extend(extra.iter().cloned());
        tools.canned("pacman", &replies, &FakeReply::fail(1, ""));
        tools
    }

    /// What: Resolve one package with the given category flags.
    ///
    /// Inputs:
    /// - `package`: Root package.
    /// - `flags`: `(optdepends, makedepends, checkdepends)`.
    /// - `pkgbuild`: Cached PKGBUILD returned for every name, if any.
    ///
    /// Output:
    /// - Sorted dependency names.
    ///
    /// Details:
    /// - Runs against whatever fake `PATH` the caller isolated.
    #[cfg(unix)]
    fn resolved_names(
        package: &PackageRef,
        flags: (bool, bool, bool),
        pkgbuild: Option<&'static str>,
    ) -> Vec<String> {
        let config = ResolverConfig {
            include_optdepends: flags.0,
            include_makedepends: flags.1,
            include_checkdepends: flags.2,
            pkgbuild_cache: pkgbuild.map(|text| {
                Box::new(move |_: &str| Some(text.to_string()))
                    as Box<dyn Fn(&str) -> Option<String> + Send + Sync>
            }),
            ..ResolverConfig::default()
        };
        let resolution = DependencyResolver::with_config(config)
            .resolve(std::slice::from_ref(package))
            .expect("resolve");
        let mut names: Vec<String> = resolution
            .dependencies
            .into_iter()
            .map(|dep| dep.name)
            .collect();
        names.sort();
        names
    }

    /// What: T-AST21-1, PKGBUILD fallback honors the category flags.
    ///
    /// Inputs:
    /// - AUR `aurx` with a cached PKGBUILD listing all four categories; no helpers.
    ///
    /// Output:
    /// - Each flag adds its category; defaults give `depends` only.
    ///
    /// Details:
    /// - Expected sets follow makepkg array semantics of the fixture. Before AST-21 the flags
    ///   were ignored.
    #[cfg(unix)]
    #[test]
    fn ast21_pkgbuild_fallback_honors_categories() {
        let tools = empty_system(&[]);
        let _path = tools.isolate_path();
        let pkgbuild = "depends=('glibc')\nmakedepends=('cmake')\ncheckdepends=('check')\noptdepends=('cups: printing support')\n";
        for (opt, make, check, expected) in CATEGORY_TABLE {
            let names = resolved_names(
                &PackageRef::aur("aurx", "1-1"),
                (*opt, *make, *check),
                Some(pkgbuild),
            );
            assert_eq!(names, *expected, "flags {opt} {make} {check}");
        }
    }

    /// What: T-AST21-2, official optional dependencies from `pacman -Si`.
    ///
    /// Inputs:
    /// - Official `foo` whose batched `-Si` record has `Depends On : bar` and two optional deps,
    ///   one marked `[installed]`.
    ///
    /// Output:
    /// - Default `{bar}`; with `include_optdepends` `{bar, gd, perl}`.
    ///
    /// Details:
    /// - Record format of the host `pacman -Si glibc` output.
    #[cfg(unix)]
    #[test]
    fn ast21_official_optdepends() {
        use crate::test_support::FakeReply;
        let record = "Repository      : core\nName            : foo\nDepends On      : bar\nOptional Deps   : gd: for memusagestat\n                  perl: for mtrace [installed]\nConflicts With  : None\n";
        let tools = empty_system(&[("-Si foo", FakeReply::ok(record))]);
        let _path = tools.isolate_path();
        let foo = PackageRef {
            name: "foo".to_string(),
            version: "1-1".to_string(),
            source: PackageSource::Official {
                repo: "core".to_string(),
                arch: "x86_64".to_string(),
            },
        };
        assert_eq!(resolved_names(&foo, (false, false, false), None), ["bar"]);
        assert_eq!(
            resolved_names(&foo, (true, false, false), None),
            ["bar", "gd", "perl"]
        );
    }

    /// What: T-AST21-3, helper `-Si` make/check/optional deps honor the flags.
    ///
    /// Inputs:
    /// - Fake `paru` answering `-Si aurx` with all four fields.
    ///
    /// Output:
    /// - Same selections as T-AST21-1.
    ///
    /// Details:
    /// - Field names follow paru/yay AUR `-Si` output.
    #[cfg(unix)]
    #[test]
    fn ast21_helper_categories() {
        let tools = empty_system(&[]);
        tools.script(
            "paru",
            r#"[ "$1" = --version ] && { echo paru; exit 0; }
[ "$1" = -Si ] && { printf 'Repository      : aur\nName            : aurx\nDepends On      : glibc\nOptional Deps   : cups: printing support\nMake Deps       : cmake\nCheck Deps      : check\n'; exit 0; }
exit 1"#,
        );
        let _path = tools.isolate_path();
        for (opt, make, check, expected) in CATEGORY_TABLE {
            let names =
                resolved_names(&PackageRef::aur("aurx", "1-1"), (*opt, *make, *check), None);
            assert_eq!(names, *expected, "flags {opt} {make} {check}");
        }
    }

    /// What: T-W1D1, a failed `pacman -Si` chunk does not drop later chunks.
    ///
    /// Inputs:
    /// - 51 names; the first 50-name chunk fails, `-Si n50` succeeds.
    ///
    /// Output:
    /// - The result contains `n50`.
    ///
    /// Details:
    /// - Before the fix the loop stopped at the first failed chunk.
    #[cfg(unix)]
    #[test]
    fn batch_continues_after_failed_chunk() {
        use crate::test_support::FakeReply;
        let names: Vec<String> = (0..=50).map(|i| format!("n{i:02}")).collect();
        let first_chunk = format!("-Si {}", names[..50].join(" "));
        let tools = empty_system(&[
            (
                first_chunk.as_str(),
                FakeReply::fail(1, "error: package 'n07' was not found\n"),
            ),
            (
                "-Si n50",
                FakeReply::ok("Name            : n50\nDepends On      : x\n"),
            ),
        ]);
        let _path = tools.isolate_path();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let result = batch_fetch_official_deps(&refs);
        assert_eq!(result.get("n50"), Some(&vec!["x".to_string()]));
    }

    /// `-Si` record of the fake official package `name` depending on `depends`.
    #[cfg(unix)]
    fn sync_record(name: &str, depends: &str) -> String {
        format!(
            "Repository      : extra\nName            : {name}\nDepends On      : {depends}\nConflicts With  : old<2\n\n"
        )
    }

    /// Official root package from `extra`.
    #[cfg(unix)]
    fn official(name: &str) -> PackageRef {
        PackageRef {
            name: name.to_string(),
            version: "1-1".to_string(),
            source: PackageSource::Official {
                repo: "extra".to_string(),
                arch: "x86_64".to_string(),
            },
        }
    }

    /// Resolution as `(name, version_req, status, source, required_by)` rows plus lists.
    #[cfg(unix)]
    fn resolution_text(names: &[&str]) -> String {
        let roots: Vec<PackageRef> = names.iter().map(|name| official(name)).collect();
        let resolution = DependencyResolver::new().resolve(&roots).expect("resolve");
        let mut text = String::new();
        for dep in &resolution.dependencies {
            use std::fmt::Write as _;
            let _ = writeln!(
                text,
                "{}{} {:?} {:?} {}",
                dep.name,
                dep.version_req,
                dep.status,
                dep.source,
                dep.required_by.join(",")
            );
        }
        text + &format!(
            "conflicts {:?} missing {:?}",
            resolution.conflicts, resolution.missing
        )
    }

    /// What: Replies of a host with every status and source the resolver distinguishes.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Canned per-name replies, without the batched queries.
    ///
    /// Details:
    /// - `lib` is installed and upgradable, `own` is installed but in no repository, `virt` is
    ///   provided, `new` is only in a repository, `gone` nowhere, `old` 1-1 is installed.
    #[cfg(unix)]
    fn single_replies() -> Vec<(&'static str, crate::test_support::FakeReply)> {
        use crate::test_support::FakeReply;
        let ok = FakeReply::ok;
        let unknown =
            |name: &str| FakeReply::fail(1, &format!("error: package '{name}' was not found\n"));
        let entry = |repo: &str, version: &str| {
            FakeReply::ok(&format!(
                "Repository      : {repo}\nVersion         : {version}\n"
            ))
        };
        vec![
            ("-Qq", ok("lib\nold\nown\n")),
            ("-Qu", ok("lib 1-1 -> 2-1\n")),
            ("-Q lib", ok("lib 1-1\n")),
            ("-Q old", ok("old 1-1\n")),
            ("-Q own", ok("own 5-1\n")),
            ("-Q virt", ok("provider 9-1\n")),
            ("-Si a", ok(&sync_record("a", "lib own virt>=3 gone"))),
            ("-Si b", ok(&sync_record("b", "lib>=4 new"))),
            ("-Si ghost", unknown("ghost")),
            ("-Si lib", entry("Core", "2-1")),
            ("-Si new", entry("extra", "7-1")),
            ("-Si own", unknown("own")),
            ("-Si virt", unknown("virt")),
            ("-Si gone", unknown("gone")),
            ("-T gone", FakeReply::new(127, "gone\n", "")),
            ("-T new", FakeReply::new(127, "new\n", "")),
            ("-T lib>=4", FakeReply::new(127, "lib>=4\n", "")),
            ("-T virt virt>=3", ok("")),
        ]
    }

    /// Resolution of `a`, `ghost` and `b` against [`single_replies`].
    ///
    /// A dependency lists its first parent twice; callers have seen that since 0.3.0.
    #[cfg(unix)]
    const MIXED_RESOLUTION: &str = r#"old Conflict { reason: "Conflicts with a" } Local a,a,b
gone ToInstall Aur a,a
new ToInstall Official { repo: "extra" } b,b
lib>=4 ToUpgrade { current: "1-1", required: "2-1" } Official { repo: "core" } a,a,b
own Installed { version: "5-1" } Local a,a
virt>=3 Installed { version: "installed" } Aur a,a
conflicts ["old"] missing ["ghost"]"#;

    /// What: Every status and source comes out of a fixed number of pacman calls.
    ///
    /// Inputs:
    /// - Roots `a`, `ghost` (unknown) and `b`; batched `-Q`, `-Sl`, `-Si` and `-T` answers.
    ///
    /// Output:
    /// - [`MIXED_RESOLUTION`] from five calls; the unknown root does not affect the others.
    ///
    /// Details:
    /// - The same expectation holds for per-name queries, see
    ///   `resolve_falls_back_to_single_queries`.
    #[cfg(unix)]
    #[test]
    fn resolve_batches_host_queries() {
        use crate::test_support::{FakeReply, FakeTools};
        let tools = FakeTools::new();
        let records = sync_record("a", "lib own virt>=3 gone") + &sync_record("b", "lib>=4 new");
        tools.canned(
            "pacman",
            &[
                ("-Q", FakeReply::ok("lib 1-1\nold 1-1\nown 5-1\n")),
                ("-Qu", FakeReply::ok("lib 1-1 -> 2-1\n")),
                (
                    "-Sl",
                    FakeReply::ok("Core lib 2-1 [installed: 1-1]\nextra lib 1-9\nextra new 7-1\n"),
                ),
                (
                    "-Si a ghost b",
                    FakeReply::new(1, &records, "error: package 'ghost' was not found\n"),
                ),
                (
                    "-T gone lib>=4 new virt virt>=3",
                    FakeReply::new(127, "gone\nlib>=4\nnew\n", ""),
                ),
            ],
            &FakeReply::fail(1, "unexpected call\n"),
        );
        let _path = tools.isolate_path();
        assert_eq!(resolution_text(&["a", "ghost", "b"]), MIXED_RESOLUTION);
        assert_eq!(tools.invocation_count("pacman"), 5);
    }

    /// What: Failed batches are replaced by one query per name with the same result.
    ///
    /// Inputs:
    /// - The roots of `resolve_batches_host_queries`; `-Q`, `-Sl` and every batch fail.
    ///
    /// Output:
    /// - [`MIXED_RESOLUTION`].
    ///
    /// Details:
    /// - Covers the `-Qq` fallback, per-name `-Q`, `-Si` and per-dependency `-T`.
    #[cfg(unix)]
    #[test]
    fn resolve_falls_back_to_single_queries() {
        use crate::test_support::{FakeReply, FakeTools};
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &single_replies(),
            &FakeReply::fail(1, "error: database is busy\n"),
        );
        let _path = tools.isolate_path();
        assert_eq!(resolution_text(&["a", "ghost", "b"]), MIXED_RESOLUTION);
    }

    /// What: Records next to an unexpected pacman error are not trusted.
    ///
    /// Inputs:
    /// - A batch that prints a wrong record for `a` and a database error; correct single replies.
    ///
    /// Output:
    /// - [`MIXED_RESOLUTION`].
    ///
    /// Details:
    /// - A not-found line next to another error does not make the batch usable.
    #[cfg(unix)]
    #[test]
    fn resolve_distrusts_batch_with_other_errors() {
        use crate::test_support::{FakeReply, FakeTools};
        let tools = FakeTools::new();
        let mut replies = single_replies();
        replies.push((
            "-Si a ghost b",
            FakeReply::new(
                1,
                &sync_record("a", "wrong"),
                "error: package 'ghost' was not found\nerror: could not open database\n",
            ),
        ));
        tools.canned("pacman", &replies, &FakeReply::fail(1, ""));
        let _path = tools.isolate_path();
        assert_eq!(resolution_text(&["a", "ghost", "b"]), MIXED_RESOLUTION);
    }

    /// What: A single root that two repositories have is read like a root in a batch.
    ///
    /// Inputs:
    /// - `-Si a` prints two records with different dependencies and conflicts.
    ///
    /// Output:
    /// - Dependencies of the last record, conflicts of the first, from one `-Si` call.
    ///
    /// Details:
    /// - Callers have seen this choice since 0.3.0.
    #[cfg(unix)]
    #[test]
    fn resolve_single_root_in_two_repositories() {
        use crate::test_support::FakeReply;
        let records = sync_record("a", "dep-first")
            + "Repository      : core\nName            : a\nDepends On      : dep-last\nConflicts With  : other\n\n";
        let tools = empty_system(&[
            ("-Q", FakeReply::ok("old 1-1\nother 1-1\n")),
            ("-Si a", FakeReply::ok(&records)),
        ]);
        let _path = tools.isolate_path();
        let resolution = DependencyResolver::new()
            .resolve(&[official("a")])
            .expect("resolve");
        let names: Vec<&str> = resolution
            .dependencies
            .iter()
            .map(|dep| dep.name.as_str())
            .collect();
        assert_eq!(names, ["old", "dep-last"]);
        assert_eq!(resolution.conflicts, ["old"]);
    }

    /// What: `extra/a` and `a` keep their own records.
    ///
    /// Inputs:
    /// - Both roots; `extra/a` conflicts with `old`, the `a` from `core` with nothing.
    ///
    /// Output:
    /// - Only `extra/a` requires the conflict entry; each root has its own dependency.
    ///
    /// Details:
    /// - pacman prints `Name : a` for both, so one batch could not tell them apart.
    #[cfg(unix)]
    #[test]
    fn resolve_keeps_qualified_root_separate() {
        use crate::test_support::FakeReply;
        let qualified = sync_record("a", "dep-extra");
        let bare = "Repository      : core\nName            : a\nDepends On      : dep-core\n\n";
        let tools = empty_system(&[
            ("-Q", FakeReply::ok("old 1-1\n")),
            ("-Si extra/a a", FakeReply::ok(&(qualified.clone() + bare))),
            ("-Si extra/a", FakeReply::ok(&qualified)),
            ("-Si a", FakeReply::ok(bare)),
        ]);
        let _path = tools.isolate_path();
        let resolution = DependencyResolver::new()
            .resolve(&[official("extra/a"), official("a")])
            .expect("resolve");
        let parents = |name: &str| {
            let dep = resolution.dependencies.iter().find(|dep| dep.name == name);
            let mut parents = dep.expect(name).required_by.clone();
            parents.dedup();
            parents
        };
        assert_eq!(parents("old"), ["extra/a"]);
        assert_eq!(parents("dep-extra"), ["extra/a"]);
        assert_eq!(parents("dep-core"), ["a"]);
    }

    /// What: Without pacman every official root is missing and nothing fails.
    ///
    /// Inputs:
    /// - Empty `PATH`; two official roots, one option-like, and one local root.
    ///
    /// Output:
    /// - No dependencies; all three listed as missing.
    ///
    /// Details:
    /// - None.
    #[cfg(unix)]
    #[test]
    fn resolve_without_pacman_reports_missing_roots() {
        let tools = crate::test_support::FakeTools::new();
        let _path = tools.isolate_path();
        let mut local = official("loc");
        local.source = PackageSource::Official {
            repo: "local".to_string(),
            arch: "x86_64".to_string(),
        };
        let resolution = DependencyResolver::new()
            .resolve(&[official("a"), official("--help"), local])
            .expect("resolve");
        assert!(resolution.dependencies.is_empty());
        assert_eq!(resolution.missing, ["a", "--help", "loc"]);
    }

    /// What: AUR conflicts and dependencies come from one helper answer.
    ///
    /// Inputs:
    /// - Fake `paru` listing a conflict and a dependency for `aurx`.
    ///
    /// Output:
    /// - The dependency is resolved; `paru` ran `--version` and `-Si` once each.
    ///
    /// Details:
    /// - Before, the resolver asked twice for both.
    #[cfg(unix)]
    #[test]
    fn resolve_asks_helper_once_per_package() {
        use crate::test_support::FakeReply;
        let tools = empty_system(&[]);
        tools.canned(
            "paru",
            &[
                ("--version", FakeReply::ok("paru\n")),
                (
                    "-Si aurx",
                    FakeReply::ok(
                        "Name            : aurx\nDepends On      : glibc\nConflicts With  : other\n",
                    ),
                ),
            ],
            &FakeReply::fail(1, ""),
        );
        let _path = tools.isolate_path();
        let resolution = DependencyResolver::new()
            .resolve(&[
                PackageRef::aur("aurx", "1-1"),
                PackageRef::aur("other", "1-1"),
            ])
            .expect("resolve");
        let names: Vec<&str> = resolution
            .dependencies
            .iter()
            .map(|dep| dep.name.as_str())
            .collect();
        assert_eq!(names, ["other", "glibc"]);
        assert_eq!(resolution.conflicts, ["other"]);
        let asked = tools.invocations("paru");
        assert_eq!(
            asked
                .iter()
                .filter(|args| args.join(" ") == "-Si -- aurx")
                .count(),
            1,
            "{asked:?}"
        );
    }

    /// What: A failed helper answer is not kept, and the helper is checked before each request.
    ///
    /// Inputs:
    /// - Fake `paru` whose `-Si` always fails.
    ///
    /// Output:
    /// - One `--version` and one `-Si` call for each of the two questions, in turn.
    ///
    /// Details:
    /// - A helper that stops working between the questions gets no second request.
    #[cfg(unix)]
    #[test]
    fn resolve_checks_helper_before_each_request() {
        use crate::test_support::FakeReply;
        let tools = empty_system(&[]);
        tools.canned(
            "paru",
            &[("--version", FakeReply::ok("paru\n"))],
            &FakeReply::fail(1, "error: offline\n"),
        );
        let _path = tools.isolate_path();
        let names = resolved_names(&PackageRef::aur("aurx", "1-1"), (false, false, false), None);
        assert_eq!(names, Vec::<String>::new());
        let first: Vec<String> = tools
            .invocations("paru")
            .into_iter()
            .filter_map(|args| args.into_iter().next())
            .collect();
        assert_eq!(first, ["--version", "-Si", "--version", "-Si"]);
    }
}
