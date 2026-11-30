//! Explicit package query functions for the index module.

use std::collections::HashSet;
use std::process::{Command, Stdio};

use super::installed::query_package_names;
use crate::cli_operands::{END_OF_OPTIONS, is_option_like};
use crate::error::{ArchToolkitError, IndexError, Result};
use crate::types::index::InstalledPackagesMode;

/// What: pacman arguments listing explicitly installed packages for a mode.
///
/// Inputs:
/// - `mode`: `LeafOnly` or `AllExplicit`.
///
/// Output:
/// - `["-Qetq"]` for `LeafOnly`, `["-Qeq"]` for `AllExplicit`.
///
/// Details:
/// - `-Qetq`: explicitly installed and not required by another package.
const fn explicit_query_args(mode: InstalledPackagesMode) -> &'static [&'static str] {
    match mode {
        InstalledPackagesMode::LeafOnly => &["-Qetq"],
        InstalledPackagesMode::AllExplicit => &["-Qeq"],
    }
}

/// What: Query explicitly installed packages and optionally replace a cache, reporting failures.
///
/// Inputs:
/// - `mode`: `LeafOnly` (`pacman -Qetq`) or `AllExplicit` (`pacman -Qeq`).
/// - `cache`: Optional cache to replace with the result on success.
///
/// Output:
/// - `Ok(HashSet<String>)` with the explicitly installed package names.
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
/// - `IndexError::ToolFailed { command: "pacman -Qetq" | "pacman -Qeq", .. }` when pacman fails.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::{InstalledPackagesMode, try_refresh_explicit_cache};
/// use std::collections::HashSet;
///
/// let mut cache = HashSet::new();
/// let packages = try_refresh_explicit_cache(InstalledPackagesMode::AllExplicit, Some(&mut cache))?;
/// println!("Found {} explicitly installed packages", packages.len());
/// # Ok::<(), arch_toolkit::index::IndexError>(())
/// ```
#[allow(clippy::implicit_hasher)]
pub fn try_refresh_explicit_cache(
    mode: InstalledPackagesMode,
    cache: Option<&mut HashSet<String>>,
) -> std::result::Result<HashSet<String>, IndexError> {
    let packages = query_package_names(explicit_query_args(mode))?;
    if let Some(cache_ref) = cache {
        cache_ref.clone_from(&packages);
    }
    Ok(packages)
}

/// What: Async twin of [`try_refresh_explicit_cache`].
///
/// Inputs:
/// - `mode`: `LeafOnly` or `AllExplicit`.
/// - `cache`: Optional cache to replace with the result on success.
///
/// Output:
/// - Same as [`try_refresh_explicit_cache`].
///
/// Details:
/// - Runs pacman in `tokio::task::spawn_blocking`; the cache is updated after the task
///   completes, and only on success.
///
/// # Errors
///
/// - Every error of [`try_refresh_explicit_cache`], plus `IndexError::TaskFailed` when the
///   blocking task fails to join.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::{InstalledPackagesMode, try_refresh_explicit_cache_async};
/// use std::collections::HashSet;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let mut cache = HashSet::new();
/// let packages =
///     try_refresh_explicit_cache_async(InstalledPackagesMode::LeafOnly, Some(&mut cache)).await?;
/// println!("Found {} leaf packages", packages.len());
/// # Ok(())
/// # }
/// ```
#[allow(clippy::implicit_hasher)]
pub async fn try_refresh_explicit_cache_async(
    mode: InstalledPackagesMode,
    cache: Option<&mut HashSet<String>>,
) -> std::result::Result<HashSet<String>, IndexError> {
    let packages = tokio::task::spawn_blocking(move || try_refresh_explicit_cache(mode, None))
        .await
        .map_err(|e| IndexError::TaskFailed {
            message: e.to_string(),
        })??;
    if let Some(cache_ref) = cache {
        cache_ref.clone_from(&packages);
    }
    Ok(packages)
}

/// What: Legacy lenient explicit-package query shared by the deprecated functions.
///
/// Inputs:
/// - `mode`: `LeafOnly` or `AllExplicit`.
/// - `cache`: Optional cache to replace with the result.
///
/// Output:
/// - The installed names; an empty set when pacman fails.
///
/// Details:
/// - Logs the failure at error level and, as in 0.3.0, clears the cache on failure.
fn refresh_explicit_lenient(
    mode: InstalledPackagesMode,
    cache: Option<&mut HashSet<String>>,
) -> HashSet<String> {
    let packages = query_package_names(explicit_query_args(mode)).unwrap_or_else(|error| {
        tracing::error!("{error}");
        HashSet::new()
    });
    if let Some(cache_ref) = cache {
        cache_ref.clone_from(&packages);
    }
    packages
}

