//! HTTP client with rate limiting for arch-toolkit.

#[cfg(feature = "aur")]
use std::sync::{LazyLock, Mutex};
#[cfg(feature = "aur")]
use std::time::{Duration, Instant};

#[cfg(feature = "aur")]
use rand::Rng;
#[cfg(feature = "aur")]
use tracing::{debug, warn};

#[cfg(feature = "aur")]
use crate::aur::validation::ValidationConfig;
#[cfg(feature = "aur")]
use crate::cache::{CacheConfig, CacheError, CacheWrapper};
#[cfg(feature = "aur")]
use crate::env;
#[cfg(feature = "aur")]
use crate::error::{ArchToolkitError, Result};
#[cfg(feature = "aur")]
use reqwest::Client as ReqwestClient;

#[cfg(feature = "aur")]
/// Rate limiter state for archlinux.org with exponential backoff.
struct ArchLinuxRateLimiter {
    /// Last request timestamp.
    last_request: Instant,
    /// Current backoff delay in milliseconds (starts at base delay, increases exponentially).
    current_backoff_ms: u64,
    /// Number of consecutive failures/rate limits.
    consecutive_failures: u32,
}

#[cfg(feature = "aur")]
/// Rate limiter for archlinux.org requests with exponential backoff.
/// Tracks last request time and implements progressive delays on failures.
static ARCHLINUX_RATE_LIMITER: LazyLock<Mutex<ArchLinuxRateLimiter>> = LazyLock::new(|| {
    Mutex::new(ArchLinuxRateLimiter {
        last_request: Instant::now(),
        current_backoff_ms: 500, // Start with 500ms base delay
        consecutive_failures: 0,
    })
});

#[cfg(feature = "aur")]
/// Semaphore to serialize archlinux.org requests (only 1 concurrent request allowed).
/// This prevents multiple async tasks from overwhelming the server even when rate limiting
/// is applied, because the rate limiter alone doesn't prevent concurrent requests that
/// start at nearly the same time from all proceeding simultaneously.
static ARCHLINUX_REQUEST_SEMAPHORE: LazyLock<std::sync::Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(1)));

#[cfg(feature = "aur")]
/// Base delay for archlinux.org requests (500ms).
const ARCHLINUX_BASE_DELAY_MS: u64 = 500;
#[cfg(feature = "aur")]
/// Maximum backoff delay (60 seconds).
const ARCHLINUX_MAX_BACKOFF_MS: u64 = 60_000;
#[cfg(feature = "aur")]
/// Maximum jitter in milliseconds to add to rate limiting delays (prevents thundering herd).
const JITTER_MAX_MS: u64 = 500;

/// What: Compute how long an admission must wait.
///
/// Inputs:
/// - `elapsed`: Time since the last request start or throttling response.
/// - `interval_ms`: Required start-to-start interval.
/// - `jitter_ms`: Extra random delay, added only when a wait is needed.
///
/// Output:
/// - `interval - elapsed + jitter` when `elapsed < interval`, otherwise zero.
///
/// Details:
/// - At `elapsed == interval` no wait is needed, as in 0.3.0. Saturating arithmetic.
#[cfg(feature = "aur")]
pub(crate) fn admission_delay(elapsed: Duration, interval_ms: u64, jitter_ms: u64) -> Duration {
    let interval = Duration::from_millis(interval_ms);
    if elapsed < interval {
        interval
            .saturating_sub(elapsed)
            .saturating_add(Duration::from_millis(jitter_ms))
    } else {
        Duration::ZERO
    }
}

/// What: Upper bound of the admission jitter for the current failure count.
///
/// Inputs:
/// - `consecutive_failures`: Failures counted by the limiter.
///
/// Output:
/// - `0` at the base delay, `JITTER_MAX_MS` while the backoff is raised.
///
/// Details:
/// - One process with a one-permit semaphore cannot cause a thundering herd at the base
///   interval; jitter only spreads out clients that were throttled together.
#[cfg(feature = "aur")]
const fn admission_jitter_max_ms(consecutive_failures: u32) -> u64 {
    if consecutive_failures == 0 {
        0
    } else {
        JITTER_MAX_MS
    }
}

/// What: Apply rate limiting specifically for archlinux.org requests with exponential backoff.
///
/// Inputs: None
///
/// Output: `OwnedSemaphorePermit` that the caller MUST hold during the request.
///
/// # Panics
/// - Panics if the archlinux.org request semaphore is closed (should never happen in practice).
///
/// Details:
/// - Acquires a semaphore permit to serialize archlinux.org requests (only 1 at a time).
/// - Uses base delay (500ms) for archlinux.org to reduce request frequency.
/// - Implements exponential backoff: increases delay on consecutive failures (500ms → 1s → 2s → 4s, max 60s).
/// - Adds random jitter (0-500 ms) only while the backoff is raised after a 429/503; at the
///   base delay requests are spaced exactly 500 ms apart (start to start).
/// - The admission time is recorded after the wait, so queued requests never skip the gap.
/// - Never waits less than the 500 ms base interval, even after `Retry-After: 0`.
/// - Resets backoff after successful requests.
/// - Thread-safe via mutex guarding the rate limiter state.
/// - The returned permit MUST be held until the HTTP request completes to ensure serialization.
#[cfg(feature = "aur")]
pub async fn rate_limit_archlinux() -> tokio::sync::OwnedSemaphorePermit {
    // 1. Acquire semaphore to serialize requests (waits if another request is in progress)
    let permit = ARCHLINUX_REQUEST_SEMAPHORE
        .clone()
        .acquire_owned()
        .await
        .expect("archlinux.org request semaphore should never be closed");

    // 2. The permit serializes admissions, so reading here and stamping after the sleep
    //    cannot race with another admission. Never hold the std mutex across `.await`.
    let (delay, jitter_ms) = {
        let limiter = lock_archlinux_limiter();
        let elapsed = limiter.last_request.elapsed();
        let interval_ms = limiter.current_backoff_ms.max(ARCHLINUX_BASE_DELAY_MS);
        let jitter_ms =
            rand::rng().random_range(0..=admission_jitter_max_ms(limiter.consecutive_failures));
        (admission_delay(elapsed, interval_ms, jitter_ms), jitter_ms)
    };

    if !delay.is_zero() {
        debug!(
            delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
            jitter_ms, "rate limiting archlinux.org request"
        );
        tokio::time::sleep(delay).await;
    }

    lock_archlinux_limiter().last_request = Instant::now();

    // 3. Return the permit - caller MUST hold it during the request
    permit
}

/// What: Increase backoff delay for archlinux.org after a failure or rate limit.
///
/// Inputs:
/// - `retry_after_seconds`: Optional retry-after value from server (in seconds).
///
/// Output: None
///
/// Details:
/// - If `retry_after_seconds` is provided, uses that value (capped at maximum).
/// - Otherwise, doubles the current backoff delay (exponential backoff).
/// - Caps backoff at maximum delay (60 seconds).
/// - Increments consecutive failure counter.
#[cfg(feature = "aur")]
pub fn increase_archlinux_backoff(retry_after_seconds: Option<u64>) {
    let mut limiter = lock_archlinux_limiter();
    limiter.consecutive_failures = limiter.consecutive_failures.saturating_add(1);
    // Use Retry-After value if provided, otherwise use exponential backoff
    if let Some(retry_after) = retry_after_seconds {
        // Convert seconds to milliseconds, cap at maximum
        let retry_after_ms = retry_after
            .saturating_mul(1000)
            .min(ARCHLINUX_MAX_BACKOFF_MS);
        limiter.current_backoff_ms = retry_after_ms;
        warn!(
            consecutive_failures = limiter.consecutive_failures,
            retry_after_seconds = retry_after,
            backoff_ms = limiter.current_backoff_ms,
            "increased archlinux.org backoff delay using Retry-After header"
        );
    } else {
        // Double the backoff delay, capped at maximum
        limiter.current_backoff_ms = limiter
            .current_backoff_ms
            .saturating_mul(2)
            .min(ARCHLINUX_MAX_BACKOFF_MS);
        warn!(
            consecutive_failures = limiter.consecutive_failures,
            backoff_ms = limiter.current_backoff_ms,
            "increased archlinux.org backoff delay"
        );
    }
}

/// What: Reset backoff delay for archlinux.org after a successful request.
///
/// Inputs: None
///
/// Output: None
///
/// Details:
/// - Resets backoff to base delay (500ms).
/// - Resets consecutive failure counter.
#[cfg(feature = "aur")]
pub fn reset_archlinux_backoff() {
    let mut limiter = lock_archlinux_limiter();
    if limiter.consecutive_failures > 0 {
        debug!(
            previous_failures = limiter.consecutive_failures,
            previous_backoff_ms = limiter.current_backoff_ms,
            "resetting archlinux.org backoff after successful request"
        );
    }
    limiter.current_backoff_ms = ARCHLINUX_BASE_DELAY_MS;
    limiter.consecutive_failures = 0;
}

/// What: Lock the process-wide archlinux.org limiter state.
///
/// Inputs: None
///
/// Output:
/// - Mutex guard over the limiter state.
///
/// Details:
/// - Recovers a poisoned mutex with `into_inner()`, like the public limiter functions,
///   because the state stays valid after any panic (plain integers and an `Instant`).
/// - Callers must drop the guard before any `.await`.
#[cfg(feature = "aur")]
fn lock_archlinux_limiter() -> std::sync::MutexGuard<'static, ArchLinuxRateLimiter> {
    match ARCHLINUX_RATE_LIMITER.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// What: How one archlinux.org response changes the shared backoff.
///
/// Inputs: None (enum variants)
///
/// Output:
/// - `Reset`: success, return to the base delay.
/// - `Increase(retry_after_seconds)`: the server asked us to slow down.
/// - `Keep`: the response says nothing about throttling.
///
/// Details:
/// - Produced by [`backoff_update_for`].
#[cfg(feature = "aur")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackoffUpdate {
    /// A 2xx response: reset to the base delay.
    Reset,
    /// A 429, or a 503 with a delay-seconds `Retry-After`.
    Increase(Option<u64>),
    /// Any other response.
    Keep,
}

/// What: Classify an archlinux.org response for the shared backoff.
///
/// Inputs:
/// - `status`: HTTP status of the response.
/// - `retry_after_seconds`: Parsed delay-seconds `Retry-After`, if any.
///
/// Output:
/// - `Reset` for 2xx, `Increase` for 429 (with or without header) and for 503 with a
///   header, otherwise `Keep`.
///
/// Details:
/// - RFC 6585 §4 (429) and RFC 9110 §15.6.4 / §10.2.3 (503 + `Retry-After`) ask the
///   client to slow down. Other 4xx/5xx and 3xx prove nothing about throttling.
#[cfg(feature = "aur")]
fn backoff_update_for(
    status: reqwest::StatusCode,
    retry_after_seconds: Option<u64>,
) -> BackoffUpdate {
    if status.is_success() {
        return BackoffUpdate::Reset;
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return BackoffUpdate::Increase(retry_after_seconds);
    }
    match (status, retry_after_seconds) {
        (reqwest::StatusCode::SERVICE_UNAVAILABLE, Some(seconds)) => {
            BackoffUpdate::Increase(Some(seconds))
        }
        _ => BackoffUpdate::Keep,
    }
}

/// What: Update the shared archlinux.org backoff from one received response.
///
/// Inputs:
/// - `status`: HTTP status of the response.
/// - `retry_after_seconds`: Parsed delay-seconds `Retry-After`, if any.
///
/// Output:
/// - None; mutates the process-wide limiter.
///
/// Details:
/// - 2xx resets the backoff. 429, and 503 with `Retry-After`, raise it and anchor the
///   cooldown at "now" (RFC 9110 §10.2.3: the delay counts from the response).
/// - A 429 without a header doubles the backoff; a stored value below the 500 ms base
///   (for example after `Retry-After: 0`) is lifted to the base first so doubling recovers.
/// - Every other response leaves the limiter unchanged.
/// - Callers hold the archlinux.org permit, so updates do not race with admission.
#[cfg(feature = "aur")]
pub(crate) fn record_archlinux_response(
    status: reqwest::StatusCode,
    retry_after_seconds: Option<u64>,
) {
    match backoff_update_for(status, retry_after_seconds) {
        BackoffUpdate::Reset => reset_archlinux_backoff(),
        BackoffUpdate::Increase(retry_after) => {
            if retry_after.is_none() {
                let mut limiter = lock_archlinux_limiter();
                limiter.current_backoff_ms =
                    limiter.current_backoff_ms.max(ARCHLINUX_BASE_DELAY_MS);
            }
            increase_archlinux_backoff(retry_after);
            lock_archlinux_limiter().last_request = Instant::now();
        }
        BackoffUpdate::Keep => {
            debug!(%status, "archlinux.org response leaves the backoff unchanged");
        }
    }
}

