//! Cancellable background index-refresh handle.

use std::future::Future;

use crate::error::{ArchToolkitError, IndexError, Result};
use crate::types::index::OfficialIndex;

/// What: Represent one caller-supplied background official-index refresh.
///
/// Inputs:
/// - Created by [`spawn_index_refresh`] from a future that produces an
///   [`OfficialIndex`] or a structured toolkit error.
///
/// Output:
/// - A handle that can cancel pending async work and explicitly await its
///   result/error delivery.
///
/// Details:
/// - This handle owns no global index and performs no system mutation.
/// - Cancellation aborts the async task; cooperative futures such as caller
///   HTTP requests are dropped promptly, while caller code still owns any
///   external resource semantics.
#[derive(Debug)]
pub struct IndexRefreshHandle {
    /// Tokio task delivering the caller-supplied refresh result.
    task: tokio::task::JoinHandle<Result<OfficialIndex>>,
}

/// What: Start a caller-supplied async index refresh in the background.
///
/// Inputs:
/// - `refresh`: Sendable `'static` future returning a refreshed index or a
///   structured error.
///
/// Output:
/// - [`IndexRefreshHandle`] for cancellation and explicit result delivery.
///
/// Details:
/// - The API intentionally accepts a future rather than hiding `pacman` or
///   network policy. Callers can use a local fetch, a caller-client HTTP
///   fetcher, or an in-memory fixture with the same cancellation contract.
/// - Dropping the handle detaches the task; call [`IndexRefreshHandle::cancel`]
///   when a caller no longer wants the refresh to continue.
///
/// # Panics
///
/// Panics when called outside a Tokio runtime context (`tokio::spawn` requires one).
/// Use [`try_spawn_index_refresh`] to get `Err(IndexError::NoRuntime)` instead.
pub fn spawn_index_refresh<F>(refresh: F) -> IndexRefreshHandle
where
    F: Future<Output = Result<OfficialIndex>> + Send + 'static,
{
    IndexRefreshHandle {
        task: tokio::spawn(refresh),
    }
}

/// What: Start a caller-supplied async index refresh, failing instead of panicking
/// outside a Tokio runtime.
///
/// Inputs:
/// - `refresh`: Sendable `'static` future returning a refreshed index or a
///   structured error.
///
/// Output:
/// - `Ok(IndexRefreshHandle)` for cancellation and explicit result delivery.
///
/// Details:
/// - Same contract as [`spawn_index_refresh`], but looks up the current runtime with
///   `tokio::runtime::Handle::try_current` first. From a thread without a runtime, enter
///   one (`runtime.enter()`) before calling.
///
/// # Errors
///
/// Returns `IndexError::NoRuntime` when no Tokio runtime is running on the calling thread.
///
/// # Example
///
/// ```
/// use arch_toolkit::index::{IndexError, OfficialIndex, try_spawn_index_refresh};
///
/// // No runtime on this thread: an error instead of a panic.
/// let result = try_spawn_index_refresh(async { Ok(OfficialIndex::default()) });
/// assert!(matches!(result, Err(IndexError::NoRuntime)));
/// ```
pub fn try_spawn_index_refresh<F>(refresh: F) -> std::result::Result<IndexRefreshHandle, IndexError>
where
    F: Future<Output = Result<OfficialIndex>> + Send + 'static,
{
    let handle = tokio::runtime::Handle::try_current().map_err(|_| IndexError::NoRuntime)?;
    Ok(IndexRefreshHandle {
        task: handle.spawn(refresh),
    })
}

impl IndexRefreshHandle {
    /// What: Request cancellation of a pending background refresh.
    ///
    /// Inputs: None.
    ///
    /// Output:
    /// - Requests task abortion; [`Self::wait`] reports a structured cancelled
    ///   error if the task did not complete first.
    ///
    /// Details:
    /// - Cancellation is idempotent and does not block the calling thread.
    /// - It is meaningful for async futures; callers should not wrap a
    ///   non-cancellable `spawn_blocking` operation in this API and expect it
    ///   to stop after it has started.
    pub fn cancel(&self) {
        self.task.abort();
    }

