//! Package querying functions for dependency resolution.
//!
//! This module provides functions to query the pacman database for installed packages,
//! upgradable packages, provided packages, and package versions. Full versions
//! (`[epoch:]pkgver-pkgrel`) come from [`get_installed_full_version`],
//! [`get_installed_full_versions`] and [`get_available_full_version`]; installed-or-provided
//! checks ask `pacman -T`. All functions gracefully degrade when pacman is unavailable,
//! returning empty sets or None as appropriate.

use crate::cli_operands::{END_OF_OPTIONS, is_option_like};
use crate::deps::run_deptest;
use crate::error::{ArchToolkitError, Result};
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::process::{Command, Stdio};

/// What: Enumerate all currently installed packages on the system.
///
/// Inputs:
/// - (none): Invokes `pacman -Qq` to query the local database.
///
/// Output:
/// - Returns `Ok(HashSet<String>)` containing package names installed on the machine.
/// - Returns `Ok(HashSet::new())` on failure (graceful degradation).
///
/// Details:
/// - Uses pacman's quiet format to obtain trimmed names.
/// - Logs errors for diagnostics but returns empty set to avoid blocking dependency checks.
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
///
/// # Errors
///
/// This function does not return errors - it gracefully degrades by returning an empty set.
/// Errors are logged using `tracing::error` for diagnostics.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::get_installed_packages;
///
/// let installed = get_installed_packages().unwrap();
/// println!("Found {} installed packages", installed.len());
/// ```
pub fn get_installed_packages() -> Result<HashSet<String>> {
    tracing::debug!("Running: pacman -Qq");
    let output = Command::new("pacman")
        .args(["-Qq"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();

    match output {
        Ok(output) => {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                let packages: HashSet<String> = text
                    .lines()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                tracing::debug!(
                    "Successfully retrieved {} installed packages",
                    packages.len()
                );
                Ok(packages)
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                tracing::error!(
                    "pacman -Qq failed with status {:?}: {}",
                    output.status.code(),
                    stderr
                );
                Ok(HashSet::new())
            }
        }
        Err(e) => {
            tracing::error!("Failed to execute pacman -Qq: {}", e);
            Ok(HashSet::new())
        }
    }
}

/// What: Collect names of packages that have upgrades available via pacman.
///
/// Inputs:
/// - (none): Reads upgrade information by invoking `pacman -Qu`.
///
/// Output:
/// - Returns `Ok(HashSet<String>)` containing package names that pacman reports as upgradable.
/// - Returns `Ok(HashSet::new())` on failure (graceful degradation).
///
/// Details:
/// - Parses output format: "name old-version -> new-version" or just "name" for AUR packages.
/// - Extracts package name (everything before first space or "->").
/// - Gracefully handles command failures by returning an empty set to avoid blocking dependency checks.
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
///
/// # Errors
///
/// This function does not return errors - it gracefully degrades by returning an empty set.
/// Errors are logged using `tracing::debug` for diagnostics.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::get_upgradable_packages;
///
/// let upgradable = get_upgradable_packages().unwrap();
/// println!("Found {} upgradable packages", upgradable.len());
/// ```
pub fn get_upgradable_packages() -> Result<HashSet<String>> {
    tracing::debug!("Running: pacman -Qu");
    let output = Command::new("pacman")
        .args(["-Qu"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();

    match output {
        Ok(output) => {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                // pacman -Qu outputs "name old-version -> new-version" or just "name" for AUR packages
                let packages: HashSet<String> = text
                    .lines()
                    .filter_map(|line| {
                        let line = line.trim();
                        if line.is_empty() {
                            return None;
                        }
                        // Extract package name (everything before space or "->")
                        Some(line.find(' ').map_or_else(
                            || line.to_string(),
                            |space_pos| line[..space_pos].trim().to_string(),
                        ))
                    })
                    .collect();
                tracing::debug!(
                    "Successfully retrieved {} upgradable packages",
                    packages.len()
                );
                Ok(packages)
            } else {
                // No upgradable packages or error - return empty set
                tracing::debug!("pacman -Qu returned non-zero status (no upgrades or error)");
                Ok(HashSet::new())
            }
        }
        Err(e) => {
            tracing::debug!("Failed to execute pacman -Qu: {} (assuming no upgrades)", e);
            Ok(HashSet::new())
        }
    }
}

/// What: Build an empty provides set (for API compatibility).
///
/// Inputs:
/// - `installed`: Set of installed package names (unused, kept for API compatibility).
///
/// Output:
/// - Returns an empty set (provides are now checked lazily).
///
/// Details:
/// - This function is kept for API compatibility but no longer builds the full provides set.
/// - Provides are now checked on-demand using `is_package_installed_or_provided()` for better performance.
/// - This avoids querying all installed packages upfront, which was very slow.
///
/// # Example
///
/// ```
/// use arch_toolkit::deps::{get_installed_packages, get_provided_packages};
///
/// let installed = get_installed_packages().unwrap();
/// let provided = get_provided_packages(&installed);
/// assert!(provided.is_empty()); // Always returns empty set
/// ```
#[must_use]
pub fn get_provided_packages<S: BuildHasher + Default>(
    _installed: &HashSet<String, S>,
) -> HashSet<String> {
    // Return empty set - provides are now checked lazily on-demand
    // This avoids querying all installed packages upfront, which was very slow
    HashSet::default()
}

/// What: Check if a package is installed or provided by an installed package.
///
/// Inputs:
/// - `name`: Package name to check.
/// - `installed`: Set of directly installed package names.
/// - `provided`: Caller-supplied set of package names provided by installed packages.
///
/// Output:
/// - Returns `true` if the package is directly installed or provided by an installed package.
///
/// Details:
/// - First checks the caller-supplied installed and provided sets.
/// - Then asks `pacman -T` whether an installed package is named `name` or provides it (alpm
///   dependency semantics). `pacman -Qqo` (file ownership) is no longer used, so file names
///   such as `true` do not count.
/// - Names starting with `-` and names pacman cannot answer for (missing or failing pacman)
///   are reported as not installed.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::{get_installed_packages, get_provided_packages, is_package_installed_or_provided};
///
/// let installed = get_installed_packages().unwrap();
/// let provided = get_provided_packages(&installed);
///
/// assert!(is_package_installed_or_provided("pacman", &installed, &provided));
/// ```
#[must_use]
pub fn is_package_installed_or_provided<S: BuildHasher>(
    name: &str,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
) -> bool {
    if installed.contains(name) || provided.contains(name) {
        return true;
    }

    run_deptest(&[name.to_string()])
        .satisfied(name)
        .unwrap_or(false)
}

/// What: Retrieve the full locally installed version (`[epoch:]pkgver-pkgrel`) of a package.
///
/// Inputs:
/// - `name`: Package to query via `pacman -Q -- name`.
///
/// Output:
/// - Returns `Ok(String)` with the version exactly as pacman prints it (e.g. `1:2.0-3`).
/// - Returns `Err(ArchToolkitError::PackageNotFound)` if the package is not installed.
/// - Returns `Err(ArchToolkitError::Parse)` if the version string cannot be parsed.
///
/// Details:
/// - Parses format: "name version"; the pkgrel is kept, so requirements such as `>=1.2-2`
///   can be checked against the result.
/// - Names starting with `-` return `PackageNotFound` without spawning pacman.
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
///
/// # Errors
///
/// - Returns `PackageNotFound` when the package is not installed (or the name starts with `-`).
/// - Returns `Parse` when pacman cannot be run or its output has no version.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::get_installed_full_version;
///
/// let version = get_installed_full_version("pacman")?;
/// println!("Installed version: {}", version);
/// # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
/// ```
pub fn get_installed_full_version(name: &str) -> Result<String> {
    query_installed_package(name).map(|(_, version)| version)
}

/// What: Run `pacman -Q -- name` and return the package line pacman printed.
///
/// Inputs:
/// - `name`: Package or virtual name to query.
///
/// Output:
/// - `Ok((package_name, full_version))` from the first output line.
///
/// Details:
/// - pacman falls back to a satisfier, so `pacman -Q rust` may print `rustup 1.29.3-1`; the
///   returned name lets callers tell a provider's line from the package itself.
/// - Same guards and errors as [`get_installed_full_version`].
pub(super) fn query_installed_package(name: &str) -> Result<(String, String)> {
    if is_option_like(name) {
        tracing::debug!("Skipping pacman -Q {}: operand starts with '-'", name);
        return Err(ArchToolkitError::PackageNotFound {
            package: name.to_string(),
        });
    }
    let output = Command::new("pacman")
        .args(["-Q", END_OF_OPTIONS, name])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| ArchToolkitError::Parse(format!("pacman -Q failed: {e}")))?;

    if !output.status.success() {
        return Err(ArchToolkitError::PackageNotFound {
            package: name.to_string(),
        });
    }

    let text = String::from_utf8_lossy(&output.stdout);
    if let Some((package, version)) = text.lines().next().and_then(|line| line.split_once(' ')) {
        return Ok((package.trim().to_string(), version.trim().to_string()));
    }

    Err(ArchToolkitError::Parse(format!(
        "Could not parse version from pacman -Q output for package '{name}'"
    )))
}

/// What: Retrieve the locally installed version of a package.
///
/// Inputs:
/// - `name`: Package to query via `pacman -Q`.
///
/// Output:
/// - Returns `Ok(String)` with the installed version string on success.
/// - Returns `Err(ArchToolkitError::PackageNotFound)` if the package is not installed.
/// - Returns `Err(ArchToolkitError::Parse)` if the version string cannot be parsed.
///
/// Details:
/// - Normalizes versions by removing revision suffixes to facilitate requirement comparisons.
/// - Parses format: "name version" or "name version-revision".
/// - Strips revision suffix (e.g., "1.2.3-1" -> "1.2.3").
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
/// - Deprecated since 0.4.0: use [`get_installed_full_version`], which keeps the pkgrel.
///
/// # Errors
///
/// - Returns `PackageNotFound` when the package is not installed.
/// - Returns `Parse` when the version string cannot be parsed from command output.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::get_installed_full_version;
///
/// let version = get_installed_full_version("pacman")?;
/// println!("Installed version: {}", version);
/// # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
/// ```
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::deps::get_installed_full_version` instead; this function strips the pkgrel, so requirements such as `>=1.2-2` cannot be checked against its result"
)]
pub fn get_installed_version(name: &str) -> Result<String> {
    get_installed_full_version(name).map(|version| strip_pkgrel_legacy(&version))
}

/// What: Reproduce the 0.3.0 pkgrel stripping of the deprecated version queries.
///
/// Inputs:
/// - `version`: Full version as printed by pacman.
///
/// Output:
/// - Text before the first `-` (`1:2.0-3` → `1:2.0`).
///
/// Details:
/// - Kept byte-identical to the old inline `split('-')` so deprecated callers see no change.
fn strip_pkgrel_legacy(version: &str) -> String {
    version.split('-').next().unwrap_or(version).to_string()
}

/// What: Full versions of all installed packages from one `pacman -Q` call.
///
/// Inputs:
/// - (none): Invokes `pacman -Q` to list every installed package with its version.
///
/// Output:
/// - Map from package name to `[epoch:]pkgver-pkgrel` exactly as pacman prints it.
/// - Empty map on failure (graceful degradation).
///
/// Details:
/// - One subprocess for the whole system — use this instead of calling
///   [`get_installed_full_version`] in a loop (e.g. build-preflight analysis of a
///   long dependency list).
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::get_installed_full_versions;
///
/// let versions = get_installed_full_versions();
/// if let Some(version) = versions.get("pacman") {
///     println!("pacman {version}");
/// }
/// ```
#[must_use]
pub fn get_installed_full_versions() -> HashMap<String, String> {
    tracing::debug!("Running: pacman -Q");
    let output = Command::new("pacman")
        .args(["-Q"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            text.lines()
                .filter_map(|line| {
                    let (name, version) = line.trim().split_once(' ')?;
                    Some((name.to_string(), version.trim().to_string()))
                })
                .collect()
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            tracing::error!("pacman -Q failed: {}", stderr);
            HashMap::new()
        }
        Err(e) => {
            tracing::error!("Failed to execute pacman -Q: {}", e);
            HashMap::new()
        }
    }
}

/// What: Retrieve the versions of all installed packages in one pacman invocation.
///
/// Inputs:
/// - (none): Invokes `pacman -Q` to list every installed package with its version.
///
/// Output:
/// - Map from package name to installed version (revision suffix stripped,
///   e.g. `1.2.3-1` -> `1.2.3`, matching the deprecated `get_installed_version`).
/// - Empty map on failure (graceful degradation).
///
/// Details:
/// - One subprocess for the whole system.
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
/// - Deprecated since 0.4.0: use [`get_installed_full_versions`], which keeps the pkgrel.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::get_installed_full_versions;
///
/// let versions = get_installed_full_versions();
/// if let Some(version) = versions.get("pacman") {
///     println!("pacman {version}");
/// }
/// ```
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::deps::get_installed_full_versions` instead; this function strips the pkgrel, so requirements such as `>=1.2-2` cannot be checked against its values"
)]
#[must_use]
pub fn get_installed_versions() -> HashMap<String, String> {
    get_installed_full_versions()
        .into_iter()
        .map(|(name, version)| (name, strip_pkgrel_legacy(&version)))
        .collect()
}

/// What: Enumerate foreign (locally installed, not in any sync repo) packages.
///
/// Inputs:
/// - (none): Invokes `pacman -Qqm` to list foreign package names.
///
/// Output:
/// - Set of package names whose repository is `local` (AUR builds, manual
///   installs); empty set on failure (graceful degradation).
///
/// Details:
/// - Equivalent to checking `pacman -Qi` `Repository: local` per package, but
///   in a single subprocess — use for batch local-package filtering.
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::get_foreign_packages;
///
/// let foreign = get_foreign_packages();
/// println!("{} foreign packages installed", foreign.len());
/// ```
#[must_use]
pub fn get_foreign_packages() -> HashSet<String> {
    tracing::debug!("Running: pacman -Qqm");
    let output = Command::new("pacman")
        .args(["-Qqm"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            text.lines()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        }
        // Non-zero exit also occurs when no foreign packages exist.
        Ok(_) => HashSet::new(),
        Err(e) => {
            tracing::error!("Failed to execute pacman -Qqm: {}", e);
            HashSet::new()
        }
    }
}

/// What: Full repository version (`[epoch:]pkgver-pkgrel`) of a package from `pacman -Si`.
///
/// Inputs:
/// - `name`: Package name looked up via `pacman -Si`.
///
/// Output:
/// - Returns `Some(String)` with the version exactly as the repositories advertise it.
/// - Returns `None` when not found, pacman is unavailable, or the name starts with `-`.
///
/// Details:
/// - Keeps the pkgrel, so pkgrel-only updates are visible.
/// - Parses "Version: x.y.z" line from pacman -Si output.
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
/// - Gracefully degrades by returning `None` if pacman is unavailable or package not found.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::get_available_full_version;
///
/// if let Some(version) = get_available_full_version("pacman") {
///     println!("Available version: {}", version);
/// }
/// ```
#[must_use]
pub fn get_available_full_version(name: &str) -> Option<String> {
    if is_option_like(name) {
        tracing::debug!("Skipping pacman -Si {}: operand starts with '-'", name);
        return None;
    }
    let output = Command::new("pacman")
        .args(["-Si", END_OF_OPTIONS, name])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        if line.starts_with("Version")
            && let Some(colon_pos) = line.find(':')
        {
            return Some(line[colon_pos + 1..].trim().to_string());
        }
    }
    None
}