/// What: Record that an archlinux.org request is being sent now.
///
/// Inputs: None
///
/// Output:
/// - None; sets the limiter's last-request time to now.
///
/// Details:
/// - Called right before each attempt is sent, so spacing after a retried attempt counts
///   from that attempt. Callers hold the permit, so the stamp is exact.
#[cfg(feature = "aur")]
pub(crate) fn note_archlinux_request_start() {
    lock_archlinux_limiter().last_request = Instant::now();
}

/// What: Remaining server-requested cooldown at `now`.
///
/// Inputs:
/// - `now`: Current time.
///
/// Output:
/// - Time left until `max(current_backoff, 500 ms)` has passed since the last request or
///   throttling response; zero when no failure is counted or the cooldown has elapsed.
///
/// Details:
/// - Anchored at the response that raised the backoff, not at the failure counter.
#[cfg(feature = "aur")]
fn remaining_archlinux_cooldown(now: Instant) -> Duration {
    let limiter = lock_archlinux_limiter();
    if limiter.consecutive_failures == 0 {
        return Duration::ZERO;
    }
    let interval = Duration::from_millis(limiter.current_backoff_ms.max(ARCHLINUX_BASE_DELAY_MS));
    interval.saturating_sub(now.saturating_duration_since(limiter.last_request))
}

/// What: Reset the global archlinux.org limiter to an idle state for tests.
///
/// Inputs: None
///
/// Output:
/// - None; the backoff is the base delay, no failures are counted and the last request
///   lies one hour in the past, so the next admission is immediate.
///
/// Details:
/// - Test-only. Prefer [`LimiterReset`], which also resets on drop (including panics).
#[cfg(all(test, feature = "aur"))]
pub(crate) fn reset_archlinux_limiter_for_tests() {
    let mut limiter = lock_archlinux_limiter();
    limiter.current_backoff_ms = ARCHLINUX_BASE_DELAY_MS;
    limiter.consecutive_failures = 0;
    limiter.last_request = Instant::now()
        .checked_sub(Duration::from_secs(3600))
        .unwrap_or_else(Instant::now);
}

/// What: Read the global archlinux.org limiter state for tests.
///
/// Inputs: None
///
/// Output:
/// - `(current_backoff_ms, consecutive_failures)`.
///
/// Details:
/// - Test-only snapshot; the lock is released before returning.
#[cfg(all(test, feature = "aur"))]
pub(crate) fn archlinux_limiter_snapshot() -> (u64, u32) {
    let limiter = lock_archlinux_limiter();
    (limiter.current_backoff_ms, limiter.consecutive_failures)
}

/// What: RAII guard that resets the global archlinux.org limiter on creation and drop.
///
/// Inputs: None
///
/// Output:
/// - A guard value; keep it alive for the whole test.
///
/// Details:
/// - Prevents a raised backoff (up to 60 s) from leaking into later tests, also when a
///   test panics.
/// - Holds a process-wide test lock, so tests that keep the guard alive run one at a time
///   even under the parallel test runner. Every test that reaches the limiter (directly or
///   through a `perform_*_request` helper) must hold one.
#[cfg(all(test, feature = "aur"))]
pub(crate) struct LimiterReset {
    /// Serializes limiter tests so parallel test threads cannot change the shared state.
    _serial: std::sync::MutexGuard<'static, ()>,
}

/// Lock held by every [`LimiterReset`] guard for the duration of one test.
#[cfg(all(test, feature = "aur"))]
static LIMITER_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(all(test, feature = "aur"))]
impl LimiterReset {
    /// What: Reset the limiter and return the guard.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `LimiterReset` guard.
    ///
    /// Details:
    /// - Takes the limiter test lock (recovering from poisoning), then calls
    ///   [`reset_archlinux_limiter_for_tests`].
    #[must_use]
    pub(crate) fn new() -> Self {
        let serial = match LIMITER_TEST_LOCK.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        reset_archlinux_limiter_for_tests();
        Self { _serial: serial }
    }
}

#[cfg(all(test, feature = "aur"))]
impl Drop for LimiterReset {
    fn drop(&mut self) {
        reset_archlinux_limiter_for_tests();
    }
}

/// What: Build a loopback-safe HTTP client for tests.
///
/// Inputs:
/// - `timeout`: Client-wide request timeout.
///
/// Output:
/// - `reqwest::Client` that ignores `*_PROXY` environment variables.
///
/// Details:
/// - Test-only; panics if the client cannot be built.
#[cfg(all(test, feature = "aur"))]
pub(crate) fn loopback_test_client(timeout: Duration) -> ReqwestClient {
    ReqwestClient::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .expect("loopback test client")
}

/// What: Check if a URL belongs to archlinux.org domain.
///
/// Inputs:
/// - `url`: URL string to check.
///
/// Output:
/// - `true` if URL is from archlinux.org, `false` otherwise.
///
/// Details:
/// - Checks if URL contains "archlinux.org" domain.
#[cfg(feature = "aur")]
#[must_use]
pub fn is_archlinux_url(url: &str) -> bool {
    url.contains("archlinux.org")
}

/// What: Determine if an error is retryable and extract retry-after information.
///
/// Inputs:
/// - `error`: The `reqwest::Error` to classify
///
/// Output:
/// - `(bool, Option<u64>)` where the bool indicates if the error is retryable,
///   and the Option contains retry-after seconds if available from headers
///
/// Details:
/// - Timeout errors are retryable
/// - Connection errors are retryable
/// - HTTP 5xx status codes are retryable
/// - HTTP 429 (rate limit) is retryable and may include Retry-After header
/// - HTTP 4xx (except 429) are not retryable (client errors)
/// - HTTP 3xx are not retryable (redirects handled by reqwest)
#[cfg(feature = "aur")]
#[must_use]
pub fn is_retryable_error(error: &reqwest::Error) -> (bool, Option<u64>) {
    // Check for timeout errors
    if error.is_timeout() {
        return (true, None);
    }

    // Check for connection errors
    if error.is_connect() || error.is_request() {
        return (true, None);
    }

    // Check HTTP status code
    if let Some(status) = error.status() {
        let code = status.as_u16();

        // 5xx server errors are retryable
        if (500..600).contains(&code) {
            return (true, None);
        }

        // 429 Too Many Requests is retryable
        // Note: Retry-After header extraction must be done from the response,
        // not from the error. The caller should check response headers separately.
        if code == 429 {
            return (true, None);
        }

        // 4xx client errors (except 429) are not retryable
        if (400..500).contains(&code) {
            return (false, None);
        }

        // 3xx redirects should be handled by reqwest, not retryable
        if (300..400).contains(&code) {
            return (false, None);
        }
    }

    // Default: not retryable
    (false, None)
}

/// What: Extract Retry-After header value from HTTP response.
///
/// Inputs:
/// - `response`: The HTTP response to check for Retry-After header
///
/// Output:
/// - `Option<u64>` containing retry-after seconds if header is present and valid
///
/// Details:
/// - Parses Retry-After header which can be either seconds (u64) or HTTP date
/// - Currently only supports seconds format for simplicity
/// - Returns None if header is missing or invalid
#[cfg(feature = "aur")]
#[must_use]
pub fn extract_retry_after(response: &reqwest::Response) -> Option<u64> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
}

/// What: Compute the delay before the next retry attempt.
///
/// Inputs:
/// - `policy`: Retry policy providing `initial_delay_ms` and `max_delay_ms`.
/// - `attempt`: Zero-based index of the attempt that just failed.
/// - `retry_after_seconds`: Server-provided Retry-After value, if any.
/// - `jitter_ms`: Random jitter already drawn by the caller.
///
/// Output:
/// - Delay in milliseconds: the capped base delay plus `jitter_ms`.
///
/// Details:
/// - Base delay is `min(retry_after * 1000, max_delay_ms)` when Retry-After is set,
///   otherwise `min(initial_delay_ms * 2^attempt, max_delay_ms)`.
/// - The exponent is capped at 20 so the shift cannot overflow, and every
///   multiplication and the jitter addition saturate instead of panicking or wrapping.
/// - The cap is applied before jitter, as before.
#[cfg(feature = "aur")]
fn retry_delay_ms(
    policy: &RetryPolicy,
    attempt: u32,
    retry_after_seconds: Option<u64>,
    jitter_ms: u64,
) -> u64 {
    let base_delay_ms = retry_after_seconds.map_or_else(
        || {
            policy
                .initial_delay_ms
                .saturating_mul(1u64 << attempt.min(20))
                .min(policy.max_delay_ms)
        },
        |retry_after| retry_after.saturating_mul(1000).min(policy.max_delay_ms),
    );
    base_delay_ms.saturating_add(jitter_ms)
}

/// What: Pick the retry sleep from the policy delay and the remaining server cooldown.
///
/// Inputs:
/// - `policy_ms`: Policy delay for this attempt, jitter included.
/// - `cooldown`: Remaining server-requested cooldown.
///
/// Output:
/// - The larger of the two, in milliseconds (saturating).
///
/// Details:
/// - Never shortens the policy delay and never skips a retry.
/// - The cooldown is rounded up to whole milliseconds, so the sleep is never shorter than
///   the remaining response-anchored cooldown.
#[cfg(feature = "aur")]
fn retry_sleep_ms(policy_ms: u64, cooldown: Duration) -> u64 {
    let has_fraction = !cooldown.subsec_nanos().is_multiple_of(1_000_000);
    let cooldown_ms = cooldown
        .as_millis()
        .saturating_add(u128::from(has_fraction));
    policy_ms.max(u64::try_from(cooldown_ms).unwrap_or(u64::MAX))
}

/// What: Decide whether an operation error may be retried.
///
/// Inputs:
/// - `error`: Error returned by one attempt.
///
/// Output:
/// - `true` for network-backed errors that [`is_retryable_error`] accepts.
///
/// Details:
/// - Non-network errors (parse, validation, ...) are never retried.
#[cfg(feature = "aur")]
fn is_retryable_operation_error(error: &ArchToolkitError) -> bool {
    match error {
        ArchToolkitError::Network(e)
        | ArchToolkitError::SearchFailed { source: e, .. }
        | ArchToolkitError::InfoFailed { source: e, .. }
        | ArchToolkitError::CommentsFailed { source: e, .. }
        | ArchToolkitError::PkgbuildFailed { source: e, .. } => is_retryable_error(e).0,
        _ => false,
    }
}

/// What: Retry an operation with exponential backoff and jitter.
///
/// Inputs:
/// - `policy`: Retry policy configuration
/// - `operation_name`: Name of the operation for logging
/// - `context`: Operation context (query/package name) for error messages
/// - `operation`: Async closure that performs the operation and returns `Result<T>`
///
/// Output:
/// - `Result<T>` from the operation, or the last error after all retries exhausted
///
/// Details:
/// - Implements exponential backoff: `delay = min(initial_delay * 2^attempt, max_delay)`
/// - Adds random jitter: `final_delay = delay + random(0..=jitter_max)`
/// - Does not read `Retry-After`; server cooldowns are applied by the AUR operations
///   themselves through the shared archlinux.org limiter.
/// - Logs retry attempts with tracing
/// - Returns immediately on success or non-retryable errors
/// - Preserves operation context in error messages
///
/// # Errors
/// - Returns context-specific errors (`SearchFailed`, `InfoFailed`, etc.) with preserved context
/// - Returns `Err(ArchToolkitError::Parse)` for non-retryable errors
#[cfg(feature = "aur")]
pub async fn retry_with_policy<F, Fut, T>(
    policy: &RetryPolicy,
    operation_name: &str,
    context: &str,
    operation: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    retry_with_policy_impl(policy, operation_name, context, operation, || {
        Duration::ZERO
    })
    .await
}

/// What: Shared retry loop with an optional minimum wait between attempts.
///
/// Inputs:
/// - `policy`: Retry policy configuration.
/// - `operation_name`: Name of the operation for logging.
/// - `context`: Operation context for logging.
/// - `operation`: Async closure that performs one attempt.
/// - `cooldown`: Returns the minimum wait before the next attempt (zero for none).
///
/// Output:
/// - `Result<T>` from the operation, or the last error after all retries are exhausted.
///
/// Details:
/// - Retries at most `policy.max_retries` times; the cooldown never changes the count.
/// - Sleeps `max(policy delay incl. jitter, cooldown())` between attempts.
#[cfg(feature = "aur")]
async fn retry_with_policy_impl<F, Fut, T>(
    policy: &RetryPolicy,
    operation_name: &str,
    context: &str,
    mut operation: F,
    cooldown: impl Fn() -> Duration,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    if !policy.enabled {
        return operation().await;
    }

    let mut attempt: u32 = 0;
    loop {
        let error = match operation().await {
            Ok(value) => {
                if attempt > 0 {
                    debug!(
                        operation = operation_name,
                        context = %context,
                        attempt = attempt.saturating_add(1),
                        "operation succeeded after retries"
                    );
                }
                return Ok(value);
            }
            Err(error) => error,
        };

        if !is_retryable_operation_error(&error) {
            return Err(error);
        }
        if attempt >= policy.max_retries {
            warn!(
                operation = operation_name,
                context = %context,
                max_retries = policy.max_retries,
                "max retries exhausted"
            );
            return Err(error);
        }

        let base_delay_ms = retry_delay_ms(policy, attempt, None, 0);
        let jitter_ms = rand::rng().random_range(0..=policy.jitter_max_ms);
        let policy_ms = retry_delay_ms(policy, attempt, None, jitter_ms);
        let total_delay_ms = retry_sleep_ms(policy_ms, cooldown());

        warn!(
            operation = operation_name,
            context = %context,
            attempt = attempt.saturating_add(1),
            max_retries = policy.max_retries,
            delay_ms = total_delay_ms,
            base_delay_ms,
            jitter_ms,
            "retrying operation after error"
        );

        tokio::time::sleep(Duration::from_millis(total_delay_ms)).await;
        attempt = attempt.saturating_add(1);
    }
}

