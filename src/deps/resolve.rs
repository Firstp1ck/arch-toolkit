//! Core dependency resolution logic for individual packages.
//!
//! This module provides functions to resolve dependencies for packages, determine
//! dependency status, and handle batch operations for efficient dependency resolution.

use crate::cli_operands::is_option_like;
use crate::deps::graph::{
    DependencyMetadataProvider, intersect_requirement, resolve_dependency_graph,
};
use crate::deps::parse::{
    optdepend_spec, parse_dep_spec, parse_pacman_si_conflict_specs, parse_pacman_si_deps,
    parse_pacman_si_field_deps, parse_pacman_si_optdeps,
};
use crate::deps::pkgbuild::parse_pkgbuild_deps;
use crate::deps::query::{
    get_available_full_version, get_installed_full_version, get_installed_packages,
    get_provided_packages, get_upgradable_packages, query_installed_package,
};
use crate::deps::run_deptest;
use crate::deps::source::{determine_dependency_source, is_system_package};
use crate::deps::version::version_satisfies;
use crate::error::Result;
use crate::process::ToolCommand;
use crate::types::dependency::{
    Dependency, DependencyConstraintRange, DependencyGraphConfig, DependencyGraphResolution,
    DependencySource, DependencyStatus, PackageRef, PackageSource, ResolverConfig,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::BuildHasher;

/// Type alias for PKGBUILD cache callback function.
type PkgbuildCacheFn = dyn Fn(&str) -> Option<String> + Send + Sync;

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
    let spec = format!("{name}{version_req}");
    let locally_satisfied = version_req.is_empty()
        || installed_version
            .as_deref()
            .is_some_and(|version| version_satisfies(version, version_req));

    let mut ask = Vec::new();
    if !in_sets && installed_version.is_none() {
        ask.push(name.to_string());
    }
    if !locally_satisfied {
        ask.push(spec.clone());
    }
    let deptest = run_deptest(&ask);

    let present = in_sets || installed_version.is_some() || deptest.satisfied(name) == Some(true);
    if !present {
        return DependencyStatus::ToInstall;
    }
    let current = || {
        installed_version
            .clone()
            .unwrap_or_else(|| "installed".to_string())
    };
    if !locally_satisfied && deptest.satisfied(&spec) != Some(true) {
        return DependencyStatus::ToUpgrade {
            current: current(),
            required: version_req.to_string(),
        };
    }
    if upgradable.contains(name) {
        return DependencyStatus::ToUpgrade {
            current: current(),
            required: get_available_full_version(name).unwrap_or_else(|| "newer".to_string()),
        };
    }
    DependencyStatus::Installed { version: current() }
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

/// What: Dependency lists of one package, by category.
///
/// Inputs:
/// - Filled from `-Si`/`-Qi` output or a PKGBUILD.
///
/// Output:
/// - Specs per category; a source that does not list a category leaves it empty.
///
/// Details:
/// - [`select_categories`] picks the categories a `ResolverConfig` asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DepCategories {
    /// `depends` / `Depends On`.
    depends: Vec<String>,
    /// `optdepends` / `Optional Deps`, as specs without descriptions.
    optdepends: Vec<String>,
    /// `makedepends` / `Make Deps`.
    makedepends: Vec<String>,
    /// `checkdepends` / `Check Deps`.
    checkdepends: Vec<String>,
}

impl DepCategories {
    /// What: Read every category from pacman or helper info output.
    ///
    /// Inputs:
    /// - `text`: One package's `-Si`/`-Qi` record.
    ///
    /// Output:
    /// - Categories found in the record.
    ///
    /// Details:
    /// - pacman prints `Depends On` and `Optional Deps`; paru and yay also print `Make Deps` and
    ///   `Check Deps` for AUR packages.
    fn from_info(text: &str) -> Self {
        Self {
            depends: parse_pacman_si_deps(text),
            optdepends: parse_pacman_si_optdeps(text),
            makedepends: parse_pacman_si_field_deps(text, "Make Deps"),
            checkdepends: parse_pacman_si_field_deps(text, "Check Deps"),
        }
    }
}