/// What: Query pacman for explicitly installed packages and optionally update a cache.
///
/// Inputs:
/// - `mode`: Filter mode determining which packages to query (`LeafOnly` or `AllExplicit`).
/// - `cache`: Optional mutable reference to a `HashSet<String>` to update with results.
///
/// Output:
/// - Returns `Ok(HashSet<String>)` containing explicitly installed package names.
/// - Returns `Ok(HashSet::new())` on failure (graceful degradation).
///
/// Details:
/// - Uses `pacman -Qetq` for `LeafOnly` mode (explicitly installed AND not required).
/// - Uses `pacman -Qeq` for `AllExplicit` mode (all explicitly installed).
/// - If `cache` is provided, updates it with the results (cleared on failure).
/// - Sets `LC_ALL=C` and `LANG=C` for consistent locale-independent output.
/// - Logs errors for diagnostics but returns empty set to avoid blocking operations.
/// - Deprecated: use [`try_refresh_explicit_cache`], which returns `Err` and leaves the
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
/// use arch_toolkit::index::{InstalledPackagesMode, try_refresh_explicit_cache};
/// use std::collections::HashSet;
///
/// let mut cache = HashSet::new();
/// // Was: refresh_explicit_cache(InstalledPackagesMode::AllExplicit, Some(&mut cache))
/// let packages = try_refresh_explicit_cache(InstalledPackagesMode::AllExplicit, Some(&mut cache))?;
/// println!("Found {} explicitly installed packages", packages.len());
/// # Ok::<(), arch_toolkit::index::IndexError>(())
/// ```
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::index::try_refresh_explicit_cache` instead; this function clears the cache and returns an empty set when pacman fails"
)]
#[allow(clippy::implicit_hasher)]
pub fn refresh_explicit_cache(
    mode: InstalledPackagesMode,
    cache: Option<&mut HashSet<String>>,
) -> Result<HashSet<String>> {
    Ok(refresh_explicit_lenient(mode, cache))
}

/// What: Query pacman for explicitly installed packages asynchronously and optionally update a cache.
///
/// Inputs:
/// - `mode`: Filter mode determining which packages to query (`LeafOnly` or `AllExplicit`).
/// - `cache`: Optional mutable reference to a `HashSet<String>` to update with results.
///
/// Output:
/// - Returns a future that resolves to `Result<HashSet<String>>` containing explicitly installed package names.
///
/// Details:
/// - Uses `tokio::task::spawn_blocking` to run the sync version in a blocking task.
/// - If `cache` is provided, updates it with the results after the task completes.
/// - The cache parameter must be `Send` and `Sync` to be used across async boundaries.
/// - Deprecated: use [`try_refresh_explicit_cache_async`], which returns `Err` and leaves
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
/// use arch_toolkit::index::{InstalledPackagesMode, try_refresh_explicit_cache_async};
/// use std::collections::HashSet;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let mut cache = HashSet::new();
/// // Was: refresh_explicit_cache_async(InstalledPackagesMode::LeafOnly, Some(&mut cache)).await?
/// let packages =
///     try_refresh_explicit_cache_async(InstalledPackagesMode::LeafOnly, Some(&mut cache)).await?;
/// println!("Found {} leaf packages", packages.len());
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "index")]
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::index::try_refresh_explicit_cache_async` instead; this function clears the cache and returns an empty set when pacman fails"
)]
#[allow(clippy::implicit_hasher)]
pub async fn refresh_explicit_cache_async(
    mode: InstalledPackagesMode,
    cache: Option<&mut HashSet<String>>,
) -> Result<HashSet<String>> {
    let packages = tokio::task::spawn_blocking(move || refresh_explicit_lenient(mode, None))
        .await
        .map_err(|e| ArchToolkitError::Parse(format!("Blocking task failed: {e}")))?;
    if let Some(cache_ref) = cache {
        cache_ref.clone_from(&packages);
    }
    Ok(packages)
}