/// What: Retry an AUR operation while honoring the server-requested archlinux.org cooldown.
///
/// Inputs:
/// - `policy`: Retry policy configuration.
/// - `operation_name`: Name of the operation for logging.
/// - `context`: Operation context (query/package name) for error messages.
/// - `operation`: Async closure that performs one attempt.
///
/// Output:
/// - `Result<T>` from the operation, or the last error after all retries are exhausted.
///
/// Details:
/// - Waits at least the remaining archlinux.org cooldown requested by the server
///   (delay-seconds `Retry-After` on 429/503, capped at 60 s) between attempts; same
///   retry count as [`retry_with_policy`].
/// - Used by the four AUR request paths, which hold the archlinux.org permit across
///   retries, so the cooldown cannot be enforced at admission between attempts.
#[cfg(feature = "aur")]
pub(crate) async fn retry_archlinux_with_policy<F, Fut, T>(
    policy: &RetryPolicy,
    operation_name: &str,
    context: &str,
    operation: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    retry_with_policy_impl(policy, operation_name, context, operation, || {
        remaining_archlinux_cooldown(Instant::now())
    })
    .await
}

// ============================================================================
// ArchClient and Builder
// ============================================================================

#[cfg(feature = "aur")]
/// Default timeout for HTTP requests (30 seconds).
const DEFAULT_TIMEOUT_SECS: u64 = 30;

#[cfg(feature = "aur")]
/// Default user agent string, derived from the crate version at build time.
const DEFAULT_USER_AGENT: &str = concat!("arch-toolkit/", env!("CARGO_PKG_VERSION"));

#[cfg(feature = "aur")]
/// Default health check timeout (5 seconds).
const DEFAULT_HEALTH_CHECK_TIMEOUT_SECS: u64 = 5;

// ============================================================================
// Retry Policy
// ============================================================================

/// What: Configuration for retry policies with exponential backoff and jitter.
///
/// Inputs: None (created via `RetryPolicy::default()` or builder methods)
///
/// Output: `RetryPolicy` instance with configurable retry behavior
///
/// Details:
/// - Controls retry behavior for transient network failures
/// - Supports per-operation-type configuration
/// - Uses exponential backoff with jitter to prevent thundering herd
/// - Can be disabled globally or per operation
#[cfg(feature = "aur")]
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // Per-operation flags are necessary for fine-grained control
pub struct RetryPolicy {
    /// Maximum number of retry attempts (default: 3).
    pub max_retries: u32,
    /// Initial delay in milliseconds before first retry (default: 1000).
    pub initial_delay_ms: u64,
    /// Maximum delay in milliseconds (default: 30000).
    pub max_delay_ms: u64,
    /// Maximum jitter in milliseconds to add to delays (default: 500).
    pub jitter_max_ms: u64,
    /// Whether retries are enabled globally (default: true).
    pub enabled: bool,
    /// Whether to retry search operations (default: true).
    pub retry_search: bool,
    /// Whether to retry info operations (default: true).
    pub retry_info: bool,
    /// Whether to retry comments operations (default: true).
    pub retry_comments: bool,
    /// Whether to retry pkgbuild operations (default: true).
    pub retry_pkgbuild: bool,
}

#[cfg(feature = "aur")]
impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_delay_ms: 1000,
            max_delay_ms: 30_000,
            jitter_max_ms: 500,
            enabled: true,
            retry_search: true,
            retry_info: true,
            retry_comments: true,
            retry_pkgbuild: true,
        }
    }
}

/// What: Main client for arch-toolkit operations.
///
/// Inputs: None (created via `new()` or `builder()`)
///
/// Output: `ArchClient` instance ready for use
///
/// Details:
/// - Wraps `reqwest::Client` with arch-toolkit-specific configuration
/// - Provides access to AUR operations via `aur()` method
/// - Handles rate limiting automatically
/// - Configurable via `ArchClientBuilder`
#[cfg(feature = "aur")]
#[derive(Debug)]
pub struct ArchClient {
    /// Internal HTTP client.
    http_client: ReqwestClient,
    /// User agent string for requests (stored for debugging/future use).
    #[allow(dead_code)]
    // Stored for potential future features (e.g., configuration inspection)
    user_agent: String,
    /// Request timeout (stored for debugging/future use).
    #[allow(dead_code)]
    // Stored for potential future features (e.g., configuration inspection)
    timeout: Duration,
    /// Retry policy configuration.
    retry_policy: RetryPolicy,
    /// Optional cache wrapper.
    cache: Option<CacheWrapper>,
    /// Cache configuration (stored for cache invalidation).
    cache_config: Option<CacheConfig>,
    /// Validation configuration.
    validation_config: ValidationConfig,
    /// Health check timeout (default: 5 seconds).
    health_check_timeout: Duration,
}

#[cfg(feature = "aur")]
impl ArchClient {
    /// What: Create a new `ArchClient` with default configuration.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Result<ArchClient>` with default settings, or error if client creation fails
    ///
    /// Details:
    /// - Default timeout: 30 seconds
    /// - Default user agent: `arch-toolkit/{version}`
    /// - Uses existing rate limiting (500ms base delay)
    ///
    /// # Errors
    /// - Returns `Err(ArchToolkitError::Network)` if `reqwest::Client` creation fails
    pub fn new() -> Result<Self> {
        Self::builder().build()
    }

    /// What: Create a builder for custom `ArchClient` configuration.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `ArchClientBuilder` with default values that can be customized
    ///
    /// Details:
    /// - Starts with sensible defaults
    /// - Use builder methods to customize timeout, user agent, etc.
    /// - Call `build()` to create the `ArchClient`
    #[must_use]
    pub const fn builder() -> ArchClientBuilder {
        ArchClientBuilder::new()
    }

    /// What: Get access to AUR operations.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Aur` wrapper that provides AUR-specific methods
    ///
    /// Details:
    /// - Returns a reference wrapper that provides `search()`, `info()`, `comments()`, `pkgbuild()` methods
    /// - The `Aur` wrapper uses this client's HTTP client and configuration
    #[must_use]
    pub const fn aur(&self) -> crate::aur::Aur<'_> {
        crate::aur::Aur::new(self)
    }

    /// What: Get the internal HTTP client (for internal use).
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - Reference to the internal `reqwest::Client`
    ///
    /// Details:
    /// - Used internally by AUR operations
    /// - Not part of public API
    pub(crate) const fn http_client(&self) -> &ReqwestClient {
        &self.http_client
    }

    /// What: Get the retry policy (for internal use).
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - Reference to the retry policy
    ///
    /// Details:
    /// - Used internally by AUR operations
    /// - Not part of public API
    pub(crate) const fn retry_policy(&self) -> &RetryPolicy {
        &self.retry_policy
    }

    /// What: Get the cache wrapper (for internal use).
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Option<&CacheWrapper>` containing cache if enabled, `None` otherwise
    ///
    /// Details:
    /// - Used internally by AUR operations
    /// - Returns `None` if caching is not enabled
    pub(crate) const fn cache(&self) -> Option<&CacheWrapper> {
        self.cache.as_ref()
    }

    /// What: Get the cache configuration (for internal use).
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Option<&CacheConfig>` containing cache config if set, `None` otherwise
    ///
    /// Details:
    /// - Used internally by AUR operations to check per-operation cache settings
    pub(crate) const fn cache_config(&self) -> Option<&CacheConfig> {
        self.cache_config.as_ref()
    }

    /// What: Get the validation configuration (for internal use).
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - Reference to the validation configuration
    ///
    /// Details:
    /// - Used internally by AUR operations to validate inputs
    pub(crate) const fn validation_config(&self) -> &ValidationConfig {
        &self.validation_config
    }

    /// What: Invalidate cache entries.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `CacheInvalidator` builder for cache invalidation operations
    ///
    /// Details:
    /// - Returns a builder that allows invalidating specific cache entries
    /// - Returns a no-op builder if caching is not enabled
    #[must_use]
    pub const fn invalidate_cache(&self) -> CacheInvalidator<'_> {
        CacheInvalidator::new(self)
    }

    /// What: Quick connectivity check for archlinux.org services.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Result<bool>` - `true` if services are operational, `false` or error otherwise
    ///
    /// Details:
    /// - Performs lightweight HTTP request to AUR RPC API
    /// - Uses shorter timeout than regular operations (5s default)
    /// - Does not count against rate limiting quota
    /// - Useful for pre-flight connectivity checks
    ///
    /// # Errors
    /// - Returns `Err(ArchToolkitError::Network)` if the HTTP request fails
    pub async fn health_check(&self) -> Result<bool> {
        let status = self.health_status().await?;
        Ok(status.is_healthy())
    }

    /// What: Detailed health status for archlinux.org services.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Result<HealthStatus>` with detailed service status and latency
    ///
    /// Details:
    /// - Performs lightweight HTTP request to AUR RPC API
    /// - Measures latency and determines service status
    /// - Uses shorter timeout than regular operations
    /// - Returns `HealthStatus::Degraded` if latency > 2 seconds
    ///
    /// # Errors
    /// - Returns `Err(ArchToolkitError::Network)` if the HTTP request fails
    pub async fn health_status(&self) -> Result<crate::types::HealthStatus> {
        crate::health::check_health(&self.http_client, Some(self.health_check_timeout)).await
    }
}

/// What: Builder for cache invalidation operations.
///
/// Inputs: None (created via `ArchClient::invalidate_cache()`)
///
/// Output:
/// - `CacheInvalidator` that provides methods to invalidate cache entries
///
/// Details:
/// - Provides methods to invalidate specific operations or all caches
/// - No-op if caching is not enabled
#[cfg(feature = "aur")]
pub struct CacheInvalidator<'a> {
    /// Reference to the client.
    client: &'a ArchClient,
}

#[cfg(feature = "aur")]
impl<'a> CacheInvalidator<'a> {
    /// What: Create a new cache invalidator.
    ///
    /// Inputs:
    /// - `client`: Reference to `ArchClient`
    ///
    /// Output:
    /// - `CacheInvalidator` instance
    ///
    /// Details:
    /// - Internal constructor
    const fn new(client: &'a ArchClient) -> Self {
        Self { client }
    }

    /// What: Invalidate search cache for a specific query.
    ///
    /// Inputs:
    /// - `query`: Search query to invalidate
    ///
    /// Output:
    /// - `&Self` for method chaining
    ///
    /// Details:
    /// - Removes the search cache entry for the given query
    /// - No-op if caching is not enabled
    /// - Errors are ignored; use `try_search` to observe them
    #[must_use]
    pub fn search(&self, query: &str) -> &Self {
        let _ = self.try_search(query);
        self
    }

    /// What: Invalidate search cache for a specific query and report disk errors.
    ///
    /// Inputs:
    /// - `query`: Search query to invalidate
    ///
    /// Output:
    /// - `Ok(&Self)` for chaining with `?`
    ///
    /// Details:
    /// - Added in 0.4.0.
    /// - Removes the search cache entry from memory and disk; `Ok(self)` if caching is not
    ///   enabled or the entry does not exist.
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` if removing the disk entry fails for a reason other than "not found".
    pub fn try_search(&self, query: &str) -> std::result::Result<&Self, CacheError> {
        if let Some(cache) = self.client.cache() {
            cache.invalidate(&crate::cache::cache_key_search(query))?;
        }
        Ok(self)
    }

    /// What: Invalidate info cache for specific packages.
    ///
    /// Inputs:
    /// - `names`: Package names to invalidate
    ///
    /// Output:
    /// - `&Self` for method chaining
    ///
    /// Details:
    /// - Removes the info cache entry for the given packages
    /// - No-op if caching is not enabled
    /// - Errors are ignored; use `try_info` to observe them
    #[must_use]
    pub fn info(&self, names: &[&str]) -> &Self {
        let _ = self.try_info(names);
        self
    }

    /// What: Invalidate info cache for specific packages and report disk errors.
    ///
    /// Inputs:
    /// - `names`: Package names whose combined info entry is removed
    ///
    /// Output:
    /// - `Ok(&Self)` for chaining with `?`
    ///
    /// Details:
    /// - Added in 0.4.0.
    /// - Removes the one entry cached for exactly this set of names; use `try_package` to
    ///   remove every entry that lists a package.
    /// - `Ok(self)` if caching is not enabled or the entry does not exist.
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` if removing the disk entry fails for a reason other than "not found".
    pub fn try_info(&self, names: &[&str]) -> std::result::Result<&Self, CacheError> {
        if let Some(cache) = self.client.cache() {
            cache.invalidate(&crate::cache::cache_key_info(names))?;
        }
        Ok(self)
    }

