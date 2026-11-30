//! Unified error type for arch-toolkit.

use thiserror::Error;

#[cfg(feature = "index")]
use crate::types::index::RepoFetchFailure;

/// Unified error type for all arch-toolkit operations.
///
/// This error type covers all possible failure modes across different modules,
/// providing clear, actionable error messages.
///
/// Matching: this enum is exhaustive today, but its `aur`-only variants appear when
/// any crate in the build enables `aur`, and a future breaking release will mark it
/// `#[non_exhaustive]`. Keep a wildcard arm. The index APIs added in 0.4.0 return the
/// typed `index::IndexError`, which converts into this type with `?`.
#[derive(Error, Debug)]
pub enum ArchToolkitError {
    /// Network or HTTP request error.
    ///
    /// Note: For AUR operations, prefer using operation-specific error variants
    /// (`SearchFailed`, `InfoFailed`, `CommentsFailed`, `PkgbuildFailed`) to preserve context.
    /// This variant is retained for client initialization and non-AUR operations.
    #[cfg(feature = "aur")]
    #[error("Network error: {0}")]
    Network(reqwest::Error),

    /// AUR search operation failed.
    #[cfg(feature = "aur")]
    #[error("AUR search failed for query '{query}': {source}")]
    SearchFailed {
        /// The search query that failed.
        query: String,
        /// The underlying network error.
        #[source]
        source: reqwest::Error,
    },

    /// AUR info fetch operation failed.
    #[cfg(feature = "aur")]
    #[error("AUR info fetch failed for packages [{packages}]: {source}")]
    InfoFailed {
        /// Comma-separated list of package names that failed.
        packages: String,
        /// The underlying network error.
        #[source]
        source: reqwest::Error,
    },

    /// AUR comments fetch operation failed.
    #[cfg(feature = "aur")]
    #[error("AUR comments fetch failed for package '{package}': {source}")]
    CommentsFailed {
        /// The package name that failed.
        package: String,
        /// The underlying network error.
        #[source]
        source: reqwest::Error,
    },

    /// PKGBUILD fetch operation failed.
    #[cfg(feature = "aur")]
    #[error("PKGBUILD fetch failed for package '{package}': {source}")]
    PkgbuildFailed {
        /// The package name that failed.
        package: String,
        /// The underlying network error.
        #[source]
        source: reqwest::Error,
    },