/// What: Dependency specs selected by the resolver's category flags.
///
/// Inputs:
/// - `categories`: All categories of one package.
/// - `config`: Resolver flags.
///
/// Output:
/// - `depends`, then optional, make and check deps when included, deduplicated first-seen.
///
/// Details:
/// - None.
fn select_categories(categories: DepCategories, config: &ResolverConfig) -> Vec<String> {
    let mut selected = categories.depends;
    if config.include_optdepends {
        selected.extend(categories.optdepends);
    }
    if config.include_makedepends {
        selected.extend(categories.makedepends);
    }
    if config.include_checkdepends {
        selected.extend(categories.checkdepends);
    }
    let mut seen = HashSet::new();
    selected.retain(|spec| seen.insert(spec.clone()));
    selected
}

/// What: Split multi-package `pacman -Si` output into per-package records.
///
/// Inputs:
/// - `text`: Output for several packages, separated by blank lines.
///
/// Output:
/// - Records, each newline-terminated.
///
/// Details:
/// - None.
fn split_info_records(text: &str) -> Vec<String> {
    let mut records = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !current.is_empty() {
                records.push(std::mem::take(&mut current));
            }
        } else {
            current.push_str(line);
            current.push('\n');
        }
    }
    if !current.is_empty() {
        records.push(current);
    }
    records
}

/// What: Batch fetch dependency categories for official packages using `pacman -Si`.
///
/// Inputs:
/// - `names`: Official (non-local) package names.
///
/// Output:
/// - Map from package name to its categories; names whose chunk failed are absent.
///
/// Details:
/// - Chunks of 50 names. A failed chunk is skipped (W1-D1: it used to stop the loop and drop
///   every later chunk); callers resolve absent names individually.
fn batch_fetch_official_info(names: &[&str]) -> HashMap<String, DepCategories> {
    const BATCH_SIZE: usize = 50;
    let mut result_map = HashMap::new();

    for chunk in names.chunks(BATCH_SIZE) {
        let operands: Vec<&str> = chunk
            .iter()
            .copied()
            .filter(|name| {
                let skip = is_option_like(name);
                if skip {
                    tracing::debug!("Skipping pacman -Si {}: operand starts with '-'", name);
                }
                !skip
            })
            .collect();
        if operands.is_empty() {
            continue;
        }
        let output = match ToolCommand::pacman()
            .args(["-Si"])
            .operands(&operands)
            .run()
        {
            Ok(output) if output.status.success() => output,
            Ok(output) => {
                tracing::debug!(
                    "pacman -Si batch of {} names failed with status {:?}; resolving them individually",
                    operands.len(),
                    output.status.code()
                );
                continue;
            }
            Err(error) => {
                tracing::debug!(
                    "pacman -Si batch of {} names failed: {error}; resolving them individually",
                    operands.len()
                );
                continue;
            }
        };
        let text = String::from_utf8_lossy(&output.stdout);
        for record in split_info_records(&text) {
            if let Some(name_line) = record.lines().find(|l| l.trim_start().starts_with("Name"))
                && let Some((_, name)) = name_line.split_once(':')
            {
                result_map.insert(name.trim().to_string(), DepCategories::from_info(&record));
            }
        }
    }
    result_map
}