    /// What: Check whether the refresh task has completed.
    ///
    /// Inputs: None.
    ///
    /// Output:
    /// - `true` after successful, failed, panicked, or cancelled completion.
    ///
    /// Details:
    /// - This is an observation only; use [`Self::wait`] for explicit result
    ///   or error delivery.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// What: Await the background refresh result and deliver task failures explicitly.
    ///
    /// Inputs:
    /// - `self`: Consumes the handle and awaits the owned task.
    ///
    /// Output:
    /// - Refreshed [`OfficialIndex`] or the refresh/task/cancellation error.
    ///
    /// Details:
    /// - A cancelled task maps to an actionable parse error instead of silently
    ///   returning an empty index. Panics and runtime failures also remain
    ///   visible to the caller.
    ///
    /// # Errors
    ///
    /// Returns the caller future's error or a descriptive task failure mapped to
    /// [`ArchToolkitError::Parse`].
    pub async fn wait(self) -> Result<OfficialIndex> {
        self.task
            .await
            .map_err(|error| map_refresh_join_error(&error))?
    }

    /// What: Await the background refresh result with typed errors.
    ///
    /// Inputs:
    /// - `self`: Consumes the handle and awaits the owned task.
    ///
    /// Output:
    /// - Refreshed [`OfficialIndex`] or an [`IndexError`].
    ///
    /// Details:
    /// - Like [`Self::wait`], but cancellation and task failures are distinct variants
    ///   instead of `ArchToolkitError::Parse` text.
    ///
    /// # Errors
    ///
    /// - `IndexError::Toolkit` with the caller future's error.
    /// - `IndexError::Cancelled` when the task was cancelled before it finished.
    /// - `IndexError::TaskFailed` when the task panicked or failed to join.
    pub async fn wait_detailed(self) -> std::result::Result<OfficialIndex, IndexError> {
        match self.task.await {
            Ok(Ok(index)) => Ok(index),
            Ok(Err(error)) => Err(IndexError::Toolkit(error)),
            Err(join) if join.is_cancelled() => Err(IndexError::Cancelled),
            Err(join) => Err(IndexError::TaskFailed {
                message: join.to_string(),
            }),
        }
    }
}