    /// JSON parsing error.
    #[error("JSON parsing error: {0}")]
    Json(#[from] serde_json::Error),

    /// File I/O error with path context.
    #[error("I/O error at '{path}': {source}")]
    Io {
        /// The file path where the I/O operation failed.
        path: String,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Custom parsing error with message.
    #[error("Parse error: {0}")]
    Parse(String),

    /// Rate limiting error with optional retry-after information.
    #[error("Rate limited by server{0}", .retry_after.map(|s| format!(" (retry after {s}s)")).unwrap_or_default())]
    RateLimited {
        /// Optional retry-after value in seconds from server.
        retry_after: Option<u64>,
    },

    /// Package not found (enhanced with package name).
    #[error("Package '{package}' not found")]
    PackageNotFound {
        /// The package name that was not found.
        package: String,
    },

    /// Invalid input parameter.
    #[error("Invalid input: {0}")]
    InvalidInput(String),

    /// Empty input provided where a value is required.
    #[error("Empty {field}: {message}")]
    EmptyInput {
        /// The field name that is empty.
        field: String,
        /// Detailed message about why the field cannot be empty.
        message: String,
    },

    /// Package name contains invalid characters or format.
    #[error("Invalid package name '{name}': {reason}")]
    InvalidPackageName {
        /// The invalid package name.
        name: String,
        /// Reason why the package name is invalid.
        reason: String,
    },

    /// Search query validation failed.
    #[error("Invalid search query: {reason}")]
    InvalidSearchQuery {
        /// Reason why the search query is invalid.
        reason: String,
    },

    /// Input exceeds the maximum byte length.
    #[error("{field} exceeds maximum length of {max_length} bytes (got {actual_length})")]
    InputTooLong {
        /// The field name that is too long.
        field: String,
        /// Maximum allowed length in bytes.
        max_length: usize,
        /// Actual length of the input in bytes.
        actual_length: usize,
    },
}

#[cfg(feature = "aur")]
impl ArchToolkitError {
    /// What: Create a `SearchFailed` error with query context.
    ///
    /// Inputs:
    /// - `query`: The search query that failed
    /// - `source`: The underlying network error
    ///
    /// Output:
    /// - `ArchToolkitError::SearchFailed` variant
    ///
    /// Details:
    /// - Convenience constructor for search operation errors
    /// - Preserves both the query and the underlying error
    #[must_use]
    pub fn search_failed(query: impl Into<String>, source: reqwest::Error) -> Self {
        Self::SearchFailed {
            query: query.into(),
            source,
        }
    }

    /// What: Create an `InfoFailed` error with package names context.
    ///
    /// Inputs:
    /// - `packages`: Slice of package names that failed
    /// - `source`: The underlying network error
    ///
    /// Output:
    /// - `ArchToolkitError::InfoFailed` variant
    ///
    /// Details:
    /// - Convenience constructor for info operation errors
    /// - Formats package names as comma-separated string
    /// - Preserves both the package names and the underlying error
    #[must_use]
    pub fn info_failed(packages: &[&str], source: reqwest::Error) -> Self {
        Self::InfoFailed {
            packages: packages.join(", "),
            source,
        }
    }

    /// What: Create a `CommentsFailed` error with package name context.
    ///
    /// Inputs:
    /// - `package`: The package name that failed
    /// - `source`: The underlying network error
    ///
    /// Output:
    /// - `ArchToolkitError::CommentsFailed` variant
    ///
    /// Details:
    /// - Convenience constructor for comments operation errors
    /// - Preserves both the package name and the underlying error
    #[must_use]
    pub fn comments_failed(package: impl Into<String>, source: reqwest::Error) -> Self {
        Self::CommentsFailed {
            package: package.into(),
            source,
        }
    }

    /// What: Create a `PkgbuildFailed` error with package name context.
    ///
    /// Inputs:
    /// - `package`: The package name that failed
    /// - `source`: The underlying network error
    ///
    /// Output:
    /// - `ArchToolkitError::PkgbuildFailed` variant
    ///
    /// Details:
    /// - Convenience constructor for pkgbuild operation errors
    /// - Preserves both the package name and the underlying error
    #[must_use]
    pub fn pkgbuild_failed(package: impl Into<String>, source: reqwest::Error) -> Self {
        Self::PkgbuildFailed {
            package: package.into(),
            source,
        }
    }
}

impl ArchToolkitError {
    /// What: Create an `Io` error with file path context.
    ///
    /// Inputs:
    /// - `path`: The file path where the I/O operation failed
    /// - `source`: The underlying I/O error
    ///
    /// Output:
    /// - `ArchToolkitError::Io` variant
    ///
    /// Details:
    /// - Convenience constructor for file I/O errors
    /// - Preserves both the path and the underlying error
    #[must_use]
    pub fn io(path: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

/// What: Typed failure of the index APIs added in 0.4.0.
///
/// Inputs:
/// - Produced by `index::fetch_official_index_with`, `index::try_refresh_*_cache`,
///   `index::try_spawn_index_refresh` and `IndexRefreshHandle::wait_detailed`.
///
/// Output:
/// - A matchable error that keeps the tool exit status and stderr separate.
///
/// Details:
/// - `#[non_exhaustive]` (enum and struct variants), so variants and fields can be added
///   later; match struct variants with `..`.
/// - Converts into [`ArchToolkitError`] with `?` (see the `From` impl); that conversion
///   flattens the details into a message.
/// - Display texts are human-readable and not a stable contract; match on variants.
#[cfg(feature = "index")]
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum IndexError {
    /// The external tool is not installed or not on PATH (spawn returned `NotFound`).
    #[error("{tool} is not installed or not on PATH; install it or run on an Arch-based system")]
    #[non_exhaustive]
    ToolMissing {
        /// Name of the missing tool, for example `pacman`.
        tool: String,
    },

    /// The tool could not be started for another reason (permissions, resource limits), or
    /// was stopped because it exceeded its deadline or output cap; `source.kind()` is
    /// `std::io::ErrorKind::TimedOut` for a deadline.
    #[error("failed to run `{command}`: {source}")]
    #[non_exhaustive]
    Spawn {
        /// The command line that could not be started.
        command: String,
        /// The spawn error.
        #[source]
        source: std::io::Error,
    },

    /// The tool ran and exited unsuccessfully.
    #[error("`{command}` failed ({}): {stderr}", describe_exit_status(*.status))]
    #[non_exhaustive]
    ToolFailed {
        /// The command line that failed.
        command: String,
        /// Exit code; `None` when the process was terminated by a signal.
        status: Option<i32>,
        /// The tool's stderr, trimmed.
        stderr: String,
    },

    /// Strict fetch: the first repository that failed.
    #[error("repository fetch failed: {failure}")]
    #[non_exhaustive]
    RepositoryFailed {
        /// The failing repository.
        failure: RepoFetchFailure,
    },

    /// Every requested repository failed; nothing was fetched.
    #[error("no repository could be listed with pacman -Sl: {}", join_failures(.failures))]
    #[non_exhaustive]
    AllRepositoriesFailed {
        /// One entry per requested repository, in query order.
        failures: Vec<RepoFetchFailure>,
    },

    /// The caller passed an empty repository list.
    #[error("no repositories were given; pass detect_enabled_repos() or an explicit list")]
    NoRepositories,

    /// No Tokio runtime is running on the calling thread.
    #[error(
        "no Tokio runtime is running on this thread; call from inside a runtime or enter one first"
    )]
    NoRuntime,

    /// The background refresh was cancelled before it finished.
    #[error("background index refresh was cancelled")]
    Cancelled,

    /// A spawned or blocking task panicked or failed to join.
    #[error("background task failed: {message}")]
    #[non_exhaustive]
    TaskFailed {
        /// The join error text.
        message: String,
    },

    /// An error produced by caller-supplied code (the future given to `try_spawn_index_refresh`).
    #[error(transparent)]
    Toolkit(ArchToolkitError),
}

/// What: Render a process exit status for `IndexError::ToolFailed`.
///
/// Inputs:
/// - `status`: exit code, or `None` when the process was killed by a signal.
///
/// Output:
/// - `exit status <code>` or `terminated by a signal`.
///
/// Details:
/// - Private helper for the `Display` impl.
#[cfg(feature = "index")]
fn describe_exit_status(status: Option<i32>) -> String {
    status.map_or_else(
        || "terminated by a signal".to_string(),
        |code| format!("exit status {code}"),
    )
}

/// What: Join repository failures for `IndexError::AllRepositoriesFailed`.
///
/// Inputs:
/// - `failures`: failures in query order.
///
/// Output:
/// - Each failure's `Display` text, separated by `"; "`.
///
/// Details:
/// - Private helper for the `Display` impl.
#[cfg(feature = "index")]
fn join_failures(failures: &[RepoFetchFailure]) -> String {
    failures
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(feature = "index")]
impl From<IndexError> for ArchToolkitError {
    /// What: Convert a typed index error into the crate-wide error.
    ///
    /// Inputs:
    /// - `error`: the index error.
    ///
    /// Output:
    /// - `Toolkit(e)` returns `e` unchanged; `NoRepositories` becomes `InvalidInput`;
    ///   `Cancelled` becomes the `Parse` text `IndexRefreshHandle::wait` uses; every other
    ///   variant becomes `Parse` with the error's `Display` text.
    ///
    /// Details:
    /// - `Parse` is what the legacy index functions return for the same failures, so `?`
    ///   keeps the variant callers already handle. The `io::Error` source of `Spawn` is
    ///   flattened into the message.
    fn from(error: IndexError) -> Self {
        match error {
            IndexError::Toolkit(inner) => inner,
            IndexError::NoRepositories => Self::InvalidInput(error.to_string()),
            IndexError::Cancelled => {
                Self::Parse("background index refresh was cancelled".to_string())
            }
            IndexError::ToolMissing { .. }
            | IndexError::Spawn { .. }
            | IndexError::ToolFailed { .. }
            | IndexError::RepositoryFailed { .. }
            | IndexError::AllRepositoriesFailed { .. }
            | IndexError::NoRuntime
            | IndexError::TaskFailed { .. } => Self::Parse(error.to_string()),
        }
    }
}

/// Result type alias for arch-toolkit operations.
pub type Result<T> = std::result::Result<T, ArchToolkitError>;

#[cfg(all(test, feature = "index"))]
mod index_error_tests {
    use super::*;
    use crate::types::index::RepoFailureKind;

    /// What: Compile-time check that a type is `Send + Sync + 'static`.
    ///
    /// Inputs: none (type parameter only).
    ///
    /// Output: none.
    ///
    /// Details: used to pin that `IndexError` can cross task boundaries.
    const fn assert_send_sync<T: Send + Sync + 'static>() {}

    #[test]
    /// What: `IndexError` is `Send + Sync + 'static`.
    ///
    /// Inputs: none.
    ///
    /// Output: compiles.
    ///
    /// Details: required for use across `tokio` tasks.
    fn index_error_is_send_sync() {
        assert_send_sync::<IndexError>();
    }

    #[test]
    /// What: `Toolkit` round-trips losslessly into `ArchToolkitError`.
    ///
    /// Inputs: `Toolkit(Parse("x"))`.
    ///
    /// Output: `Parse("x")`.
    ///
    /// Details: conversion table row 1.
    fn toolkit_converts_losslessly() {
        let converted =
            ArchToolkitError::from(IndexError::Toolkit(ArchToolkitError::Parse("x".into())));
        assert!(matches!(converted, ArchToolkitError::Parse(ref m) if m == "x"));
    }

    #[test]
    /// What: `NoRepositories` converts to `InvalidInput`.
    ///
    /// Inputs: `NoRepositories`.
    ///
    /// Output: `InvalidInput` with the variant's message.
    ///
    /// Details: conversion table row 2.
    fn no_repositories_converts_to_invalid_input() {
        let converted = ArchToolkitError::from(IndexError::NoRepositories);
        assert!(
            matches!(converted, ArchToolkitError::InvalidInput(ref m) if m.contains("no repositories"))
        );
    }

    #[test]
    /// What: `Cancelled` converts to the text `IndexRefreshHandle::wait` uses.
    ///
    /// Inputs: `Cancelled`.
    ///
    /// Output: `Parse("background index refresh was cancelled")`.
    ///
    /// Details: conversion table row 3.
    fn cancelled_converts_to_wait_text() {
        let converted = ArchToolkitError::from(IndexError::Cancelled);
        assert!(
            matches!(converted, ArchToolkitError::Parse(ref m) if m == "background index refresh was cancelled")
        );
    }

    #[test]
    /// What: Other variants convert to `Parse` with their display text.
    ///
    /// Inputs: `ToolMissing`, `NoRuntime`, `TaskFailed`, `AllRepositoriesFailed`.
    ///
    /// Output: `Parse` containing the display text.
    ///
    /// Details: conversion table row 4.
    fn other_variants_convert_to_parse() {
        let cases = [
            IndexError::ToolMissing {
                tool: "pacman".into(),
            },
            IndexError::NoRuntime,
            IndexError::TaskFailed {
                message: "panicked".into(),
            },
            IndexError::AllRepositoriesFailed {
                failures: vec![RepoFetchFailure::new(
                    "a".into(),
                    RepoFailureKind::CommandFailed,
                    Some(1),
                    "x".into(),
                )],
            },
        ];
        for error in cases {
            let text = error.to_string();
            let converted = ArchToolkitError::from(error);
            assert!(matches!(converted, ArchToolkitError::Parse(ref m) if *m == text));
        }
    }

    #[test]
    /// What: `ToolFailed` renders its exit status in words.
    ///
    /// Inputs: `status: Some(1)` and `status: None`.
    ///
    /// Output: `exit status 1` / `terminated by a signal`.
    ///
    /// Details: pins the documented display note.
    fn tool_failed_display_describes_status() {
        let exited = IndexError::ToolFailed {
            command: "pacman -Qq".into(),
            status: Some(1),
            stderr: "error: boom".into(),
        };
        assert_eq!(
            exited.to_string(),
            "`pacman -Qq` failed (exit status 1): error: boom"
        );
        let signalled = IndexError::ToolFailed {
            command: "pacman -Qq".into(),
            status: None,
            stderr: String::new(),
        };
        assert!(signalled.to_string().contains("terminated by a signal"));
    }

    #[test]
    /// What: `AllRepositoriesFailed` joins failures with `"; "`.
    ///
    /// Inputs: two failures.
    ///
    /// Output: both failure texts separated by `"; "`.
    ///
    /// Details: pins the documented display note.
    fn all_repositories_failed_joins_failures() {
        let error = IndexError::AllRepositoriesFailed {
            failures: vec![
                RepoFetchFailure::new(
                    "a".into(),
                    RepoFailureKind::InvalidName,
                    None,
                    String::new(),
                ),
                RepoFetchFailure::new(
                    "b".into(),
                    RepoFailureKind::UnknownRepository,
                    Some(1),
                    "error: repository \"b\" was not found.".into(),
                ),
            ],
        };
        assert_eq!(
            error.to_string(),
            "no repository could be listed with pacman -Sl: a: repository name starts with '-'; \
             b: repository is not configured in pacman.conf (error: repository \"b\" was not found.)"
        );
    }
}