    /// What: Invalidate comments cache for a specific package.
    ///
    /// Inputs:
    /// - `pkgname`: Package name to invalidate
    ///
    /// Output:
    /// - `&Self` for method chaining
    ///
    /// Details:
    /// - Removes the comments cache entry for the given package
    /// - No-op if caching is not enabled
    /// - Errors are ignored; use `try_comments` to observe them
    #[must_use]
    pub fn comments(&self, pkgname: &str) -> &Self {
        let _ = self.try_comments(pkgname);
        self
    }

    /// What: Invalidate comments cache for a specific package and report disk errors.
    ///
    /// Inputs:
    /// - `pkgname`: Package name to invalidate
    ///
    /// Output:
    /// - `Ok(&Self)` for chaining with `?`
    ///
    /// Details:
    /// - Added in 0.4.0.
    /// - `Ok(self)` if caching is not enabled or the entry does not exist.
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` if removing the disk entry fails for a reason other than "not found".
    pub fn try_comments(&self, pkgname: &str) -> std::result::Result<&Self, CacheError> {
        if let Some(cache) = self.client.cache() {
            cache.invalidate(&crate::cache::cache_key_comments(pkgname))?;
        }
        Ok(self)
    }

    /// What: Invalidate pkgbuild cache for a specific package.
    ///
    /// Inputs:
    /// - `package`: Package name to invalidate
    ///
    /// Output:
    /// - `&Self` for method chaining
    ///
    /// Details:
    /// - Removes the pkgbuild cache entry for the given package
    /// - No-op if caching is not enabled
    /// - Errors are ignored; use `try_pkgbuild` to observe them
    #[must_use]
    pub fn pkgbuild(&self, package: &str) -> &Self {
        let _ = self.try_pkgbuild(package);
        self
    }

    /// What: Invalidate pkgbuild cache for a specific package and report disk errors.
    ///
    /// Inputs:
    /// - `package`: Package name to invalidate
    ///
    /// Output:
    /// - `Ok(&Self)` for chaining with `?`
    ///
    /// Details:
    /// - Added in 0.4.0.
    /// - `Ok(self)` if caching is not enabled or the entry does not exist.
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` if removing the disk entry fails for a reason other than "not found".
    pub fn try_pkgbuild(&self, package: &str) -> std::result::Result<&Self, CacheError> {
        if let Some(cache) = self.client.cache() {
            cache.invalidate(&crate::cache::cache_key_pkgbuild(package))?;
        }
        Ok(self)
    }

    /// What: Invalidate all caches for a specific package.
    ///
    /// Inputs:
    /// - `package`: Package name to invalidate
    ///
    /// Output:
    /// - `&Self` for method chaining
    ///
    /// Details:
    /// - Removes all cache entries (info, comments, pkgbuild) for the given package,
    ///   including batched info entries that list the package
    /// - No-op if caching is not enabled
    /// - Errors are ignored; use `try_package` to observe them
    #[must_use]
    pub fn package(&self, package: &str) -> &Self {
        let _ = self.try_package(package);
        self
    }

    /// What: Invalidate all caches for a specific package and report disk errors.
    ///
    /// Inputs:
    /// - `package`: Package name to invalidate
    ///
    /// Output:
    /// - `Ok(&Self)` for chaining with `?`
    ///
    /// Details:
    /// - Added in 0.4.0.
    /// - Removes comments, PKGBUILD and every info entry whose key lists `package`
    ///   (single or batched), in that order.
    /// - Attempts all three steps even when one fails, then returns the first error.
    /// - `Ok(self)` if caching is not enabled.
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` if removing a disk entry fails for a reason other than "not found".
    pub fn try_package(&self, package: &str) -> std::result::Result<&Self, CacheError> {
        let Some(cache) = self.client.cache() else {
            return Ok(self);
        };
        let comments = self.try_comments(package).map(|_| ());
        let pkgbuild = self.try_pkgbuild(package).map(|_| ());
        let info = cache.invalidate_info_for_package(package);
        comments.and(pkgbuild).and(info)?;
        Ok(self)
    }

    /// What: Clear all cache entries.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `&Self` for method chaining
    ///
    /// Details:
    /// - Removes all entries from cache
    /// - No-op if caching is not enabled
    /// - Errors are ignored; use `try_all` to observe them
    #[must_use]
    pub fn all(&self) -> &Self {
        let _ = self.try_all();
        self
    }

    /// What: Clear all cache entries and report disk errors.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Ok(&Self)` for chaining with `?`
    ///
    /// Details:
    /// - Added in 0.4.0.
    /// - Clears memory, then every disk subdirectory, continuing past failed removals.
    /// - `Ok(self)` if caching is not enabled.
    ///
    /// # Errors
    /// - Returns `Err(CacheError::Io)` with the first disk removal error.
    pub fn try_all(&self) -> std::result::Result<&Self, CacheError> {
        if let Some(cache) = self.client.cache() {
            cache.clear()?;
        }
        Ok(self)
    }
}

/// What: Builder for creating `ArchClient` with custom configuration.
///
/// Inputs: None (created via `ArchClient::builder()`)
///
/// Output: `ArchClientBuilder` that can be configured and built
///
/// Details:
/// - Allows customization of timeout, user agent, and other settings
/// - All methods return `&mut Self` for method chaining
/// - Call `build()` to create the `ArchClient`
#[cfg(feature = "aur")]
#[derive(Debug, Clone)]
pub struct ArchClientBuilder {
    /// Request timeout (default: 30 seconds).
    timeout: Option<Duration>,
    /// User agent string (default: "arch-toolkit/0.1.0").
    user_agent: Option<String>,
    /// Retry policy configuration (default: `RetryPolicy::default()`).
    retry_policy: Option<RetryPolicy>,
    /// Cache configuration (default: None, caching disabled).
    cache_config: Option<CacheConfig>,
    /// Validation configuration (default: `ValidationConfig::default()`).
    validation_config: Option<ValidationConfig>,
    /// Health check timeout (default: 5 seconds).
    health_check_timeout: Option<Duration>,
    /// Caller-built HTTP client (default: None, the builder creates one).
    http_client: Option<SuppliedHttpClient>,
}

/// What: A caller-built `reqwest::Client` held by [`ArchClientBuilder`].
///
/// Inputs: None (newtype around the client passed to `ArchClientBuilder::http_client`).
///
/// Output:
/// - Keeps `ArchClientBuilder` `UnwindSafe` and `RefUnwindSafe`.
///
/// Details:
/// - `reqwest::Client` is not `UnwindSafe`, so storing it directly would remove those
///   auto traits from the builder, a breaking change for a minor release. The builder
///   only stores the client and moves it into `build()`, so no state it holds can be
///   observed half-updated after a panic.
#[cfg(feature = "aur")]
#[derive(Debug, Clone)]
struct SuppliedHttpClient(ReqwestClient);

#[cfg(feature = "aur")]
impl std::panic::UnwindSafe for SuppliedHttpClient {}

#[cfg(feature = "aur")]
impl std::panic::RefUnwindSafe for SuppliedHttpClient {}

#[cfg(feature = "aur")]
impl ArchClientBuilder {
    /// What: Create a new builder with default values.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `ArchClientBuilder` with default configuration
    ///
    /// Details:
    /// - Default timeout: 30 seconds
    /// - Default user agent: "arch-toolkit/0.1.0"
    #[must_use]
    pub const fn new() -> Self {
        Self {
            timeout: None,
            user_agent: None,
            retry_policy: None,
            cache_config: None,
            validation_config: None,
            health_check_timeout: None,
            http_client: None,
        }
    }

    /// What: Create a new builder with values from environment variables.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `ArchClientBuilder` with configuration from environment variables
    ///
    /// Details:
    /// - Reads configuration from `ARCH_TOOLKIT_*` environment variables
    /// - Falls back to defaults for missing values; invalid values are ignored and logged as a warning
    /// - Environment variables override default values
    /// - See module documentation for supported environment variables
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: reads environment variables
    pub fn from_env() -> Self {
        Self::new().with_env()
    }

    /// What: Load configuration from environment variables into this builder.
    ///
    /// Inputs: None (called on `Self`)
    ///
    /// Output:
    /// - `Self` for method chaining
    ///
    /// Details:
    /// - Alias for `with_env()` that allows chaining from `ArchClient::builder()`
    /// - Reads configuration from `ARCH_TOOLKIT_*` environment variables
    /// - Environment variable values override existing builder values
    /// - Only sets values for environment variables that are present and valid
    /// - Invalid values are ignored and logged as a warning naming the variable
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: reads environment variables
    pub fn from_env_chain(self) -> Self {
        self.with_env()
    }

    /// What: Merge environment variables into existing builder configuration.
    ///
    /// Inputs: None (called on `Self`)
    ///
    /// Output:
    /// - `Self` for method chaining
    ///
    /// Details:
    /// - Reads configuration from `ARCH_TOOLKIT_*` environment variables
    /// - Environment variable values override existing builder values
    /// - Only sets values for environment variables that are present and valid
    /// - Invalid values are ignored and logged as a warning naming the variable (the value is not logged)
    /// - Useful for allowing environment overrides of code-specified defaults
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: reads environment variables
    pub fn with_env(mut self) -> Self {
        // Set timeout from environment if present
        if let Some(timeout) = env::env_timeout() {
            self.timeout = Some(timeout);
        }

        // Set user agent from environment if present
        if let Some(user_agent) = env::env_user_agent() {
            self.user_agent = Some(user_agent);
        }

        // Set health check timeout from environment if present
        if let Some(health_timeout) = env::env_health_check_timeout() {
            self.health_check_timeout = Some(health_timeout);
        }

        // Configure retry policy from environment variables
        let mut retry_policy_modified = false;
        let mut retry_policy = self.retry_policy.clone().unwrap_or_default();

        if let Some(max_retries) = env::env_max_retries() {
            retry_policy.max_retries = max_retries;
            retry_policy_modified = true;
        }

        if let Some(enabled) = env::env_retry_enabled() {
            retry_policy.enabled = enabled;
            retry_policy_modified = true;
        }

        if let Some(initial_delay) = env::env_retry_initial_delay_ms() {
            retry_policy.initial_delay_ms = initial_delay;
            retry_policy_modified = true;
        }

        if let Some(max_delay) = env::env_retry_max_delay_ms() {
            retry_policy.max_delay_ms = max_delay;
            retry_policy_modified = true;
        }

        if retry_policy_modified {
            self.retry_policy = Some(retry_policy);
        }

        // Configure validation from environment variables
        if let Some(strict) = env::env_validation_strict() {
            let mut validation_config = self.validation_config.clone().unwrap_or_default();
            validation_config.strict_empty = strict;
            self.validation_config = Some(validation_config);
        }

        // Configure cache from environment variables
        // Note: Cache config is more complex, so we only set cache size if cache_config exists
        if let Some(cache_size) = env::env_cache_size() {
            let mut cache_config = self.cache_config.clone().unwrap_or_default();
            cache_config.memory_cache_size = cache_size;
            self.cache_config = Some(cache_config);
        }

        self
    }