/// What: Translate a Tokio task join error into a public toolkit error.
///
/// Inputs:
/// - `error`: Join failure observed while awaiting a refresh task.
///
/// Output:
/// - Actionable cancellation or task-failure error.
///
/// Details:
/// - Keeps cancellation distinguishable from a caller fetch error while
///   avoiding exposure of Tokio error types in the public return contract.
fn map_refresh_join_error(error: &tokio::task::JoinError) -> ArchToolkitError {
    if error.is_cancelled() {
        return ArchToolkitError::Parse("background index refresh was cancelled".to_string());
    }
    ArchToolkitError::Parse(format!("background index refresh task failed: {error}"))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::error::{ArchToolkitError, IndexError, Result};
    use crate::types::index::OfficialIndex;

    use super::{spawn_index_refresh, try_spawn_index_refresh};

    #[tokio::test]
    /// What: Verify a background refresh delivers its successful index explicitly.
    ///
    /// Inputs:
    /// - A fixture-only async future returning an empty official index.
    ///
    /// Output:
    /// - The same completed index from [`IndexRefreshHandle::wait`].
    ///
    /// Details:
    /// - Demonstrates that the API returns a handle rather than hidden global
    ///   state or an unobservable detached task.
    async fn refresh_delivers_successful_result() {
        let handle =
            spawn_index_refresh(async { Result::<OfficialIndex>::Ok(OfficialIndex::default()) });
        let index = handle.wait().await.expect("refresh result");
        assert!(
            index.pkgs.is_empty(),
            "pkgs should be empty, got {:?}",
            index.pkgs
        );
    }

    #[tokio::test]
    /// What: Verify cancellation produces an explicit error on wait.
    ///
    /// Inputs:
    /// - A pending fixture-only async refresh future.
    ///
    /// Output:
    /// - A cancellation error instead of a false successful empty index.
    ///
    /// Details:
    /// - Uses Tokio time only; no system command or remote endpoint is touched.
    async fn refresh_cancellation_is_explicit() {
        let handle = spawn_index_refresh(async {
            tokio::time::sleep(Duration::from_mins(1)).await;
            Result::<OfficialIndex>::Ok(OfficialIndex::default())
        });
        handle.cancel();
        let error = handle.wait().await.expect_err("cancelled refresh error");
        assert!(error.to_string().contains("cancelled"));
    }

    #[test]
    /// What: SON-14: `try_spawn_index_refresh` outside a runtime returns `NoRuntime`.
    ///
    /// Inputs:
    /// - A plain OS thread without a Tokio runtime.
    ///
    /// Output:
    /// - The thread finishes without panicking and yields `Some(NoRuntime)`.
    ///
    /// Details:
    /// - Runs on its own thread so the test harness thread state cannot interfere.
    fn try_spawn_outside_runtime_returns_no_runtime() {
        let joined = std::thread::spawn(|| {
            try_spawn_index_refresh(async { Ok(OfficialIndex::default()) }).err()
        })
        .join();
        assert!(
            matches!(joined, Ok(Some(IndexError::NoRuntime))),
            "{joined:?}"
        );
    }

    #[test]
    /// What: Pin the documented panic of `spawn_index_refresh` outside a runtime.
    ///
    /// Inputs:
    /// - A plain OS thread without a Tokio runtime.
    ///
    /// Output:
    /// - The thread panics (`join()` is `Err`).
    ///
    /// Details:
    /// - Pins the `# Panics` section; the panic message is printed by the test harness.
    fn spawn_index_refresh_still_panics_outside_runtime() {
        let joined = std::thread::spawn(|| {
            let _handle = spawn_index_refresh(async { Ok(OfficialIndex::default()) });
        })
        .join();
        assert!(joined.is_err());
    }

    #[tokio::test]
    /// What: Inside a runtime `try_spawn_index_refresh` delivers the result.
    ///
    /// Inputs:
    /// - A future returning an empty index.
    ///
    /// Output:
    /// - `Ok` handle whose `wait_detailed` returns the index.
    ///
    /// Details:
    /// - None.
    async fn try_spawn_inside_runtime_delivers_result() {
        let handle = try_spawn_index_refresh(async { Ok(OfficialIndex::default()) })
            .expect("runtime is running");
        let index = handle.wait_detailed().await.expect("refresh result");
        assert_eq!(index.pkgs.len(), 0);
    }

    #[tokio::test]
    /// What: `wait_detailed` reports cancellation as `Cancelled`.
    ///
    /// Inputs:
    /// - A pending future, cancelled before it completes.
    ///
    /// Output:
    /// - `Err(IndexError::Cancelled)`.
    ///
    /// Details:
    /// - None.
    async fn wait_detailed_reports_cancelled() {
        let handle = spawn_index_refresh(async {
            tokio::time::sleep(Duration::from_mins(1)).await;
            Result::<OfficialIndex>::Ok(OfficialIndex::default())
        });
        handle.cancel();
        let result = handle.wait_detailed().await;
        assert!(matches!(result, Err(IndexError::Cancelled)), "{result:?}");
    }

    #[tokio::test]
    /// What: `wait_detailed` wraps the caller future's error in `Toolkit`.
    ///
    /// Inputs:
    /// - A future returning `Err(Parse("boom"))`.
    ///
    /// Output:
    /// - `Err(IndexError::Toolkit(Parse("boom")))`.
    ///
    /// Details:
    /// - None.
    async fn wait_detailed_wraps_caller_error() {
        let handle = spawn_index_refresh(async {
            Result::<OfficialIndex>::Err(ArchToolkitError::Parse("boom".to_string()))
        });
        let result = handle.wait_detailed().await;
        assert!(
            matches!(&result, Err(IndexError::Toolkit(ArchToolkitError::Parse(m))) if m == "boom"),
            "{result:?}"
        );
    }
}