/// What: Check if a package is explicitly installed, using cache if provided or querying pacman directly.
///
/// Inputs:
/// - `name`: Package name to check.
/// - `mode`: Filter mode for query type (`LeafOnly` or `AllExplicit`).
/// - `cache`: Optional reference to a `HashSet<String>` containing explicit package names.
///
/// Output:
/// - Returns `true` if the package is explicitly installed, `false` otherwise.
///
/// Details:
/// - If `cache` is provided, checks membership in the cache (O(1) lookup).
/// - If `cache` is `None`, queries pacman directly using the appropriate command for the mode.
/// - Gracefully degrades: returns `false` on error.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::{is_explicit, InstalledPackagesMode};
/// use std::collections::HashSet;
///
/// let cache = HashSet::from(["vim".to_string(), "git".to_string()]);
/// assert!(is_explicit("vim", InstalledPackagesMode::AllExplicit, Some(&cache)));
/// assert!(!is_explicit("nonexistent", InstalledPackagesMode::AllExplicit, Some(&cache)));
/// ```
#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn is_explicit(
    name: &str,
    mode: InstalledPackagesMode,
    cache: Option<&HashSet<String>>,
) -> bool {
    if let Some(cache_ref) = cache {
        return cache_ref.contains(name);
    }

    if is_option_like(name) {
        tracing::debug!("Skipping pacman -Qe {}: operand starts with '-'", name);
        return false;
    }

    // Query pacman directly if no cache
    let args: &[&str] = match mode {
        InstalledPackagesMode::LeafOnly => &["-Qet", END_OF_OPTIONS, name],
        InstalledPackagesMode::AllExplicit => &["-Qe", END_OF_OPTIONS, name],
    };

    tracing::debug!("Running: pacman {:?}", args);
    let output = Command::new("pacman")
        .args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();

    match output {
        Ok(output) => output.status.success(),
        Err(e) => {
            tracing::error!("Failed to execute pacman {:?}: {}", args, e);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    /// What: Verify `refresh_explicit_cache` updates cache when provided.
    ///
    /// Inputs:
    /// - Empty cache and function call with cache parameter.
    ///
    /// Output:
    /// - Cache is populated with results (if pacman is available).
    ///
    /// Details:
    /// - Tests that cache parameter is updated correctly for both modes.
    #[allow(deprecated)]
    fn refresh_explicit_cache_updates_cache() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        let mut cache = HashSet::new();
        let _result = refresh_explicit_cache(InstalledPackagesMode::AllExplicit, Some(&mut cache));
        // Cache should be updated (may be empty if pacman unavailable, which is OK)
    }

    #[test]
    /// What: Verify `refresh_explicit_cache` works without cache parameter.
    ///
    /// Inputs:
    /// - Function call without cache parameter for both modes.
    ///
    /// Output:
    /// - Returns `HashSet` (may be empty if pacman unavailable).
    ///
    /// Details:
    /// - Tests that function works correctly when no cache is provided.
    #[allow(deprecated)]
    fn refresh_explicit_cache_without_cache() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        let result_leaf = refresh_explicit_cache(InstalledPackagesMode::LeafOnly, None);
        assert!(result_leaf.is_ok());

        let result_all = refresh_explicit_cache(InstalledPackagesMode::AllExplicit, None);
        assert!(result_all.is_ok());
    }

    #[test]
    /// What: Verify `is_explicit` uses cache when provided.
    ///
    /// Inputs:
    /// - Package name, mode, and cache containing the package.
    ///
    /// Output:
    /// - Returns `true` for cached package, `false` for non-cached package.
    ///
    /// Details:
    /// - Tests that cache lookup works correctly for both modes.
    fn is_explicit_uses_cache() {
        let cache = HashSet::from(["vim".to_string(), "git".to_string()]);
        assert!(is_explicit(
            "vim",
            InstalledPackagesMode::AllExplicit,
            Some(&cache)
        ));
        assert!(is_explicit(
            "git",
            InstalledPackagesMode::LeafOnly,
            Some(&cache)
        ));
        assert!(!is_explicit(
            "nonexistent",
            InstalledPackagesMode::AllExplicit,
            Some(&cache)
        ));
    }

    #[test]
    /// What: Verify `is_explicit` queries pacman when cache is not provided.
    ///
    /// Inputs:
    /// - Package name and mode without cache parameter.
    ///
    /// Output:
    /// - Returns result from pacman query (may be false if pacman unavailable).
    ///
    /// Details:
    /// - Tests that function falls back to direct pacman query for both modes.
    fn is_explicit_without_cache() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        // This will query pacman directly
        // Result depends on system state, but should not panic
        let _result_leaf = is_explicit("vim", InstalledPackagesMode::LeafOnly, None);
        let _result_all = is_explicit("vim", InstalledPackagesMode::AllExplicit, None);
    }

    #[cfg(feature = "index")]
    #[tokio::test]
    /// What: Verify `refresh_explicit_cache_async` works asynchronously.
    ///
    /// Inputs:
    /// - Async function call with optional cache for both modes.
    ///
    /// Output:
    /// - Returns future that resolves to `HashSet`.
    ///
    /// Details:
    /// - Tests that async version works correctly for both modes.
    #[allow(deprecated)]
    async fn refresh_explicit_cache_async_works() {
        #[cfg(unix)]
        let _tools = crate::test_support::ToolPathGuard::host();
        let mut cache = HashSet::new();
        let result =
            refresh_explicit_cache_async(InstalledPackagesMode::AllExplicit, Some(&mut cache))
                .await;
        assert!(result.is_ok());
        // Result may be empty if pacman unavailable, which is graceful degradation
    }
}