    /// What: Set the HTTP request timeout.
    ///
    /// Inputs:
    /// - `timeout`: Duration for request timeout
    ///
    /// Output:
    /// - `&mut Self` for method chaining
    ///
    /// Details:
    /// - Overrides default timeout of 30 seconds
    /// - Applied to all HTTP requests made by this client
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: mutates self and uses Duration
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// What: Set a custom user agent string.
    ///
    /// Inputs:
    /// - `user_agent`: User agent string to use for requests
    ///
    /// Output:
    /// - `&mut Self` for method chaining
    ///
    /// Details:
    /// - Overrides default user agent "arch-toolkit/0.1.0"
    /// - Applied to all HTTP requests made by this client
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: mutates self and uses Into<String>
    pub fn user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = Some(user_agent.into());
        self
    }

    /// What: Set the retry policy configuration.
    ///
    /// Inputs:
    /// - `policy`: Retry policy to use
    ///
    /// Output:
    /// - `Self` for method chaining
    ///
    /// Details:
    /// - Overrides default retry policy
    /// - Applied to all AUR operations made by this client
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: mutates self
    pub fn retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = Some(policy);
        self
    }

    /// What: Set the maximum number of retry attempts.
    ///
    /// Inputs:
    /// - `max_retries`: Maximum number of retries (default: 3)
    ///
    /// Output:
    /// - `Self` for method chaining
    ///
    /// Details:
    /// - Convenience method to set `max_retries` on the retry policy
    /// - Creates default policy if none exists
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: mutates self
    pub fn max_retries(mut self, max_retries: u32) -> Self {
        let mut policy = self.retry_policy.unwrap_or_default();
        policy.max_retries = max_retries;
        self.retry_policy = Some(policy);
        self
    }

    /// What: Enable or disable retries globally.
    ///
    /// Inputs:
    /// - `enabled`: Whether retries are enabled (default: true)
    ///
    /// Output:
    /// - `Self` for method chaining
    ///
    /// Details:
    /// - Convenience method to enable/disable retries
    /// - Creates default policy if none exists
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: mutates self
    pub fn retry_enabled(mut self, enabled: bool) -> Self {
        let mut policy = self.retry_policy.unwrap_or_default();
        policy.enabled = enabled;
        self.retry_policy = Some(policy);
        self
    }

    /// What: Enable or disable retries for a specific operation type.
    ///
    /// Inputs:
    /// - `operation`: Operation name ("search", "info", "comments", "pkgbuild")
    /// - `enabled`: Whether retries are enabled for this operation
    ///
    /// Output:
    /// - `Self` for method chaining
    ///
    /// Details:
    /// - Convenience method to configure per-operation retry behavior
    /// - Creates default policy if none exists
    /// - Invalid operation names are ignored
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: mutates self
    pub fn retry_operation(mut self, operation: &str, enabled: bool) -> Self {
        let mut policy = self.retry_policy.unwrap_or_default();
        match operation {
            "search" => policy.retry_search = enabled,
            "info" => policy.retry_info = enabled,
            "comments" => policy.retry_comments = enabled,
            "pkgbuild" => policy.retry_pkgbuild = enabled,
            _ => {} // Ignore invalid operation names
        }
        self.retry_policy = Some(policy);
        self
    }

    /// What: Set the cache configuration.
    ///
    /// Inputs:
    /// - `config`: Cache configuration to use
    ///
    /// Output:
    /// - `Self` for method chaining
    ///
    /// Details:
    /// - Enables caching with the specified configuration
    /// - If not set, caching is disabled (default)
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: mutates self
    pub fn cache_config(mut self, config: CacheConfig) -> Self {
        self.cache_config = Some(config);
        self
    }

    /// What: Set the validation configuration.
    ///
    /// Inputs:
    /// - `config`: Validation configuration to use
    ///
    /// Output:
    /// - `Self` for method chaining
    ///
    /// Details:
    /// - Overrides default validation configuration
    /// - If not set, uses `ValidationConfig::default()` (strict mode)
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: mutates self
    pub fn validation_config(mut self, config: ValidationConfig) -> Self {
        self.validation_config = Some(config);
        self
    }

    /// What: Set the health check timeout.
    ///
    /// Inputs:
    /// - `timeout`: Duration for health check operations
    ///
    /// Output:
    /// - `Self` for method chaining
    ///
    /// Details:
    /// - Overrides default health check timeout of 5 seconds
    /// - Health checks use shorter timeouts than regular operations
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // Cannot be const: mutates self and uses Duration
    pub fn health_check_timeout(mut self, timeout: Duration) -> Self {
        self.health_check_timeout = Some(timeout);
        self
    }

    /// What: Use a caller-built HTTP client for every request this client makes.
    ///
    /// Inputs:
    /// - `client`: A `reqwest::Client` built with [`crate::http::reqwest`] (the same
    ///   `reqwest` version arch-toolkit uses).
    ///
    /// Output:
    /// - `Self` for method chaining
    ///
    /// Details:
    /// - Lets the caller own network policy that the builder does not expose, such as
    ///   the address family (IPv4/IPv6) through a custom DNS resolver, a proxy, local
    ///   address binding or extra root certificates.
    /// - The supplied client is used as is: `timeout` and `user_agent` set on this
    ///   builder are not applied to it, so set them on the client. Retry, cache,
    ///   validation and health-check settings still apply.
    #[must_use]
    pub fn http_client(mut self, client: ReqwestClient) -> Self {
        self.http_client = Some(SuppliedHttpClient(client));
        self
    }

    /// What: Build the `ArchClient` with the configured settings.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `Result<ArchClient>` with configured client, or error if creation fails
    ///
    /// Details:
    /// - Uses configured values or defaults if not set
    /// - Creates the underlying `reqwest::Client` with timeout and user agent, unless one
    ///   was supplied with [`ArchClientBuilder::http_client`]
    /// - Rate limiting is handled automatically by existing static functions
    ///
    /// # Errors
    /// - Returns `Err(ArchToolkitError::Network)` if `reqwest::Client` creation fails
    pub fn build(self) -> Result<ArchClient> {
        let timeout = self
            .timeout
            .unwrap_or_else(|| Duration::from_secs(DEFAULT_TIMEOUT_SECS));
        let user_agent = self
            .user_agent
            .unwrap_or_else(|| DEFAULT_USER_AGENT.to_string());
        let retry_policy = self.retry_policy.unwrap_or_default();
        let validation_config = self.validation_config.unwrap_or_default();
        let health_check_timeout = self
            .health_check_timeout
            .unwrap_or_else(|| Duration::from_secs(DEFAULT_HEALTH_CHECK_TIMEOUT_SECS));

        let http_client = match self.http_client {
            Some(SuppliedHttpClient(client)) => client,
            None => ReqwestClient::builder()
                .timeout(timeout)
                .user_agent(&user_agent)
                .build()
                .map_err(ArchToolkitError::Network)?,
        };

        // Create cache if config is provided
        let cache = self
            .cache_config
            .as_ref()
            .map(CacheWrapper::new)
            .transpose()
            .map_err(|e| ArchToolkitError::Parse(format!("Failed to create cache: {e}")))?;

        Ok(ArchClient {
            http_client,
            user_agent,
            timeout,
            retry_policy,
            cache,
            cache_config: self.cache_config,
            validation_config,
            health_check_timeout,
        })
    }
}

#[cfg(feature = "aur")]
impl Default for ArchClientBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[cfg(feature = "aur")]
#[allow(clippy::significant_drop_tightening)]
mod tests {
    use super::*;
    use crate::env::test_support::{capture_warnings, lock_env};

