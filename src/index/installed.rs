//! Installed package query functions for the index module.

use std::collections::HashSet;
use std::process::{Command, Stdio};

use crate::cli_operands::{END_OF_OPTIONS, is_option_like};
use crate::error::{ArchToolkitError, IndexError, Result};

/// What: Run `pacman <args>` and collect one trimmed, non-empty name per stdout line.
///
/// Inputs:
/// - `args`: pacman arguments, for example `["-Qq"]`.
///
/// Output:
/// - `Ok(HashSet<String>)` with the names on success.
///
/// Details:
/// - Sets `LC_ALL=C`/`LANG=C` and a null stdin.
///
/// # Errors
///
/// - `IndexError::ToolMissing` when pacman is not installed.
/// - `IndexError::Spawn` when pacman cannot be started for another reason.
/// - `IndexError::ToolFailed` with the exit code and trimmed stderr when pacman fails.
pub(super) fn query_package_names(
    args: &[&str],
) -> std::result::Result<HashSet<String>, IndexError> {
    let command = format!("pacman {}", args.join(" "));
    tracing::debug!("Running: {}", command);
    let output = Command::new("pacman")
        .args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|source| {
            if source.kind() == std::io::ErrorKind::NotFound {
                IndexError::ToolMissing {
                    tool: "pacman".to_string(),
                }
            } else {
                IndexError::Spawn {
                    command: command.clone(),
                    source,
                }
            }
        })?;

    if !output.status.success() {
        return Err(IndexError::ToolFailed {
            command,
            status: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let packages: HashSet<String> = text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    tracing::debug!("{} returned {} packages", command, packages.len());
    Ok(packages)
}

/// What: Query installed packages and optionally replace a cache, reporting failures.
///
/// Inputs:
/// - `cache`: Optional cache to replace with the result on success.
///
/// Output:
/// - `Ok(HashSet<String>)` with all installed package names (`pacman -Qq`).
///
/// Details:
/// - On success the cache is replaced with the result. On failure `Err` is returned and
///   the cache is left untouched.
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
///
/// # Errors
///
/// - `IndexError::ToolMissing` when pacman is not installed.
/// - `IndexError::Spawn` when pacman cannot be started for another reason.
/// - `IndexError::ToolFailed { command: "pacman -Qq", .. }` when pacman fails.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::try_refresh_installed_cache;
/// use std::collections::HashSet;
///
/// let mut cache = HashSet::new();
/// let packages = try_refresh_installed_cache(Some(&mut cache))?;
/// println!("Found {} installed packages", packages.len());
/// # Ok::<(), arch_toolkit::index::IndexError>(())
/// ```
#[allow(clippy::implicit_hasher)]
pub fn try_refresh_installed_cache(
    cache: Option<&mut HashSet<String>>,
) -> std::result::Result<HashSet<String>, IndexError> {
    let packages = query_package_names(&["-Qq"])?;
    if let Some(cache_ref) = cache {
        cache_ref.clone_from(&packages);
    }
    Ok(packages)
}

/// What: Async twin of [`try_refresh_installed_cache`].
///
/// Inputs:
/// - `cache`: Optional cache to replace with the result on success.
///
/// Output:
/// - Same as [`try_refresh_installed_cache`].
///
/// Details:
/// - Runs pacman in `tokio::task::spawn_blocking`; the cache is updated after the task
///   completes, and only on success.
///
/// # Errors
///
/// - Every error of [`try_refresh_installed_cache`], plus `IndexError::TaskFailed` when the
///   blocking task fails to join.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::try_refresh_installed_cache_async;
/// use std::collections::HashSet;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let mut cache = HashSet::new();
/// let packages = try_refresh_installed_cache_async(Some(&mut cache)).await?;
/// println!("Found {} installed packages", packages.len());
/// # Ok(())
/// # }
/// ```
#[allow(clippy::implicit_hasher)]
pub async fn try_refresh_installed_cache_async(
    cache: Option<&mut HashSet<String>>,
) -> std::result::Result<HashSet<String>, IndexError> {
    let packages = tokio::task::spawn_blocking(|| try_refresh_installed_cache(None))
        .await
        .map_err(|e| IndexError::TaskFailed {
            message: e.to_string(),
        })??;
    if let Some(cache_ref) = cache {
        cache_ref.clone_from(&packages);
    }
    Ok(packages)
}

/// What: Legacy lenient installed-package query shared by the deprecated functions.
///
/// Inputs:
/// - `cache`: Optional cache to replace with the result.
///
/// Output:
/// - The installed names; an empty set when pacman fails.
///
/// Details:
/// - Logs the failure at error level and, as in 0.3.0, clears the cache on failure.
fn refresh_installed_lenient(cache: Option<&mut HashSet<String>>) -> HashSet<String> {
    let packages = query_package_names(&["-Qq"]).unwrap_or_else(|error| {
        tracing::error!("{error}");
        HashSet::new()
    });
    if let Some(cache_ref) = cache {
        cache_ref.clone_from(&packages);
    }
    packages
}

/// What: Query pacman for all installed packages and optionally update a cache.
///
/// Inputs:
/// - `cache`: Optional mutable reference to a `HashSet<String>` to update with results.
///
/// Output:
/// - Returns `Ok(HashSet<String>)` containing all installed package names.
/// - Returns `Ok(HashSet::new())` on failure (graceful degradation).
///
/// Details:
/// - Uses `pacman -Qq` to query the local database.
/// - If `cache` is provided, updates it with the results (cleared on failure).
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
/// - Logs errors for diagnostics but returns empty set to avoid blocking operations.
/// - Deprecated: use [`try_refresh_installed_cache`], which returns `Err` and leaves the
///   cache untouched when pacman fails.
///
/// # Errors
///
/// This function does not return errors - it gracefully degrades by returning an empty set.
/// Errors are logged using `tracing::error` for diagnostics.
///
/// # Example
///
/// Migration to the replacement:
///
/// ```no_run
/// use arch_toolkit::index::try_refresh_installed_cache;
/// use std::collections::HashSet;
///
/// let mut cache = HashSet::new();
/// // Was: refresh_installed_cache(Some(&mut cache))
/// let packages = try_refresh_installed_cache(Some(&mut cache))?;
/// println!("Found {} installed packages", packages.len());
/// # Ok::<(), arch_toolkit::index::IndexError>(())
/// ```
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::index::try_refresh_installed_cache` instead; this function clears the cache and returns an empty set when pacman fails"
)]
#[allow(clippy::implicit_hasher)]
pub fn refresh_installed_cache(cache: Option<&mut HashSet<String>>) -> Result<HashSet<String>> {
    Ok(refresh_installed_lenient(cache))
}

/// What: Query pacman for all installed packages asynchronously and optionally update a cache.
///
/// Inputs:
/// - `cache`: Optional mutable reference to a `HashSet<String>` to update with results.
///
/// Output:
/// - Returns a future that resolves to `Result<HashSet<String>>` containing all installed package names.
///
/// Details:
/// - Uses `tokio::task::spawn_blocking` to run the sync version in a blocking task.
/// - If `cache` is provided, updates it with the results after the task completes.
/// - The cache parameter must be `Send` and `Sync` to be used across async boundaries.
/// - Deprecated: use [`try_refresh_installed_cache_async`], which returns `Err` and leaves
///   the cache untouched when pacman fails.
///
/// # Errors
///
/// Returns `Err` if the blocking task fails, otherwise returns the same result as the sync version.
///
/// # Example
///
/// Migration to the replacement:
///
/// ```no_run
/// use arch_toolkit::index::try_refresh_installed_cache_async;
/// use std::collections::HashSet;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let mut cache = HashSet::new();
/// // Was: refresh_installed_cache_async(Some(&mut cache)).await?
/// let packages = try_refresh_installed_cache_async(Some(&mut cache)).await?;
/// println!("Found {} installed packages", packages.len());
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "index")]
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::index::try_refresh_installed_cache_async` instead; this function clears the cache and returns an empty set when pacman fails"
)]
#[allow(clippy::implicit_hasher)]
pub async fn refresh_installed_cache_async(
    cache: Option<&mut HashSet<String>>,
) -> Result<HashSet<String>> {
    let packages = tokio::task::spawn_blocking(|| refresh_installed_lenient(None))
        .await
        .map_err(|e| ArchToolkitError::Parse(format!("Blocking task failed: {e}")))?;
    if let Some(cache_ref) = cache {
        cache_ref.clone_from(&packages);
    }
    Ok(packages)
}

/// What: Check if a package is installed, using cache if provided or querying pacman directly.
///
/// Inputs:
/// - `name`: Package name to check.
/// - `cache`: Optional reference to a `HashSet<String>` containing installed package names.
///
/// Output:
/// - Returns `true` if the package is installed, `false` otherwise.
///
/// Details:
/// - If `cache` is provided, checks membership in the cache (O(1) lookup).
/// - If `cache` is `None`, queries pacman directly using `pacman -Q`.
/// - Gracefully degrades: returns `false` on error.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::is_installed;
/// use std::collections::HashSet;
///
/// let cache = HashSet::from(["vim".to_string(), "git".to_string()]);
/// assert!(is_installed("vim", Some(&cache)));
/// assert!(!is_installed("nonexistent", Some(&cache)));
/// ```
#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn is_installed(name: &str, cache: Option<&HashSet<String>>) -> bool {
    if let Some(cache_ref) = cache {
        return cache_ref.contains(name);
    }

    if is_option_like(name) {
        tracing::debug!("Skipping pacman -Q {}: operand starts with '-'", name);
        return false;
    }

    // Query pacman directly if no cache
    tracing::debug!("Running: pacman -Q {}", name);
    let output = Command::new("pacman")
        .args(["-Q", END_OF_OPTIONS, name])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();

    match output {
        Ok(output) => output.status.success(),
        Err(e) => {
            tracing::error!("Failed to execute pacman -Q {}: {}", name, e);
            false
        }
    }
}