/// What: Query the repositories for the latest available version of a package.
///
/// Inputs:
/// - `name`: Package name looked up via `pacman -Si`.
///
/// Output:
/// - Returns `Some(String)` with the version string advertised in the repositories.
/// - Returns `None` on failure (package not found in repos or command error).
///
/// Details:
/// - Strips revision suffixes (e.g., `-1`) so comparisons focus on the base semantic version.
/// - Gracefully degrades by returning `None` if pacman is unavailable or package not found.
/// - Deprecated since 0.4.0: use [`get_available_full_version`], which keeps the pkgrel.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::deps::get_available_full_version;
///
/// if let Some(version) = get_available_full_version("pacman") {
///     println!("Available version: {}", version);
/// }
/// ```
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::deps::get_available_full_version` instead; this function strips the pkgrel, so pkgrel-only updates are invisible"
)]
#[must_use]
pub fn get_available_version(name: &str) -> Option<String> {
    get_available_full_version(name).map(|version| strip_pkgrel_legacy(&version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_installed_packages_output() {
        // Test parsing logic with sample output
        let sample_output = "pacman\nfirefox\nvim\n";
        let packages: HashSet<String> = sample_output
            .lines()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(packages.len(), 3);
        assert!(packages.contains("pacman"));
        assert!(packages.contains("firefox"));
        assert!(packages.contains("vim"));
    }

    #[test]
    fn test_parse_upgradable_packages_output() {
        // Test parsing logic with sample output
        let sample_output =
            "firefox 121.0-1 -> 122.0-1\nvim 9.0.0000-1 -> 9.0.1000-1\npackage-name\n";
        let packages: HashSet<String> = sample_output
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                if line.is_empty() {
                    return None;
                }
                Some(line.find(' ').map_or_else(
                    || line.to_string(),
                    |space_pos| line[..space_pos].trim().to_string(),
                ))
            })
            .collect();
        assert_eq!(packages.len(), 3);
        assert!(packages.contains("firefox"));
        assert!(packages.contains("vim"));
        assert!(packages.contains("package-name"));
    }

    #[test]
    fn test_parse_installed_version_output() {
        // Test parsing logic with sample output
        let sample_output = "pacman 6.1.0-1\n";
        if let Some(line) = sample_output.lines().next()
            && let Some(space_pos) = line.find(' ')
        {
            let version = line[space_pos + 1..].trim();
            let version = version.split('-').next().unwrap_or(version);
            assert_eq!(version, "6.1.0");
        }
    }

    #[test]
    fn test_parse_available_version_output() {
        // Test parsing logic with sample output
        let sample_output =
            "Repository      : extra\nName            : pacman\nVersion         : 6.1.0-1\n";
        for line in sample_output.lines() {
            if line.starts_with("Version")
                && let Some(colon_pos) = line.find(':')
            {
                let version = line[colon_pos + 1..].trim();
                let version = version.split('-').next().unwrap_or(version);
                assert_eq!(version, "6.1.0");
                return;
            }
        }
        panic!("Version line not found");
    }

    #[test]
    fn test_get_provided_packages_returns_empty() {
        let installed = HashSet::from(["pacman".to_string()]);
        let provided = get_provided_packages(&installed);
        assert!(provided.is_empty());
    }

    #[test]
    fn test_is_package_installed_or_provided_direct_install() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        let installed = HashSet::from(["pacman".to_string(), "vim".to_string()]);
        let provided = HashSet::from(["arch-toolkit-virtual-fixture".to_string()]);
        assert!(is_package_installed_or_provided(
            "pacman", &installed, &provided
        ));
        assert!(is_package_installed_or_provided(
            "vim", &installed, &provided
        ));
        assert!(is_package_installed_or_provided(
            "arch-toolkit-virtual-fixture",
            &installed,
            &provided
        ));
        assert!(!is_package_installed_or_provided(
            "nonexistent",
            &installed,
            &provided
        ));
    }

    // Integration tests that require pacman - these are ignored by default
    #[test]
    #[ignore = "Requires pacman to be available"]
    fn test_get_installed_packages_integration() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        if let Ok(packages) = get_installed_packages() {
            // Should have at least some packages on a real system
            // But we can't assert exact count since it varies
            println!("Found {} installed packages", packages.len());
        }
    }

    #[test]
    #[ignore = "Requires pacman to be available"]
    fn test_get_upgradable_packages_integration() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        if let Ok(packages) = get_upgradable_packages() {
            // May be empty if system is up to date
            println!("Found {} upgradable packages", packages.len());
        }
    }

    #[test]
    #[ignore = "Requires pacman to be available and package to be installed"]
    #[allow(deprecated)]
    fn test_get_installed_version_integration() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        // Test with a package that should be installed (pacman itself)
        if let Ok(version) = get_installed_version("pacman") {
            assert_ne!(version, "");
            println!("Installed pacman version: {version}");
        }
    }

    #[test]
    #[ignore = "Requires pacman to be available and package in repos"]
    #[allow(deprecated)]
    fn test_get_available_version_integration() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        // Test with a package that should be in repos
        if let Some(version) = get_available_version("pacman") {
            assert_ne!(version, "");
            println!("Available pacman version: {version}");
        }
    }
}