    /// What: Compile-time check that a type is `UnwindSafe` and `RefUnwindSafe`.
    ///
    /// Inputs: None (type parameter only).
    ///
    /// Output: None; the call fails to compile when `T` lacks either auto trait.
    ///
    /// Details:
    /// - Used to keep auto traits that 0.3 already provided.
    const fn assert_unwind_safe<T: std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}

    #[test]
    /// What: `ArchClientBuilder` stays `UnwindSafe` and `RefUnwindSafe`.
    ///
    /// Inputs: None.
    ///
    /// Output: Compiles.
    ///
    /// Details:
    /// - 0.3 builders had both auto traits; storing a `reqwest::Client` directly would drop
    ///   them, which cargo-semver-checks reports as a major change.
    fn builder_keeps_unwind_safety() {
        assert_unwind_safe::<ArchClientBuilder>();
    }

    /// What: Accept one connection on a loopback "proxy" and return its first request line.
    ///
    /// Inputs:
    /// - `listener`: Bound loopback listener.
    ///
    /// Output:
    /// - The bytes the client sent, or `None` if nothing connected within 10 seconds.
    ///
    /// Details:
    /// - Answers `403` so the client fails fast; polls so a missing connection cannot hang the test.
    fn accept_one_proxy_request(listener: &std::net::TcpListener) -> Option<String> {
        use std::io::{Read, Write};
        listener.set_nonblocking(true).ok()?;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(connection) => break connection,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() > deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return None,
            }
        };
        stream.set_nonblocking(false).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        let mut buf = [0_u8; 1024];
        let n = stream.read(&mut buf).ok()?;
        let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
        Some(String::from_utf8_lossy(&buf[..n]).into_owned())
    }

    #[tokio::test]
    /// What: AUR requests go through the client supplied with `http_client`.
    ///
    /// Inputs:
    /// - A caller-built client whose only route is a loopback HTTP proxy.
    ///
    /// Output:
    /// - The proxy receives `CONNECT aur.archlinux.org:443`, and the search fails with its 403.
    ///
    /// Details:
    /// - Offline: the proxy never forwards. A builder that ignored the supplied client would
    ///   connect directly and the proxy would see nothing.
    async fn supplied_http_client_is_used_for_aur_requests() {
        let _limiter = LimiterReset::new();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind proxy fixture");
        let addr = listener.local_addr().expect("proxy address");
        let proxy = std::thread::spawn(move || accept_one_proxy_request(&listener));
        let http = ReqwestClient::builder()
            .proxy(reqwest::Proxy::all(format!("http://{addr}")).expect("proxy url"))
            .timeout(Duration::from_secs(5))
            .build()
            .expect("caller client");
        let client = ArchClient::builder()
            .http_client(http)
            .retry_enabled(false)
            .build()
            .expect("arch client");

        let result = client.aur().search("yay").await;

        let request = proxy.join().expect("proxy thread");
        assert!(
            request
                .as_deref()
                .is_some_and(|r| r.starts_with("CONNECT aur.archlinux.org:443")),
            "{request:?}"
        );
        assert!(result.is_err());
    }

    #[tokio::test]
    /// What: Values set on the builder reach the client and its HTTP requests.
    ///
    /// Inputs:
    /// - Timeout, user agent, health check timeout and retry policy, all different from the
    ///   defaults; a local server with one immediate and one very slow path.
    ///
    /// Output:
    /// - The client holds the values, sends the user agent, and gives up on the slow path.
    ///
    /// Details:
    /// - The slow path would take a minute, so only the configured timeout can end it.
    /// - The other request has its own limit, so a busy machine cannot make it time out.
    async fn builder_setters_reach_the_client() {
        use wiremock::matchers::{header, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(path("/agent"))
            .and(header("user-agent", "my-app/2.0"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        Mock::given(path("/slow"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_mins(1)))
            .mount(&server)
            .await;
        let client = ArchClient::builder()
            .timeout(Duration::from_millis(250))
            .user_agent("my-app/2.0")
            .health_check_timeout(Duration::from_secs(10))
            .retry_policy(RetryPolicy {
                max_retries: 7,
                ..Default::default()
            })
            .build()
            .expect("client");

        assert_eq!(client.timeout, Duration::from_millis(250));
        assert_eq!(client.user_agent, "my-app/2.0");
        assert_eq!(client.health_check_timeout, Duration::from_secs(10));
        assert_eq!(client.retry_policy().max_retries, 7);

        let get = |page: &str| client.http_client().get(format!("{}/{page}", server.uri()));
        let agent = get("agent").timeout(Duration::from_secs(30)).send().await;
        assert_eq!(agent.expect("agent").status(), 200);
        assert!(get("slow").send().await.expect_err("slow").is_timeout());
    }

    #[test]
    /// What: `ArchClient::new` builds a client with the documented defaults.
    ///
    /// Inputs:
    /// - No configuration.
    ///
    /// Output:
    /// - Default timeouts, user agent and retry policy, and no cache.
    ///
    /// Details:
    /// - The only offline test that calls `new` itself; the others use the builder.
    fn new_uses_the_defaults() {
        let client = ArchClient::new().expect("client");
        assert_eq!(client.timeout, Duration::from_secs(30));
        assert_eq!(client.health_check_timeout, Duration::from_secs(5));
        assert_eq!(client.user_agent, DEFAULT_USER_AGENT);
        assert_eq!(client.retry_policy().max_retries, 3);
        assert!(client.cache().is_none());
    }

    #[test]
    fn test_retry_policy_default() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.max_retries, 3);
        assert_eq!(policy.initial_delay_ms, 1000);
        assert_eq!(policy.max_delay_ms, 30_000);
        assert_eq!(policy.jitter_max_ms, 500);
        assert!(policy.enabled);
        assert!(policy.retry_search);
        assert!(policy.retry_info);
        assert!(policy.retry_comments);
        assert!(policy.retry_pkgbuild);
    }

    #[test]
    fn test_arch_client_builder_max_retries() {
        let client = ArchClient::builder().max_retries(5).build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder with max_retries should succeed"
        );
        let client = client.expect("client creation should succeed");
        assert_eq!(client.retry_policy().max_retries, 5);
    }

    #[test]
    fn test_arch_client_builder_retry_enabled() {
        let client = ArchClient::builder().retry_enabled(false).build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder with retry_enabled should succeed"
        );
        let client = client.expect("client creation should succeed");
        assert!(!client.retry_policy().enabled);
    }

    #[test]
    fn test_arch_client_builder_retry_operation() {
        let client = ArchClient::builder()
            .retry_operation("pkgbuild", false)
            .build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder with retry_operation should succeed"
        );
        let client = client.expect("client creation should succeed");
        assert!(!client.retry_policy().retry_pkgbuild);
        assert!(client.retry_policy().retry_search); // Other operations still enabled
    }

    /// What: Build a client that cannot reach any server.
    ///
    /// Inputs:
    /// - `cache_config`: Cache settings of the client.
    ///
    /// Output:
    /// - A client whose only route is a closed loopback port, without retries.
    ///
    /// Details:
    /// - Every request fails at once, so an `Ok` answer can only come from the cache.
    fn offline_client(cache_config: CacheConfig) -> ArchClient {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let closed = listener.local_addr().expect("address");
        drop(listener);
        let http = ReqwestClient::builder()
            .proxy(reqwest::Proxy::all(format!("http://{closed}")).expect("proxy url"))
            .timeout(Duration::from_secs(5))
            .build()
            .expect("http client");
        ArchClient::builder()
            .http_client(http)
            .retry_enabled(false)
            .cache_config(cache_config)
            .build()
            .expect("client")
    }

    #[tokio::test]
    /// What: The health methods report an unreachable service.
    ///
    /// Inputs:
    /// - A client without a route to the AUR.
    ///
    /// Output:
    /// - `health_status` is `Unreachable` and `health_check` is `false`; neither is an error.
    ///
    /// Details:
    /// - The classification of real replies is tested in `health.rs`.
    async fn health_methods_report_unreachable_service() {
        let _limiter = LimiterReset::new();
        let client = offline_client(CacheConfig::default());
        let status = client.health_status().await.expect("status");
        assert_eq!(status.aur_api, crate::types::ServiceStatus::Unreachable);
        assert!(!client.health_check().await.expect("check"));
    }

    /// What: Store one entry per cached AUR operation for `yay`.
    ///
    /// Inputs:
    /// - `client`: Client with a cache.
    ///
    /// Output:
    /// - None; the entries are in the client's cache.
    ///
    /// Details:
    /// - Every value is marked `cached`, which no server would send.
    fn seed_cached_replies(client: &ArchClient) {
        use crate::cache::{
            cache_key_comments, cache_key_info, cache_key_pkgbuild, cache_key_search,
        };
        let cache = client.cache().expect("cache");
        let ttl = Duration::from_mins(5);
        let search = serde_json::json!([{
            "name": "yay", "version": "cached", "description": "", "popularity": null,
            "out_of_date": null, "orphaned": false, "maintainer": null
        }]);
        let info = vec![crate::types::AurPackageDetails {
            name: "yay".to_string(),
            version: "cached".to_string(),
            ..Default::default()
        }];
        let comments = serde_json::json!([{"author": "a", "date": "d", "content": "cached"}]);
        cache
            .set(&cache_key_search("yay"), &search, ttl)
            .expect("search");
        cache
            .set(&cache_key_info(&["yay"]), &info, ttl)
            .expect("info");
        cache
            .set(&cache_key_comments("yay"), &comments, ttl)
            .expect("comments");
        cache
            .set(&cache_key_pkgbuild("yay"), &"cached".to_string(), ttl)
            .expect("pkgbuild");
    }

    #[tokio::test]
    /// What: A cached reply is returned without a request.
    ///
    /// Inputs:
    /// - A client without a route to the AUR and one cached entry per operation.
    ///
    /// Output:
    /// - All four operations return the cached value.
    ///
    /// Details:
    /// - A lookup that is skipped or uses another key ends in a connection error.
    async fn cached_replies_need_no_request() {
        let _limiter = LimiterReset::new();
        let client = offline_client(CacheConfig {
            enable_search: true,
            enable_info: true,
            enable_comments: true,
            enable_pkgbuild: true,
            ..CacheConfig::default()
        });
        seed_cached_replies(&client);
        let aur = client.aur();
        assert_eq!(
            aur.search("yay").await.expect("search")[0].version,
            "cached"
        );
        assert_eq!(aur.info(&["yay"]).await.expect("info")[0].version, "cached");
        assert_eq!(
            aur.comments("yay").await.expect("comments")[0].content,
            "cached"
        );
        assert_eq!(aur.pkgbuild("yay").await.expect("pkgbuild"), "cached");
    }

    #[tokio::test]
    /// What: An operation whose cache is disabled does not read cached entries.
    ///
    /// Inputs:
    /// - The same entries, but every `enable_*` flag is off.
    ///
    /// Output:
    /// - All four operations try the network and fail.
    ///
    /// Details:
    /// - The client has no route to the AUR, so an `Ok` would prove a cache read.
    async fn disabled_operations_ignore_the_cache() {
        let _limiter = LimiterReset::new();
        let client = offline_client(CacheConfig::default());
        seed_cached_replies(&client);
        let aur = client.aur();
        assert!(aur.search("yay").await.is_err());
        assert!(aur.info(&["yay"]).await.is_err());
        assert!(aur.comments("yay").await.is_err());
        assert!(aur.pkgbuild("yay").await.is_err());
    }

    #[test]
    fn test_arch_client_builder_from_env_timeout() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_TIMEOUT", "60");
        let client = ArchClientBuilder::from_env().build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder::from_env() with timeout should succeed"
        );
        let client = client.expect("client creation should succeed");
        assert_eq!(client.timeout, Duration::from_mins(1));
    }

    #[test]
    fn test_arch_client_builder_from_env_user_agent() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_USER_AGENT", "test-env-agent/1.0");
        let client = ArchClientBuilder::from_env().build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder::from_env() with user agent should succeed"
        );
        let client = client.expect("client creation should succeed");
        assert_eq!(client.user_agent, "test-env-agent/1.0");
    }

    #[test]
    fn test_arch_client_builder_from_env_health_check_timeout() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_HEALTH_CHECK_TIMEOUT", "10");
        let client = ArchClientBuilder::from_env().build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder::from_env() with health check timeout should succeed"
        );
        let client = client.expect("client creation should succeed");
        assert_eq!(client.health_check_timeout, Duration::from_secs(10));
    }

    #[test]
    fn test_arch_client_builder_from_env_max_retries() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_MAX_RETRIES", "5");
        let client = ArchClientBuilder::from_env().build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder::from_env() with max retries should succeed"
        );
        let client = client.expect("client creation should succeed");
        assert_eq!(client.retry_policy().max_retries, 5);
    }

    #[test]
    fn test_arch_client_builder_from_env_retry_enabled() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_RETRY_ENABLED", "false");
        let client = ArchClientBuilder::from_env().build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder::from_env() with retry enabled should succeed"
        );
        let client = client.expect("client creation should succeed");
        assert!(!client.retry_policy().enabled);
    }

    #[test]
    fn test_arch_client_builder_from_env_retry_delays() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_RETRY_INITIAL_DELAY_MS", "2000");
        env.set("ARCH_TOOLKIT_RETRY_MAX_DELAY_MS", "60000");
        let client = ArchClientBuilder::from_env().build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder::from_env() with retry delays should succeed"
        );
        let client = client.expect("client creation should succeed");
        assert_eq!(client.retry_policy().initial_delay_ms, 2000);
        assert_eq!(client.retry_policy().max_delay_ms, 60000);
    }

    #[test]
    fn test_arch_client_builder_from_env_validation_strict() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_VALIDATION_STRICT", "false");
        let client = ArchClientBuilder::from_env().build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder::from_env() with validation strict should succeed"
        );
        let client = client.expect("client creation should succeed");
        assert!(!client.validation_config().strict_empty);
    }

    #[test]
    /// What: `ARCH_TOOLKIT_CACHE_SIZE` limits the memory cache of the built client.
    ///
    /// Inputs:
    /// - Size 1 from the environment, merged over a cache configuration set in code.
    ///
    /// Output:
    /// - The second entry evicts the first.
    ///
    /// Details:
    /// - `with_env` comes after `cache_config`, because a later `cache_config` replaces the
    ///   value from the environment.
    fn test_arch_client_builder_from_env_cache_size() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_CACHE_SIZE", "1");
        let client = ArchClient::builder()
            .cache_config(CacheConfig {
                enable_search: true,
                ..CacheConfig::default()
            })
            .with_env()
            .build()
            .expect("client");
        let cache = client.cache().expect("cache");
        for key in ["search:first", "search:second"] {
            cache
                .set(key, &"v".to_string(), Duration::from_mins(5))
                .expect("set");
        }
        assert_eq!(cache.get::<String>("search:first"), None);
        assert_eq!(cache.get::<String>("search:second").as_deref(), Some("v"));
    }

    #[test]
    fn test_arch_client_builder_from_env_missing_vars() {
        // The guard clears every managed variable, so this exercises the defaults.
        let _env = lock_env();

        let client = ArchClientBuilder::from_env().build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder::from_env() with missing vars should use defaults"
        );
        let client = client.expect("client creation should succeed");
        // Verify defaults are used
        assert_eq!(client.timeout, Duration::from_secs(DEFAULT_TIMEOUT_SECS));
        assert_eq!(client.user_agent, DEFAULT_USER_AGENT);
        assert_eq!(
            client.health_check_timeout,
            Duration::from_secs(DEFAULT_HEALTH_CHECK_TIMEOUT_SECS)
        );
    }

    #[test]
    fn test_arch_client_builder_with_env_overrides() {
        let env = lock_env();

        // Set code defaults
        let client = ArchClient::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("code-agent/1.0")
            .build();
        assert!(client.is_ok());

        // Now test with_env() overriding code values
        env.set("ARCH_TOOLKIT_TIMEOUT", "60");
        env.set("ARCH_TOOLKIT_USER_AGENT", "env-agent/1.0");
        let client = ArchClient::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("code-agent/1.0")
            .with_env() // Environment should override
            .build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder::with_env() should override code values"
        );
        let client = client.expect("client creation should succeed");
        assert_eq!(client.timeout, Duration::from_mins(1));
        assert_eq!(client.user_agent, "env-agent/1.0");
    }

    #[test]
    fn test_arch_client_builder_with_env_partial_override() {
        let env = lock_env();

        // Only the timeout is present in the environment; the guard guarantees
        // ARCH_TOOLKIT_USER_AGENT is unset for the duration of this test.
        env.set("ARCH_TOOLKIT_TIMEOUT", "90");

        let client = ArchClient::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("code-agent/1.0")
            .with_env() // Only timeout should be overridden
            .build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder::with_env() should partially override"
        );
        let client = client.expect("client creation should succeed");
        assert_eq!(client.timeout, Duration::from_secs(90)); // Overridden
        assert_eq!(client.user_agent, "code-agent/1.0"); // Not overridden
    }

    #[test]
    fn test_arch_client_builder_from_env_invalid_values() {
        let env = lock_env();

        // Set invalid environment variables - they should be ignored
        env.set("ARCH_TOOLKIT_TIMEOUT", "invalid");
        env.set("ARCH_TOOLKIT_MAX_RETRIES", "not-a-number");
        env.set("ARCH_TOOLKIT_RETRY_ENABLED", "maybe");

        let client = ArchClientBuilder::from_env().build();
        assert!(
            client.is_ok(),
            "ArchClientBuilder::from_env() should ignore invalid values"
        );
        let client = client.expect("client creation should succeed");
        // Should use defaults since invalid values were ignored
        assert_eq!(client.timeout, Duration::from_secs(DEFAULT_TIMEOUT_SECS));
        assert_eq!(client.retry_policy().max_retries, 3); // Default
        assert!(client.retry_policy().enabled); // Default
    }

    #[test]
    /// What: Verify `with_env` ignores invalid values and logs one warning per variable.
    ///
    /// Inputs:
    /// - `ARCH_TOOLKIT_TIMEOUT=abc`, `ARCH_TOOLKIT_MAX_RETRIES=-1` and a 60 s code timeout.
    ///
    /// Output:
    /// - The code timeout and default retry count survive; exactly two warnings are logged.
    ///
    /// Details:
    /// - SOL-20: before 0.4.0 these values were dropped without any diagnostic.
    fn with_env_ignores_invalid_values_with_one_warning_each() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_TIMEOUT", "abc");
        env.set("ARCH_TOOLKIT_MAX_RETRIES", "-1");
        let (builder, warnings) = capture_warnings(|| {
            ArchClientBuilder::new()
                .timeout(Duration::from_mins(1))
                .with_env()
        });
        assert_eq!(warnings.len(), 2, "warnings: {warnings:?}");
        let client = builder.build().expect("client creation should succeed");
        assert_eq!(client.timeout, Duration::from_mins(1));
        assert_eq!(client.retry_policy().max_retries, 3);
    }

    #[test]
    /// What: SOL-07 reproduction: a huge Retry-After caps the global backoff at 60 s.
    ///
    /// Inputs:
    /// - `increase_archlinux_backoff(Some(u64::MAX))`.
    ///
    /// Output:
    /// - `current_backoff_ms == ARCHLINUX_MAX_BACKOFF_MS`; the limiter is reset afterwards.
    ///
    /// Details:
    /// - 0.3.0 computed `retry_after * 1000` and panicked in debug builds.
    /// - The limiter is process-global; the `LimiterReset` guard restores it.
    fn sol07_increase_backoff_with_huge_retry_after() {
        let _limiter = LimiterReset::new();
        increase_archlinux_backoff(Some(u64::MAX));
        let (backoff_ms, _) = archlinux_limiter_snapshot();
        assert_eq!(backoff_ms, ARCHLINUX_MAX_BACKOFF_MS);
    }

    #[tokio::test]
    /// What: SOL-07 reproduction: a huge initial delay with a tiny cap retries normally.
    ///
    /// Inputs:
    /// - Loopback wiremock answering 503; policy `max_retries = 3`,
    ///   `initial_delay_ms = 1 << 63`, `max_delay_ms = 1`, no jitter.
    ///
    /// Output:
    /// - `Err` after exactly four operation calls and four server requests.
    ///
    /// Details:
    /// - 0.3.0 overflowed `initial_delay_ms * 2^attempt` on the second attempt and
    ///   panicked in debug builds (wrapping to ~0 ms in release).
    async fn sol07_retry_with_huge_initial_delay_and_tiny_cap() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wiremock::matchers::any;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let client = ReqwestClient::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .expect("client");
        let policy = RetryPolicy {
            max_retries: 3,
            initial_delay_ms: 1 << 63,
            max_delay_ms: 1,
            jitter_max_ms: 0,
            ..RetryPolicy::default()
        };
        let calls = AtomicUsize::new(0);
        let url = server.uri();

        let result: Result<()> = retry_with_policy(&policy, "search", "q", || async {
            calls.fetch_add(1, Ordering::SeqCst);
            let response = client
                .get(&url)
                .send()
                .await
                .map_err(|error| ArchToolkitError::search_failed("q", error))?;
            response
                .error_for_status()
                .map(|_| ())
                .map_err(|error| ArchToolkitError::search_failed("q", error))
        })
        .await;

        assert!(result.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert_eq!(
            server.received_requests().await.unwrap_or_default().len(),
            4
        );
    }

    #[test]
    /// What: `retry_delay_ms` keeps today's delays and saturates extreme inputs.
    ///
    /// Inputs:
    /// - Default-scale policy for attempts 0..=3; huge initial delay with cap 1;
    ///   `Retry-After = u64::MAX`; saturated base plus `u64::MAX` jitter.
    ///
    /// Output:
    /// - 1000, 2000, 4000, 8000; 1; 30000; `u64::MAX`.
    ///
    /// Details:
    /// - New-helper table test; the first row matches the 0.3.0 formula.
    fn retry_delay_ms_table() {
        let normal = RetryPolicy {
            initial_delay_ms: 1000,
            max_delay_ms: 30_000,
            ..RetryPolicy::default()
        };
        for (attempt, expected) in [(0, 1000), (1, 2000), (2, 4000), (3, 8000)] {
            assert_eq!(retry_delay_ms(&normal, attempt, None, 0), expected);
        }
        let huge = RetryPolicy {
            initial_delay_ms: 1 << 63,
            max_delay_ms: 1,
            ..RetryPolicy::default()
        };
        assert_eq!(retry_delay_ms(&huge, 3, None, 0), 1);
        assert_eq!(retry_delay_ms(&normal, 0, Some(u64::MAX), 0), 30_000);
        let uncapped = RetryPolicy {
            initial_delay_ms: u64::MAX,
            max_delay_ms: u64::MAX,
            ..RetryPolicy::default()
        };
        assert_eq!(retry_delay_ms(&uncapped, 40, None, u64::MAX), u64::MAX);
    }

    #[tokio::test]
    /// What: SOL-06: back-to-back admissions start at least 500 ms apart.
    ///
    /// Inputs:
    /// - Reset limiter; four admissions, each permit dropped at once.
    ///
    /// Output:
    /// - Every gap between admissions is at least 500 ms.
    ///
    /// Details:
    /// - 0.3.0 stamped before the sleep, so every second admission had no gap
    ///   (observed `[940, 0, 887]`). Lower bounds only.
    async fn sol06_consecutive_admissions_are_spaced() {
        let _limiter = LimiterReset::new();
        let run = async {
            let mut admitted = Vec::new();
            for _ in 0..4 {
                let permit = rate_limit_archlinux().await;
                admitted.push(Instant::now());
                drop(permit);
            }
            admitted
        };
        let admitted = tokio::time::timeout(Duration::from_secs(30), run)
            .await
            .expect("watchdog");
        let gaps: Vec<Duration> = admitted
            .windows(2)
            .map(|pair| pair[1].saturating_duration_since(pair[0]))
            .collect();
        assert!(
            gaps.iter().all(|gap| *gap >= Duration::from_millis(500)),
            "gaps below the 500 ms base interval: {gaps:?}"
        );
    }

    #[tokio::test]
    /// What: The public `retry_with_policy` ignores a raised AUR backoff.
    ///
    /// Inputs:
    /// - `increase_archlinux_backoff(Some(3))`; loopback server always answering 503;
    ///   policy `max_retries: 3`, 10 ms initial delay, 1 s cap, no jitter.
    ///
    /// Output:
    /// - `Err` after exactly four server calls.
    ///
    /// Details:
    /// - The AUR cooldown only applies inside the private AUR retry wrapper (W06-R1-3).
    async fn generic_retry_unaffected_by_aur_backoff() {
        use wiremock::matchers::any;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _limiter = LimiterReset::new();
        increase_archlinux_backoff(Some(3));
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let client = loopback_test_client(Duration::from_secs(2));
        let policy = RetryPolicy {
            max_retries: 3,
            initial_delay_ms: 10,
            max_delay_ms: 1000,
            jitter_max_ms: 0,
            ..RetryPolicy::default()
        };
        let url = server.uri();
        let run = retry_with_policy(&policy, "other", "q", || async {
            let response = client
                .get(&url)
                .send()
                .await
                .map_err(ArchToolkitError::Network)?;
            response
                .error_for_status()
                .map(|_| ())
                .map_err(ArchToolkitError::Network)
        });
        let result: Result<()> = tokio::time::timeout(Duration::from_secs(30), run)
            .await
            .expect("watchdog");
        assert!(result.is_err());
        assert_eq!(
            server.received_requests().await.unwrap_or_default().len(),
            4
        );
    }

    #[test]
    /// What: `backoff_update_for` follows HTTP throttling semantics.
    ///
    /// Inputs:
    /// - Status/`Retry-After` pairs from RFC 6585 §4 and RFC 9110 §10.2.3, §15.6.4.
    ///
    /// Output:
    /// - 2xx → `Reset`; 429 → `Increase`; 503 + header → `Increase`; others → `Keep`.
    ///
    /// Details:
    /// - New helper; expected values come from the RFCs, not from the code.
    fn backoff_update_for_follows_http_semantics() {
        use reqwest::StatusCode;
        let cases = [
            (StatusCode::OK, None, BackoffUpdate::Reset),
            (StatusCode::NO_CONTENT, None, BackoffUpdate::Reset),
            (
                StatusCode::TOO_MANY_REQUESTS,
                Some(3),
                BackoffUpdate::Increase(Some(3)),
            ),
            (
                StatusCode::TOO_MANY_REQUESTS,
                None,
                BackoffUpdate::Increase(None),
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Some(5),
                BackoffUpdate::Increase(Some(5)),
            ),
            (StatusCode::SERVICE_UNAVAILABLE, None, BackoffUpdate::Keep),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Some(5),
                BackoffUpdate::Keep,
            ),
            (StatusCode::NOT_FOUND, None, BackoffUpdate::Keep),
            (StatusCode::BAD_REQUEST, None, BackoffUpdate::Keep),
        ];
        for (status, retry_after, expected) in cases {
            assert_eq!(
                backoff_update_for(status, retry_after),
                expected,
                "{status} {retry_after:?}"
            );
        }
    }

    #[tokio::test]
    /// What: An HTTP-date `Retry-After` on 503 leaves the backoff unchanged.
    ///
    /// Inputs:
    /// - Loopback 503 with `Retry-After: Wed, 21 Oct 2026 07:28:00 GMT`.
    ///
    /// Output:
    /// - `backoff_update_for(503, extract_retry_after(..)) == Keep`.
    ///
    /// Details:
    /// - Pins the documented delay-seconds-only scope of `extract_retry_after`.
    async fn retry_after_http_date_is_keep() {
        use wiremock::matchers::any;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(
                ResponseTemplate::new(503)
                    .insert_header("Retry-After", "Wed, 21 Oct 2026 07:28:00 GMT"),
            )
            .mount(&server)
            .await;
        let response = loopback_test_client(Duration::from_secs(5))
            .get(server.uri())
            .send()
            .await
            .expect("loopback response");
        let retry_after = extract_retry_after(&response);
        assert_eq!(retry_after, None);
        assert_eq!(
            backoff_update_for(response.status(), retry_after),
            BackoffUpdate::Keep
        );
    }

    #[test]
    /// What: Responses raise, keep and reset the shared backoff as specified.
    ///
    /// Inputs:
    /// - 429 + `Retry-After: 3`, then 503 without header, 500, then 200.
    ///
    /// Output:
    /// - `(3000, 1)`, `(3000, 1)`, `(3000, 1)`, `(500, 0)`.
    ///
    /// Details:
    /// - New helper; claims no baseline failure.
    fn record_response_raises_and_resets_backoff() {
        use reqwest::StatusCode;
        let _limiter = LimiterReset::new();
        record_archlinux_response(StatusCode::TOO_MANY_REQUESTS, Some(3));
        assert_eq!(archlinux_limiter_snapshot(), (3000, 1));
        record_archlinux_response(StatusCode::SERVICE_UNAVAILABLE, None);
        assert_eq!(archlinux_limiter_snapshot(), (3000, 1));
        record_archlinux_response(StatusCode::INTERNAL_SERVER_ERROR, None);
        assert_eq!(archlinux_limiter_snapshot(), (3000, 1));
        record_archlinux_response(StatusCode::OK, None);
        assert_eq!(archlinux_limiter_snapshot(), (500, 0));
    }

    #[test]
    /// What: The remaining cooldown is measured from the throttling response.
    ///
    /// Inputs:
    /// - Failures 1, backoff 1000 ms, last request 2 s before `now`; then 200 ms before.
    ///
    /// Output:
    /// - `Duration::ZERO`, then 800 ms.
    ///
    /// Details:
    /// - An elapsed cooldown yields zero even while the failure counter is raised.
    fn remaining_cooldown_uses_response_anchor() {
        let _limiter = LimiterReset::new();
        let now = Instant::now();
        {
            let mut limiter = lock_archlinux_limiter();
            limiter.consecutive_failures = 1;
            limiter.current_backoff_ms = 1000;
            limiter.last_request = now.checked_sub(Duration::from_secs(2)).unwrap_or(now);
        }
        assert_eq!(remaining_archlinux_cooldown(now), Duration::ZERO);
        let Some(recent) = now.checked_sub(Duration::from_millis(200)) else {
            return;
        };
        lock_archlinux_limiter().last_request = recent;
        assert_eq!(
            remaining_archlinux_cooldown(now),
            Duration::from_millis(800)
        );
    }

    #[test]
    /// What: `retry_sleep_ms` takes the larger of policy delay and cooldown.
    ///
    /// Inputs:
    /// - `(1000, 0)`, `(1000, 3 s)`, `(4000, 1 s)`, `(1000, 60 s)`, `(0, Duration::MAX)`.
    ///
    /// Output:
    /// - 1000, 3000, 4000, 60000, `u64::MAX`.
    ///
    /// Details:
    /// - No early exit: a long cooldown is waited, not skipped.
    fn retry_sleep_ms_table() {
        assert_eq!(retry_sleep_ms(1000, Duration::ZERO), 1000);
        assert_eq!(retry_sleep_ms(1000, Duration::from_secs(3)), 3000);
        assert_eq!(retry_sleep_ms(4000, Duration::from_secs(1)), 4000);
        assert_eq!(retry_sleep_ms(1000, Duration::from_mins(1)), 60_000);
        assert_eq!(retry_sleep_ms(0, Duration::MAX), u64::MAX);
    }

    #[test]
    /// What: `retry_sleep_ms` never sleeps less than a fractional cooldown (W06-I1-1).
    ///
    /// Inputs:
    /// - Cooldowns with sub-millisecond remainders and small policy delays.
    ///
    /// Output:
    /// - The selected sleep, as a `Duration`, is at least the cooldown; whole milliseconds
    ///   are unchanged and the policy delay still wins when larger.
    ///
    /// Details:
    /// - Truncating `as_millis()` turned 999.999999 ms into 999 ms, so a retry could start
    ///   before the response-anchored deadline.
    fn retry_sleep_ms_rounds_fractional_cooldown_up() {
        for (policy_ms, cooldown) in [
            (10, Duration::from_nanos(999_999_999)),
            (0, Duration::from_nanos(1)),
            (1000, Duration::from_nanos(2_500_000_001)),
            (0, Duration::from_micros(1500)),
        ] {
            let selected = Duration::from_millis(retry_sleep_ms(policy_ms, cooldown));
            assert!(
                selected >= cooldown,
                "sleep {selected:?} shorter than cooldown {cooldown:?}"
            );
        }
        assert_eq!(retry_sleep_ms(10, Duration::from_nanos(999_999_999)), 1000);
        assert_eq!(retry_sleep_ms(0, Duration::from_micros(1500)), 2);
        assert_eq!(
            retry_sleep_ms(5000, Duration::from_nanos(1_000_000_001)),
            5000
        );
        assert_eq!(retry_sleep_ms(0, Duration::from_millis(7)), 7);
        assert_eq!(retry_sleep_ms(0, Duration::ZERO), 0);
    }

    #[test]
    /// What: `admission_delay` waits the rest of the interval plus jitter.
    ///
    /// Inputs:
    /// - Interval 500 ms with elapsed 100/500/900 ms and various jitter; extreme values.
    ///
    /// Output:
    /// - 400 ms, 600 ms, 0, 0; no panic for `u64::MAX`.
    ///
    /// Details:
    /// - No jitter is added when no wait is needed, as in 0.3.0.
    fn admission_delay_table() {
        let ms = Duration::from_millis;
        assert_eq!(admission_delay(ms(100), 500, 0), ms(400));
        assert_eq!(admission_delay(ms(100), 500, 200), ms(600));
        assert_eq!(admission_delay(ms(500), 500, 0), Duration::ZERO);
        assert_eq!(admission_delay(ms(900), 500, 300), Duration::ZERO);
        let extreme = admission_delay(Duration::ZERO, u64::MAX, u64::MAX);
        assert!(extreme >= Duration::from_millis(u64::MAX));
    }

    #[test]
    /// What: Admission jitter is only drawn while the backoff is raised.
    ///
    /// Inputs:
    /// - Failure counts 0 and 1.
    ///
    /// Output:
    /// - 0 and 500.
    ///
    /// Details:
    /// - Proves the base delay has no jitter without asserting elapsed upper bounds.
    fn admission_jitter_only_when_backoff_raised() {
        assert_eq!(admission_jitter_max_ms(0), 0);
        assert_eq!(admission_jitter_max_ms(1), 500);
    }

    #[tokio::test]
    /// What: `Retry-After: 0` cannot disable spacing, and doubling recovers from it.
    ///
    /// Inputs:
    /// - Pure floor check; then 429 + `Retry-After: 0`, 429 without header, and an admission.
    ///
    /// Output:
    /// - 500 ms delay; backoff at least 1000 ms; the admission waits at least 500 ms.
    ///
    /// Details:
    /// - W06-R1-2: the admission interval is `max(backoff, 500 ms)`.
    async fn admission_floor_after_zero_retry_after() {
        use reqwest::StatusCode;
        assert_eq!(
            admission_delay(Duration::ZERO, ARCHLINUX_BASE_DELAY_MS, 0),
            Duration::from_millis(500)
        );
        let _limiter = LimiterReset::new();
        record_archlinux_response(StatusCode::TOO_MANY_REQUESTS, Some(0));
        record_archlinux_response(StatusCode::TOO_MANY_REQUESTS, None);
        let (backoff_ms, failures) = archlinux_limiter_snapshot();
        assert!(backoff_ms >= 1000, "{backoff_ms}");
        assert_eq!(failures, 2);
        lock_archlinux_limiter().current_backoff_ms = 0;
        let start = Instant::now();
        note_archlinux_request_start();
        let permit = tokio::time::timeout(Duration::from_secs(30), rate_limit_archlinux())
            .await
            .expect("watchdog");
        let elapsed = start.elapsed();
        drop(permit);
        assert!(elapsed >= Duration::from_millis(500), "{elapsed:?}");
    }

    #[tokio::test]
    /// What: A recorded cooldown delays the next admission.
    ///
    /// Inputs:
    /// - 429 with `Retry-After: 1`, then `rate_limit_archlinux()`.
    ///
    /// Output:
    /// - At least 1 s elapsed since before the response was recorded.
    ///
    /// Details:
    /// - RFC 9110 §10.2.3: the delay counts from the response.
    async fn cooldown_applies_to_next_admission() {
        let _limiter = LimiterReset::new();
        let start = Instant::now();
        record_archlinux_response(reqwest::StatusCode::TOO_MANY_REQUESTS, Some(1));
        let permit = tokio::time::timeout(Duration::from_secs(30), rate_limit_archlinux())
            .await
            .expect("watchdog");
        let elapsed = start.elapsed();
        drop(permit);
        assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
    }
}

