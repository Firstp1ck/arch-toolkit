//! Index module for package database queries and management.
//!
//! This module provides functionality for querying and managing package database information:
//!
//! - **Installed Package Queries** - Query installed packages using `pacman -Q*` commands
//! - **Explicit Package Tracking** - Track explicitly installed packages with different modes
//! - **Official Repository Queries** - Search and query official Arch Linux repositories
//! - **Index Fetching** - Fetch official package index from pacman or Arch Packages API
//!
//! # Features
//!
//! This module requires the `index` feature flag to be enabled:
//!
//! ```sh
//! cargo add arch-toolkit --features index
//! ```
//!
//! For fuzzy search functionality, enable the `fuzzy-search` feature:
//!
//! ```sh
//! cargo add arch-toolkit --features index,fuzzy-search
//! ```
//!
//! For API fallback when pacman is unavailable, enable the `aur` feature:
//!
//! ```sh
//! cargo add arch-toolkit --features index,aur
//! ```
//!
//! # Examples
//!
//! ## Query Installed Packages
//!
//! ```no_run
//! use arch_toolkit::index::{is_installed, try_refresh_installed_cache};
//!
//! // Direct query without caching; `Err` when pacman fails
//! let packages = try_refresh_installed_cache(None)?;
//! println!("Found {} installed packages", packages.len());
//!
//! // Check if a package is installed
//! if is_installed("vim", Some(&packages)) {
//!     println!("vim is installed");
//! }
//! # Ok::<(), arch_toolkit::index::IndexError>(())
//! ```
//!
//! ## Use Cache for Multiple Queries
//!
//! ```no_run
//! use arch_toolkit::index::{is_installed, try_refresh_installed_cache};
//! use std::collections::HashSet;
//!
//! let mut cache = HashSet::new();
//! // On failure the cache keeps its previous contents
//! try_refresh_installed_cache(Some(&mut cache))?;
//!
//! // Now use cache for fast lookups
//! for package in ["vim", "git", "python"] {
//!     if is_installed(package, Some(&cache)) {
//!         println!("{} is installed", package);
//!     }
//! }
//! # Ok::<(), arch_toolkit::index::IndexError>(())
//! ```
//!
//! ## Async Cache Refresh
//!
//! ```no_run
//! use arch_toolkit::index::try_refresh_installed_cache_async;
//! use std::collections::HashSet;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let mut cache = HashSet::new();
//! let packages = try_refresh_installed_cache_async(Some(&mut cache)).await?;
//! println!("Refreshed cache with {} packages", packages.len());
//! # Ok(())
//! # }
//! ```
//!
//! ## Query Explicit Packages
//!
//! ```no_run
//! use arch_toolkit::index::{InstalledPackagesMode, is_explicit, try_refresh_explicit_cache};
//! use std::collections::HashSet;
//!
//! let mut cache = HashSet::new();
//! // Get all explicitly installed packages
//! try_refresh_explicit_cache(InstalledPackagesMode::AllExplicit, Some(&mut cache))?;
//!
//! // Check if a package is explicitly installed
//! if is_explicit("vim", InstalledPackagesMode::AllExplicit, Some(&cache)) {
//!     println!("vim is explicitly installed");
//! }
//!
//! // Get only leaf packages (not required by others)
//! let leaf_packages = try_refresh_explicit_cache(InstalledPackagesMode::LeafOnly, None)?;
//! println!("Found {} leaf packages", leaf_packages.len());
//! # Ok::<(), arch_toolkit::index::IndexError>(())
//! ```
//!
//! ## Search Official Packages
//!
//! ```no_run
//! use arch_toolkit::index::{
//!     IndexFetchOptions, detect_enabled_repos, fetch_official_index_with_async, search_official,
//! };
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // Fetch the official index for the repositories in pacman.conf, in pacman.conf order
//! let report =
//!     fetch_official_index_with_async(detect_enabled_repos(), IndexFetchOptions::new()).await?;
//! for failure in &report.failures {
//!     eprintln!("skipped {failure}");
//! }
//! let index = report.index;
//!
//! // Search for packages (substring matching)
//! let results = search_official(&index, "vim", false);
//! for result in results {
//!     println!("{}: {}", result.package.name, result.package.version);
//! }
//!
//! // Fuzzy search (requires fuzzy-search feature)
//! let fuzzy_results = search_official(&index, "rg", true);
//! for result in fuzzy_results {
//!     println!("{} (score: {:?})", result.package.name, result.fuzzy_score);
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Get All Official Packages
//!
//! ```no_run
//! use arch_toolkit::index::{
//!     IndexFetchOptions, all_official, detect_enabled_repos, fetch_official_index_with,
//! };
//!
//! let index = fetch_official_index_with(&detect_enabled_repos(), &IndexFetchOptions::new())?.index;
//! let all_packages = all_official(&index);
//! println!("Found {} official packages", all_packages.len());
//! # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
//! ```
//!
//! ## Persist the Index to Disk
//!
//! ```no_run
//! use arch_toolkit::index::{
//!     IndexFetchOptions, detect_enabled_repos, fetch_official_index_with, load_from_disk,
//!     save_to_disk,
//! };
//! use std::path::Path;
//!
//! let path = Path::new("official_index.json");
//!
//! // Load a cached index, falling back to a fresh fetch
//! let index = match load_from_disk(path) {
//!     Ok(index) => index,
//!     Err(_) => {
//!         fetch_official_index_with(&detect_enabled_repos(), &IndexFetchOptions::new())?.index
//!     }
//! };
//!
//! // Save the index for the next session
//! save_to_disk(&index, path)?;
//! # Ok::<(), arch_toolkit::error::ArchToolkitError>(())
//! ```

mod explicit;
mod fetch;
mod installed;
mod mirrors;
mod persist;
mod query;
mod refresh;

// Re-export types from types module
pub use crate::error::IndexError;
pub use crate::types::index::{
    IndexFetchOptions, IndexFetchReport, IndexQueryResult, InstalledPackagesMode,
    MirrorDiscoveryLimits, MirrorInfo, OfficialIndex, OfficialPackage, RepoFailureKind,
    RepoFetchFailure,
};

// Re-export installed functions
#[allow(deprecated)]
pub use installed::{
    get_installed_packages, refresh_installed_cache, refresh_installed_cache_async,
};
pub use installed::{is_installed, try_refresh_installed_cache, try_refresh_installed_cache_async};

// Re-export explicit functions
pub use explicit::{is_explicit, try_refresh_explicit_cache, try_refresh_explicit_cache_async};
#[allow(deprecated)]
pub use explicit::{refresh_explicit_cache, refresh_explicit_cache_async};

// Re-export query functions
pub use query::{all_official, search_official};

// Re-export caller-client mirror discovery and pure mirrorlist generation
pub use mirrors::{
    ARCH_MIRROR_STATUS_URL, MAX_MIRRORLIST_BYTES, fetch_arch_mirrors, fetch_mirrors_from,
    generate_mirrorlist,
};

// Re-export cancellable background refresh
pub use refresh::{IndexRefreshHandle, spawn_index_refresh, try_spawn_index_refresh};

// Re-export fetch functions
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

// Re-export persist functions
pub use persist::{
    load_from_disk, load_from_disk_or_default, save_to_disk, save_to_disk_if_nonempty,
};
#[cfg(feature = "index")]
pub use persist::{load_from_disk_async, save_to_disk_async};