/// What: Query pacman directly for all installed packages without caching.
///
/// Inputs:
/// - None: Invokes `pacman -Qq` to query the local database.
///
/// Output:
/// - Returns `Ok(HashSet<String>)` containing all installed package names.
/// - Returns `Ok(HashSet::new())` on failure (graceful degradation).
///
/// Details:
/// - Direct query to pacman, no caching involved.
/// - Reuses the same logic as `refresh_installed_cache` but without cache parameter.
/// - Deprecated: use [`try_refresh_installed_cache`] with `None`, which returns `Err` when
///   pacman fails.
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
///
/// # Errors
///
/// This function does not return errors - it gracefully degrades by returning an empty set.
/// Errors are logged using `tracing::error` for diagnostics.
///
/// # Example
///
/// Migration to the replacement:
///
/// ```no_run
/// use arch_toolkit::index::try_refresh_installed_cache;
///
/// // Was: let packages = get_installed_packages()?;
/// let packages = try_refresh_installed_cache(None)?;
/// println!("Found {} installed packages", packages.len());
/// # Ok::<(), arch_toolkit::index::IndexError>(())
/// ```
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::index::try_refresh_installed_cache(None)` (or `arch_toolkit::deps::get_installed_packages` with the `deps` feature) instead; this function returns an empty set when pacman fails"
)]
pub fn get_installed_packages() -> Result<HashSet<String>> {
    Ok(refresh_installed_lenient(None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    /// What: Verify `refresh_installed_cache` updates cache when provided.
    ///
    /// Inputs:
    /// - Empty cache and function call with cache parameter.
    ///
    /// Output:
    /// - Cache is populated with results (if pacman is available).
    ///
    /// Details:
    /// - Tests that cache parameter is updated correctly.
    #[allow(deprecated)]
    fn refresh_installed_cache_updates_cache() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        let mut cache = HashSet::new();
        let _result = refresh_installed_cache(Some(&mut cache));
        // Cache should be updated (may be empty if pacman unavailable, which is OK)
        // We can't assert specific contents without knowing system state
    }

    #[test]
    /// What: Verify `refresh_installed_cache` works without cache parameter.
    ///
    /// Inputs:
    /// - Function call without cache parameter.
    ///
    /// Output:
    /// - Returns `HashSet` (may be empty if pacman unavailable).
    ///
    /// Details:
    /// - Tests that function works correctly when no cache is provided.
    #[allow(deprecated)]
    fn refresh_installed_cache_without_cache() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        let result = refresh_installed_cache(None);
        assert!(result.is_ok());
        // Result may be empty if pacman unavailable, which is graceful degradation
    }

    #[test]
    /// What: Verify `is_installed` uses cache when provided.
    ///
    /// Inputs:
    /// - Package name and cache containing the package.
    ///
    /// Output:
    /// - Returns `true` for cached package, `false` for non-cached package.
    ///
    /// Details:
    /// - Tests that cache lookup works correctly.
    fn is_installed_uses_cache() {
        let cache = HashSet::from(["vim".to_string(), "git".to_string()]);
        assert!(is_installed("vim", Some(&cache)));
        assert!(is_installed("git", Some(&cache)));
        assert!(!is_installed("nonexistent", Some(&cache)));
    }

    #[test]
    /// What: Verify `is_installed` queries pacman when cache is not provided.
    ///
    /// Inputs:
    /// - Package name without cache parameter.
    ///
    /// Output:
    /// - Returns result from pacman query (may be false if pacman unavailable).
    ///
    /// Details:
    /// - Tests that function falls back to direct pacman query.
    fn is_installed_without_cache() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        // This will query pacman directly
        // Result depends on system state, but should not panic
        let _result = is_installed("vim", None);
    }

    #[test]
    /// What: Verify `get_installed_packages` returns `HashSet`.
    ///
    /// Inputs:
    /// - None: Direct query to pacman.
    ///
    /// Output:
    /// - Returns `Ok(HashSet<String>)` (may be empty if pacman unavailable).
    ///
    /// Details:
    /// - Tests that function returns correct type and handles errors gracefully.
    #[allow(deprecated)]
    fn get_installed_packages_returns_hashset() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        let result = get_installed_packages();
        assert!(result.is_ok());
        // Result may be empty if pacman unavailable, which is graceful degradation
    }

    #[cfg(feature = "index")]
    #[tokio::test]
    /// What: Verify `refresh_installed_cache_async` works asynchronously.
    ///
    /// Inputs:
    /// - Async function call with optional cache.
    ///
    /// Output:
    /// - Returns future that resolves to `HashSet`.
    ///
    /// Details:
    /// - Tests that async version works correctly.
    #[allow(deprecated)]
    async fn refresh_installed_cache_async_works() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        let mut cache = HashSet::new();
        let result = refresh_installed_cache_async(Some(&mut cache)).await;
        assert!(result.is_ok());
        // Result may be empty if pacman unavailable, which is graceful degradation
    }
}