#[cfg(test)]
#[cfg(feature = "aur")]
mod cache_invalidation_tests {
    use super::*;

    /// What: Build a client with a memory-only info/comments/pkgbuild cache.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `ArchClient` whose cache never touches the disk.
    ///
    /// Details:
    /// - Panics if the client cannot be built (test setup failure).
    fn memory_cache_client() -> ArchClient {
        ArchClient::builder()
            .cache_config(CacheConfig {
                enable_info: true,
                enable_comments: true,
                enable_pkgbuild: true,
                ..CacheConfig::default()
            })
            .build()
            .expect("client")
    }

    #[test]
    /// What: SOL-17: `package()` removes every info entry that lists the package.
    ///
    /// Inputs:
    /// - Info entries for `yay`, `paru,yay`, `paru`, `yay-git`, and `comments:yay`.
    ///
    /// Output:
    /// - `yay` entries and comments are gone; `paru` and `yay-git` stay.
    ///
    /// Details:
    /// - Expected result from the `CacheInvalidator::package` rustdoc
    ///   ("Removes all cache entries (info, comments, pkgbuild)").
    fn sol17_package_invalidation_removes_info() {
        let client = memory_cache_client();
        let cache = client.cache().expect("cache");
        let ttl = Duration::from_mins(15);
        let keys = [
            crate::cache::cache_key_info(&["yay"]),
            crate::cache::cache_key_info(&["paru", "yay"]),
            crate::cache::cache_key_info(&["paru"]),
            crate::cache::cache_key_info(&["yay-git"]),
            crate::cache::cache_key_comments("yay"),
        ];
        for key in &keys {
            cache.set(key, &"v".to_string(), ttl).expect("set");
        }
        let _ = client.invalidate_cache().package("yay");
        let present: Vec<bool> = keys
            .iter()
            .map(|key| cache.get::<String>(key).is_some())
            .collect();
        assert_eq!(present, [false, false, true, true, false]);
    }