/// What: Check if a command is available in PATH.
///
/// Inputs:
/// - `cmd`: Command name to check.
///
/// Output:
/// - Returns true if the command exists and can be executed.
///
/// Details:
/// - Uses a simple version check to verify command availability.
fn is_command_available(cmd: &str) -> bool {
    ToolCommand::tool(cmd)
        .args(["--version"])
        .discard_stderr()
        .run()
        .is_ok()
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

/// What: Convert a dependency spec into a `Dependency` record.
///
/// Inputs:
/// - `dep_spec`: Dependency specification string (may include version requirements).
/// - `parent_name`: Name of the package that requires this dependency.
/// - `installed`: Set of locally installed packages.
/// - `provided`: Set of package names provided by installed packages.
/// - `upgradable`: Set of packages flagged for upgrades.
///
/// Output:
/// - Returns Some(Dependency) if the dependency should be included, None if filtered.
///
/// Details:
/// - Parses the dependency spec, filters out virtual packages and self-references,
///   and determines status, source, and system package flags.
fn process_dependency_spec<S: BuildHasher>(
    dep_spec: &str,
    parent_name: &str,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    upgradable: &HashSet<String, S>,
) -> Option<Dependency> {
    let spec = parse_dep_spec(dep_spec);
    let pkg_name = spec.name;
    let version_req = spec.version_req;

    if should_filter_dependency(&pkg_name, parent_name) {
        if pkg_name == parent_name {
            tracing::debug!("Skipping self-reference: {} == {}", pkg_name, parent_name);
        } else {
            tracing::debug!("Filtering out virtual package: {}", pkg_name);
        }
        return None;
    }

    let status = determine_status(&pkg_name, &version_req, installed, provided, upgradable);
    let (source, is_core) = determine_dependency_source(&pkg_name, installed);
    let is_system = is_core || is_system_package(&pkg_name);

    Some(Dependency {
        name: pkg_name,
        version_req,
        status,
        source,
        required_by: vec![parent_name.to_string()],
        depends_on: Vec::new(),
        is_core,
        is_system,
    })
}

/// What: Process a list of dependency specs into `Dependency` records.
///
/// Inputs:
/// - `dep_specs`: Vector of dependency specification strings.
/// - `parent_name`: Name of the package that requires these dependencies.
/// - `installed`: Set of locally installed packages.
/// - `provided`: Set of package names provided by installed packages.
/// - `upgradable`: Set of packages flagged for upgrades.
///
/// Output:
/// - Returns a vector of `Dependency` records (filtered).
///
/// Details:
/// - Processes each dependency spec and collects valid dependencies.
fn process_dependency_specs<S: BuildHasher>(
    dep_specs: Vec<String>,
    parent_name: &str,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    upgradable: &HashSet<String, S>,
) -> Vec<Dependency> {
    dep_specs
        .into_iter()
        .filter_map(|dep_spec| {
            process_dependency_spec(&dep_spec, parent_name, installed, provided, upgradable)
        })
        .collect()
}

/// What: Resolve dependencies for a local package using pacman -Qi.
///
/// Inputs:
/// - `name`: Package name.
/// - `installed`: Set of locally installed packages.
/// - `provided`: Set of package names provided by installed packages.
/// - `upgradable`: Set of packages flagged for upgrades.
/// - `config`: Dependency category flags.
///
/// Output:
/// - Returns a vector of `Dependency` records or an error string.
///
/// Details:
/// - Uses pacman -Qi to get dependency information for locally installed packages.
fn resolve_local_package_deps<S: BuildHasher>(
    name: &str,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    upgradable: &HashSet<String, S>,
    config: &ResolverConfig,
) -> Result<Vec<Dependency>> {
    if is_option_like(name) {
        tracing::debug!("Skipping pacman -Qi {}: operand starts with '-'", name);
        return Ok(Vec::new());
    }
    tracing::debug!("Running: pacman -Qi {} (local package)", name);
    let output = ToolCommand::pacman()
        .args(["-Qi"])
        .operands([name])
        .run()
        .map_err(|e| {
            tracing::error!("Failed to execute pacman -Qi {}: {}", name, e);
            crate::error::ArchToolkitError::Parse(format!("pacman -Qi failed: {e}"))
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::warn!(
            "pacman -Qi {} failed with status {:?}: {}",
            name,
            output.status.code(),
            stderr
        );
        return Ok(Vec::new());
    }

    let text = String::from_utf8_lossy(&output.stdout);
    tracing::debug!("pacman -Qi {} output ({} bytes)", name, text.len());

    let dep_names = select_categories(DepCategories::from_info(&text), config);
    tracing::debug!(
        "Parsed {} dependency names from pacman -Qi output",
        dep_names.len()
    );

    Ok(process_dependency_specs(
        dep_names, name, installed, provided, upgradable,
    ))
}

/// What: Resolve dependencies for an official package using pacman -Si.
///
/// Inputs:
/// - `name`: Package name.
/// - `repo`: Repository name (for logging).
/// - `installed`: Set of locally installed packages.
/// - `provided`: Set of package names provided by installed packages.
/// - `upgradable`: Set of packages flagged for upgrades.
/// - `config`: Dependency category flags.
///
/// Output:
/// - Returns a vector of `Dependency` records or an error string.
///
/// Details:
/// - Uses pacman -Si to get dependency information for official packages.
fn resolve_official_package_deps<S: BuildHasher>(
    name: &str,
    repo: &str,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    upgradable: &HashSet<String, S>,
    config: &ResolverConfig,
) -> Result<Vec<Dependency>> {
    if is_option_like(name) {
        tracing::debug!("Skipping pacman -Si {}: operand starts with '-'", name);
        return Err(crate::error::ArchToolkitError::Parse(format!(
            "pacman -Si failed for {name}: operand starts with '-'"
        )));
    }
    tracing::debug!("Running: pacman -Si {} (repo: {})", name, repo);
    let output = ToolCommand::pacman()
        .args(["-Si"])
        .operands([name])
        .run()
        .map_err(|e| {
            tracing::error!("Failed to execute pacman -Si {}: {}", name, e);
            crate::error::ArchToolkitError::Parse(format!("pacman -Si failed: {e}"))
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::error!(
            "pacman -Si {} failed with status {:?}: {}",
            name,
            output.status.code(),
            stderr
        );
        return Err(crate::error::ArchToolkitError::Parse(format!(
            "pacman -Si failed for {name}: {stderr}"
        )));
    }

    let text = String::from_utf8_lossy(&output.stdout);
    tracing::debug!("pacman -Si {} output ({} bytes)", name, text.len());

    let dep_names = select_categories(DepCategories::from_info(&text), config);
    tracing::debug!(
        "Parsed {} dependency names from pacman -Si output",
        dep_names.len()
    );

    Ok(process_dependency_specs(
        dep_names, name, installed, provided, upgradable,
    ))
}

/// What: Try to resolve dependencies using an AUR helper (paru or yay).
///
/// Inputs:
/// - `helper`: Helper command name ("paru" or "yay").
/// - `name`: Package name.
/// - `installed`: Set of locally installed packages.
/// - `provided`: Set of package names provided by installed packages.
/// - `upgradable`: Set of packages flagged for upgrades.
/// - `config`: Dependency category flags.
///
/// Output:
/// - Returns Some(Vec<Dependency>) if successful, None otherwise.
///
/// Details:
/// - Executes helper -Si command and parses the output for dependencies.
fn try_helper_resolution<S: BuildHasher>(
    helper: &str,
    name: &str,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    upgradable: &HashSet<String, S>,
    config: &ResolverConfig,
) -> Option<Vec<Dependency>> {
    if is_option_like(name) {
        tracing::debug!("Skipping {} -Si {}: operand starts with '-'", helper, name);
        return None;
    }
    tracing::debug!("Trying {} -Si {} for dependency resolution", helper, name);
    let output = ToolCommand::helper(helper)
        .args(["-Si"])
        .operands([name])
        .run()
        .ok()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::debug!(
            "{} -Si {} failed (will try other methods): {}",
            helper,
            name,
            stderr.trim()
        );
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    tracing::debug!("{} -Si {} output ({} bytes)", helper, name, text.len());
    let dep_names = select_categories(DepCategories::from_info(&text), config);

    if dep_names.is_empty() {
        return None;
    }

    tracing::info!(
        "Using {} to resolve runtime dependencies for {} (will fetch .SRCINFO for build-time deps)",
        helper,
        name
    );

    let deps = process_dependency_specs(dep_names, name, installed, provided, upgradable);
    Some(deps)
}

/// What: Enhance dependency list with .SRCINFO data.
///
/// Inputs:
/// - `name`: Package name.
/// - `deps`: Existing dependency list to enhance.
/// - `installed`: Set of locally installed packages.
/// - `provided`: Set of package names provided by installed packages.
/// - `upgradable`: Set of packages flagged for upgrades.
///
/// Output:
/// - Returns the enhanced dependency list.
///
/// Details:
/// - Fetches and parses .SRCINFO to add missing depends entries.
/// - Requires `feature = "aur"` to be enabled.
#[cfg(feature = "aur")]
fn enhance_with_srcinfo<S: BuildHasher>(
    name: &str,
    deps: Vec<Dependency>,
    _installed: &HashSet<String, S>,
    _provided: &HashSet<String, S>,
    _upgradable: &HashSet<String, S>,
) -> Vec<Dependency> {
    // Note: fetch_srcinfo is async and requires a reqwest client, so we can't use it here
    // in the sync context. This is a limitation - callers should fetch .SRCINFO separately
    // if needed, or use the async API when available.
    tracing::debug!(
        "Skipping .SRCINFO enhancement for {} (requires async context)",
        name
    );
    deps
}

/// What: Enhance dependency list with .SRCINFO data (no-op when AUR feature is disabled).
///
/// Inputs:
/// - `name`: Package name (unused).
/// - `deps`: Existing dependency list to return as-is.
/// - `installed`: Set of locally installed packages (unused).
/// - `provided`: Set of package names provided by installed packages (unused).
/// - `upgradable`: Set of packages flagged for upgrades (unused).
///
/// Output:
/// - Returns the dependency list unchanged.
///
/// Details:
/// - This is a no-op when `feature = "aur"` is not enabled.
#[cfg(not(feature = "aur"))]
const fn enhance_with_srcinfo<S: BuildHasher>(
    _name: &str,
    deps: Vec<Dependency>,
    _installed: &HashSet<String, S>,
    _provided: &HashSet<String, S>,
    _upgradable: &HashSet<String, S>,
) -> Vec<Dependency> {
    deps
}

/// What: Fallback to cached PKGBUILD for dependency resolution.
///
/// Inputs:
/// - `name`: Package name.
/// - `pkgbuild_cache`: Optional callback to fetch PKGBUILD from cache.
/// - `installed`: Set of locally installed packages.
/// - `provided`: Set of package names provided by installed packages.
/// - `upgradable`: Set of packages flagged for upgrades.
/// - `config`: Dependency category flags.
///
/// Output:
/// - Returns a vector of `Dependency` records if `PKGBUILD` is found, empty vector otherwise.
///
/// Details:
/// - Attempts to use cached PKGBUILD when .SRCINFO is unavailable (offline fallback).
fn fallback_to_pkgbuild<S: BuildHasher>(
    name: &str,
    pkgbuild_cache: Option<&PkgbuildCacheFn>,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    upgradable: &HashSet<String, S>,
    config: &ResolverConfig,
) -> Vec<Dependency> {
    let Some(pkgbuild_text) = pkgbuild_cache.and_then(|f| f(name)) else {
        tracing::debug!(
            "No cached PKGBUILD available for {} (offline, no dependencies resolved)",
            name
        );
        return Vec::new();
    };

    tracing::info!(
        "Using cached PKGBUILD for {} to resolve dependencies (offline fallback)",
        name
    );
    let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps(&pkgbuild_text);
    let categories = DepCategories {
        depends,
        optdepends: optdepends
            .iter()
            .map(|entry| optdepend_spec(entry).to_string())
            .filter(|spec| !spec.is_empty())
            .collect(),
        makedepends,
        checkdepends,
    };
    let dep_specs = select_categories(categories, config);

    let deps = process_dependency_specs(dep_specs, name, installed, provided, upgradable);
    tracing::info!(
        "Resolved {} dependencies from cached PKGBUILD for {}",
        deps.len(),
        name
    );
    deps
}

/// What: Resolve dependencies for an AUR package.
///
/// Inputs:
/// - `name`: Package name.
/// - `installed`: Set of locally installed packages.
/// - `provided`: Set of package names provided by installed packages.
/// - `upgradable`: Set of packages flagged for upgrades.
/// - `pkgbuild_cache`: Optional callback to fetch PKGBUILD from cache.
/// - `config`: Dependency category flags.
///
/// Output:
/// - Returns a vector of `Dependency` records.
///
/// Details:
/// - Tries paru/yay first, then falls back to .SRCINFO and cached PKGBUILD.
fn resolve_aur_package_deps<S: BuildHasher>(
    name: &str,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    upgradable: &HashSet<String, S>,
    pkgbuild_cache: Option<&PkgbuildCacheFn>,
    config: &ResolverConfig,
) -> Vec<Dependency> {
    tracing::debug!(
        "Attempting to resolve AUR package: {} (will skip if not found)",
        name
    );

    // Try paru first
    let (mut deps, mut used_helper) = if is_command_available("paru")
        && let Some(helper_deps) =
            try_helper_resolution("paru", name, installed, provided, upgradable, config)
    {
        (helper_deps, true)
    } else {
        (Vec::new(), false)
    };

    // Try yay if paru didn't work
    if !used_helper
        && is_command_available("yay")
        && let Some(helper_deps) =
            try_helper_resolution("yay", name, installed, provided, upgradable, config)
    {
        deps = helper_deps;
        used_helper = true;
    }

    if !used_helper {
        tracing::debug!(
            "Skipping AUR API for {} - paru/yay failed or not available (likely not a real package)",
            name
        );
    }

    // Always try to enhance with .SRCINFO
    deps = enhance_with_srcinfo(name, deps, installed, provided, upgradable);

    // Fallback to PKGBUILD if no dependencies were found
    if !used_helper && deps.is_empty() {
        deps = fallback_to_pkgbuild(
            name,
            pkgbuild_cache,
            installed,
            provided,
            upgradable,
            config,
        );
    }

    deps
}

/// What: Resolve direct dependency metadata for a single package.
///
/// Inputs:
/// - `name`: Package identifier whose dependencies should be enumerated.
/// - `source`: Source enum describing whether the package is official or AUR.
/// - `installed`: Set of locally installed packages for status determination.
/// - `provided`: Set of package names provided by installed packages.
/// - `upgradable`: Set of packages flagged for upgrades, used to detect stale dependencies.
/// - `config`: Category flags and the optional PKGBUILD cache callback.
///
/// Output:
/// - Returns a vector of `Dependency` records or an error string when resolution fails.
///
/// Details:
/// - Invokes pacman or AUR helpers depending on source, filtering out virtual entries and self references.
fn resolve_package_deps<S: BuildHasher>(
    name: &str,
    source: &PackageSource,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    upgradable: &HashSet<String, S>,
    config: &ResolverConfig,
) -> Result<Vec<Dependency>> {
    let pkgbuild_cache = config
        .pkgbuild_cache
        .as_ref()
        .map(|f| f.as_ref() as &PkgbuildCacheFn);
    let deps = match source {
        PackageSource::Official { repo, .. } => {
            if repo == "local" {
                resolve_local_package_deps(name, installed, provided, upgradable, config)?
            } else {
                resolve_official_package_deps(name, repo, installed, provided, upgradable, config)?
            }
        }
        PackageSource::Aur => resolve_aur_package_deps(
            name,
            installed,
            provided,
            upgradable,
            pkgbuild_cache,
            config,
        ),
    };

    tracing::debug!("Resolved {} dependencies for package {}", deps.len(), name);
    Ok(deps)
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
    fetch_package_conflict_specs(name, source)
        .into_iter()
        .map(|spec| parse_dep_spec(&spec).name)
        .filter(|conflict| seen.insert(conflict.clone()))
        .collect()
}

/// What: Fetch full conflict specs (with version constraints) for a package.
///
/// Inputs:
/// - `name`: Package identifier.
/// - `source`: Official repository (including `local`) or AUR.
///
/// Output:
/// - Specs such as `foo<1` or `bar`; empty on error or when the name starts with `-`.
///
/// Details:
/// - Same queries as [`fetch_package_conflicts`] (`pacman -Qi`/`-Si`, `paru`/`yay -Si`, all
///   with `--`); the public function maps these specs to names.
fn fetch_package_conflict_specs(name: &str, source: &PackageSource) -> Vec<String> {
    if is_option_like(name) {
        tracing::debug!(
            "Skipping conflict query for {}: operand starts with '-'",
            name
        );
        return Vec::new();
    }
    match source {
        PackageSource::Official { repo, .. } => {
            // Handle local packages specially - use pacman -Qi instead of -Si
            if repo == "local" {
                tracing::debug!("Running: pacman -Qi {} (local package, conflicts)", name);
                if let Ok(output) = ToolCommand::pacman().args(["-Qi"]).operands([name]).run()
                    && output.status.success()
                {
                    let text = String::from_utf8_lossy(&output.stdout);
                    return parse_pacman_si_conflict_specs(&text);
                }
                return Vec::new();
            }

            // Use pacman -Si to get conflicts
            tracing::debug!("Running: pacman -Si {} (conflicts)", name);
            if let Ok(output) = ToolCommand::pacman().args(["-Si"]).operands([name]).run()
                && output.status.success()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                return parse_pacman_si_conflict_specs(&text);
            }
        }
        PackageSource::Aur => {
            // Try paru/yay first
            let has_paru = is_command_available("paru");
            let has_yay = is_command_available("yay");

            if has_paru {
                tracing::debug!("Trying paru -Si {} for conflicts", name);
                if let Ok(output) = ToolCommand::helper("paru")
                    .args(["-Si"])
                    .operands([name])
                    .run()
                    && output.status.success()
                {
                    let text = String::from_utf8_lossy(&output.stdout);
                    let conflicts = parse_pacman_si_conflict_specs(&text);
                    if !conflicts.is_empty() {
                        return conflicts;
                    }
                }
            }

            if has_yay {
                tracing::debug!("Trying yay -Si {} for conflicts", name);
                if let Ok(output) = ToolCommand::helper("yay")
                    .args(["-Si"])
                    .operands([name])
                    .run()
                    && output.status.success()
                {
                    let text = String::from_utf8_lossy(&output.stdout);
                    let conflicts = parse_pacman_si_conflict_specs(&text);
                    if !conflicts.is_empty() {
                        return conflicts;
                    }
                }
            }

            // Fall back to .SRCINFO
            // Note: fetch_srcinfo is async, so we can't use it here in sync context
            // This is a limitation - conflicts from .SRCINFO won't be detected in sync mode
            #[cfg(feature = "aur")]
            {
                tracing::debug!(
                    "Skipping .SRCINFO conflict check for {} (requires async context)",
                    name
                );
            }
        }
    }
    Vec::new()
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
/// - `installed`: Names of installed packages.
/// - `roots`: Packages being resolved.
///
/// Output:
/// - `true` when the conflict holds for an installed package or a root.
///
/// Details:
/// - Installed: an unknown installed version counts as conflicting (conservative).
/// - Root: an empty `PackageRef.version` counts as conflicting (conservative).
/// - Unversioned conflicts behave as in 0.3.0.
fn conflict_applies<S: BuildHasher>(
    conflict_name: &str,
    conflict_req: &str,
    installed: &HashSet<String, S>,
    roots: &[PackageRef],
) -> bool {
    let installed_hit = installed.contains(conflict_name)
        && (conflict_req.is_empty()
            || get_installed_full_version(conflict_name)
                .ok()
                .is_none_or(|version| version_satisfies(&version, conflict_req)));
    installed_hit
        || roots.iter().any(|root| {
            root.name == conflict_name
                && (conflict_req.is_empty()
                    || root.version.is_empty()
                    || version_satisfies(&root.version, conflict_req))
        })
}

/// What: Record conflicts declared by the root packages.
///
/// Inputs:
/// - `packages`: Root packages.
/// - `installed`, `provided`, `upgradable`: Host sets passed to `merge_dependency`.
/// - `deps`: Dependency map to update.
/// - `conflicts`: Conflicting names, appended in first-seen order.
///
/// Output:
/// - Adds a `Conflict { "Conflicts with <root>" }` entry for every applying conflict.
///
/// Details:
/// - Uses the conflict specs from `pacman -Si` so versioned conflicts (`foo<1`) are checked
///   through [`conflict_applies`].
fn record_root_conflicts<S: BuildHasher>(
    packages: &[PackageRef],
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    upgradable: &HashSet<String, S>,
    deps: &mut HashMap<String, Dependency>,
    conflicts: &mut Vec<String>,
) {
    for package in packages {
        for spec in fetch_package_conflict_specs(&package.name, &package.source) {
            let parsed = parse_dep_spec(&spec);
            if !conflict_applies(&parsed.name, &parsed.version_req, installed, packages) {
                continue;
            }
            if !conflicts.contains(&parsed.name) {
                conflicts.push(parsed.name.clone());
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
            merge_dependency(&dep, &package.name, installed, provided, upgradable, deps);
        }
    }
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
/// - `installed`: Set of installed package names.
/// - `provided`: Set of provided packages.
/// - `upgradable`: Set of upgradable package names.
/// - `deps`: Mutable reference to the dependency map to update.
///
/// Output:
/// - Updates the `deps` map with the merged dependency.
///
/// Details:
/// - Merges status (keeps worst), version requirements (keeps more restrictive), and `required_by` lists.
fn merge_dependency<S: BuildHasher>(
    dep: &Dependency,
    parent_name: &str,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    upgradable: &HashSet<String, S>,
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
            let existing_status = determine_status(
                &entry.name,
                &entry.version_req,
                installed,
                provided,
                upgradable,
            );
            let new_status = determine_status(
                &entry.name,
                &dep.version_req,
                installed,
                provided,
                upgradable,
            );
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

        // Get installed packages set
        tracing::info!("Fetching list of installed packages...");
        let installed = get_installed_packages()?;
        tracing::info!("Found {} installed packages", installed.len());

        // Get all provided packages (e.g., rustup provides rust)
        // Note: Provides are checked lazily on-demand for performance, not built upfront
        tracing::debug!(
            "Provides will be checked lazily on-demand (not building full set for performance)"
        );
        let provided = get_provided_packages(&installed);

        // Get list of upgradable packages to detect if dependencies need upgrades
        let upgradable = get_upgradable_packages()?;
        tracing::info!("Found {} upgradable packages", upgradable.len());

        tracing::info!("Checking conflicts for {} package(s)", packages.len());
        record_root_conflicts(
            packages,
            &installed,
            &provided,
            &upgradable,
            &mut deps,
            &mut conflicts,
        );

        // Batch fetch official package dependencies to reduce pacman command overhead
        let official_packages: Vec<&str> = packages
            .iter()
            .filter_map(|pkg| {
                if let PackageSource::Official { repo, .. } = &pkg.source {
                    if repo == "local" {
                        None
                    } else {
                        Some(pkg.name.as_str())
                    }
                } else {
                    None
                }
            })
            .collect();
        let batched_deps_cache = if official_packages.is_empty() {
            HashMap::new()
        } else {
            batch_fetch_official_info(&official_packages)
        };

        // Resolve ONLY direct dependencies (non-recursive)
        // This is faster and avoids resolving transitive dependencies which can be slow and error-prone
        for package in packages {
            // Check if we have batched results for this official package
            let use_batched = matches!(package.source, PackageSource::Official { ref repo, .. } if repo != "local")
                && batched_deps_cache.contains_key(package.name.as_str());

            let resolved_deps = if use_batched {
                // Use batched dependency list
                let dep_names = select_categories(
                    batched_deps_cache
                        .get(package.name.as_str())
                        .cloned()
                        .unwrap_or_default(),
                    &self.config,
                );
                process_dependency_specs(
                    dep_names,
                    &package.name,
                    &installed,
                    &provided,
                    &upgradable,
                )
            } else {
                // Resolve individually
                match resolve_package_deps(
                    &package.name,
                    &package.source,
                    &installed,
                    &provided,
                    &upgradable,
                    &self.config,
                ) {
                    Ok(deps) => deps,
                    Err(e) => {
                        tracing::warn!(
                            "  Failed to resolve dependencies for {}: {}",
                            package.name,
                            e
                        );
                        // Mark as missing
                        if !missing.contains(&package.name) {
                            missing.push(package.name.clone());
                        }
                        continue;
                    }
                }
            };

            tracing::debug!(
                "  Found {} dependencies for {}",
                resolved_deps.len(),
                package.name
            );

            for dep in resolved_deps {
                // Check if dependency is missing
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
                    &installed,
                    &provided,
                    &upgradable,
                    &mut deps,
                );

                // DON'T recursively resolve dependencies - only show direct dependencies
                // This prevents resolving transitive dependencies which can be slow and error-prone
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

    #[test]
    fn test_batch_fetch_official_deps_parsing() {
        let sample_output = "Name            : firefox\nDepends On      : glibc\n\nName            : vim\nDepends On      : glibc\n";
        let package_blocks = split_info_records(sample_output);
        assert_eq!(package_blocks.len(), 2);
        assert!(package_blocks[0].contains("firefox"));
        assert!(package_blocks[1].contains("vim"));
    }

    /// What: Category selection keeps `depends` first and deduplicates.
    ///
    /// Inputs:
    /// - Categories sharing `glibc`; all flags on.
    ///
    /// Output:
    /// - `depends`, optional, make, check order without the repeat.
    ///
    /// Details:
    /// - None.
    #[test]
    fn select_categories_orders_and_dedups() {
        let categories = DepCategories {
            depends: vec!["glibc".into()],
            optdepends: vec!["cups".into(), "glibc".into()],
            makedepends: vec!["cmake".into()],
            checkdepends: vec!["check".into()],
        };
        let all = ResolverConfig {
            include_optdepends: true,
            include_makedepends: true,
            include_checkdepends: true,
            ..ResolverConfig::default()
        };
        assert_eq!(
            select_categories(categories.clone(), &all),
            ["glibc", "cups", "cmake", "check"]
        );
        assert_eq!(
            select_categories(categories, &ResolverConfig::default()),
            ["glibc"]
        );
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
}