    #[test]
    /// What: `try_package` is `Ok` when the client has no cache.
    ///
    /// Inputs:
    /// - Client built without a cache configuration.
    ///
    /// Output:
    /// - `Ok`.
    ///
    /// Details:
    /// - All `try_*` methods are no-ops without a cache.
    fn try_package_reports_ok_without_cache() {
        let client = ArchClient::builder().build().expect("client");
        assert!(client.invalidate_cache().try_package("yay").is_ok());
        assert!(client.invalidate_cache().try_all().is_ok());
    }

    /// What: Client whose cache uses a temp directory for disk storage.
    ///
    /// Inputs:
    /// - `dir`: Disk cache directory
    ///
    /// Output:
    /// - `ArchClient` with `wrapper_at(dir)` as its cache
    ///
    /// Details:
    /// - Never touches the user's `~/.cache`.
    #[cfg(feature = "cache-disk")]
    fn disk_cache_client(dir: &std::path::Path) -> ArchClient {
        let mut client = ArchClient::builder().build().expect("client");
        client.cache = Some(crate::cache::wrapper_at(dir));
        client
    }

    #[cfg(feature = "cache-disk")]
    #[test]
    /// What: W07-I2-2: `try_package` during a sweep's check is never undone.
    ///
    /// Inputs:
    /// - Live `comments:yay` and `pkgbuild:yay`; a sweep paused on each; a concurrent
    ///   `invalidate_cache().try_package("yay")` on another client.
    ///
    /// Output:
    /// - `try_package` returns `Ok` and both keys miss afterwards.
    ///
    /// Details:
    /// - Port of the round-2 reproduction through the public client API.
    fn try_package_during_sweep_check_stays_invalidated() {
        use crate::cache::race_harness::{entry_path, pause_sweep, set_entry, spawn_op};
        let temp = tempfile::TempDir::new().expect("tmp");
        let dir = temp.path().to_path_buf();
        drop(disk_cache_client(&dir));
        for key in ["comments:yay", "pkgbuild:yay"] {
            set_entry(&dir, key, "before-package-invalidation");
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs());
            let sweep =
                pause_sweep(&entry_path(&dir, key), now).expect("sweep takes the candidate");
            let op_dir = dir.clone();
            let invalidation = spawn_op(move || {
                disk_cache_client(&op_dir)
                    .invalidate_cache()
                    .try_package("yay")
                    .map(|_| ())
                    .expect("try_package");
            });
            invalidation.wait_briefly();
            sweep.finish();
            invalidation.join();
            let value: Option<String> = crate::cache::wrapper_at(&dir).get(key);
            assert_eq!(value, None, "sweep resurrected {key} after try_package");
        }
    }

    /// What: Make a directory read-only and report whether that is enforced.
    ///
    /// Inputs:
    /// - `dir`: Directory to set to mode 0555
    ///
    /// Output:
    /// - `true` when a file can no longer be created there; otherwise the mode is restored,
    ///   a skip message is printed and `false` is returned (for example as root).
    ///
    /// Details:
    /// - Callers restore mode 0755 before asserting so the temp dir can be removed.
    #[cfg(all(feature = "cache-disk", unix))]
    fn make_read_only(dir: &std::path::Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        let probe = dir.join("probe");
        if std::fs::File::create(&probe).is_ok() {
            let _ = std::fs::remove_file(&probe);
            restore_mode(dir);
            eprintln!("skipping: directory permissions are not enforced for this user");
            return false;
        }
        true
    }

    /// What: Restore a directory to mode 0755.
    ///
    /// Inputs:
    /// - `dir`: Directory
    ///
    /// Output: None
    ///
    /// Details:
    /// - Panics on failure (test-only).
    #[cfg(all(feature = "cache-disk", unix))]
    fn restore_mode(dir: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    #[cfg(all(feature = "cache-disk", unix))]
    #[test]
    /// What: `try_pkgbuild` returns the disk removal error.
    ///
    /// Inputs:
    /// - Stored `pkgbuild:yay`; `pkgbuild/` read-only.
    ///
    /// Output:
    /// - `Err(CacheError::Io(_))`.
    ///
    /// Details:
    /// - Exercises the public key construction and error propagation.
    fn try_pkgbuild_propagates_disk_error() {
        let temp = tempfile::TempDir::new().expect("tmp");
        let client = disk_cache_client(temp.path());
        let cache = client.cache().expect("cache");
        cache
            .set("pkgbuild:yay", &"v".to_string(), Duration::from_mins(5))
            .expect("set");
        let dir = temp.path().join("pkgbuild");
        if !make_read_only(&dir) {
            return;
        }
        let result = client.invalidate_cache().try_pkgbuild("yay").map(|_| ());
        restore_mode(&dir);
        assert!(matches!(result, Err(CacheError::Io(_))), "{result:?}");
    }

    #[cfg(all(feature = "cache-disk", unix))]
    #[test]
    /// What: `try_package` returns the first error and still runs the later steps.
    ///
    /// Inputs:
    /// - Stored `comments:yay`, `pkgbuild:yay`, `info:yay`; `comments/` read-only.
    ///
    /// Output:
    /// - The comments error is returned; `pkgbuild:yay` and `info:yay` are gone.
    ///
    /// Details:
    /// - A fresh client on the same directory checks the disk state.
    fn try_package_returns_first_error_and_continues() {
        let temp = tempfile::TempDir::new().expect("tmp");
        let client = disk_cache_client(temp.path());
        let cache = client.cache().expect("cache");
        for key in ["comments:yay", "pkgbuild:yay", "info:yay"] {
            cache
                .set(key, &"v".to_string(), Duration::from_mins(5))
                .expect("set");
        }
        let dir = temp.path().join("comments");
        if !make_read_only(&dir) {
            return;
        }
        let result = client.invalidate_cache().try_package("yay").map(|_| ());
        restore_mode(&dir);
        assert!(matches!(result, Err(CacheError::Io(_))), "{result:?}");
        let fresh = disk_cache_client(temp.path());
        let fresh_cache = fresh.cache().expect("cache");
        assert_eq!(fresh_cache.get::<String>("pkgbuild:yay"), None);
        assert_eq!(fresh_cache.get::<String>("info:yay"), None);
        assert_eq!(
            fresh_cache.get::<String>("comments:yay").as_deref(),
            Some("v")
        );
    }
}
