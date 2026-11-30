# Wave 6: HTTP client, rate limiting and health

Base: `release/0.4.0` after waves 0 and 1 are merged (source at `main` `0f3a06f` = `v0.3.0` plus those waves). Line numbers below are from `0f3a06f`; wave 1 shifts `client.rs` by a few lines around `:138-165` and `:380-395`.

## 1. Goal

All AUR operations share one process-wide rate limiter in `src/client.rs`. It is meant to space requests at least 500 ms apart and to back off when the server says it is overloaded, but today it does neither reliably. A `429 Too Many Requests` with `Retry-After: 3` is retried after about 12 ms, the shared backoff is reset as soon as any response arrives (even a 429), and nothing ever raises it. Because the timestamp is taken before the sleep, every second queued request goes out with no gap. Separately, PKGBUILD downloads ignore the client's timeout and always use 10 s. The health check buffers a body of any size, measures latency before the body has arrived, and reports a stalled body as `Degraded` instead of `Timeout`. After this wave the limiter keeps a real 500 ms start-to-start gap, honors `Retry-After` on 429 and 503, and resets only after a 2xx. PKGBUILD uses the configured timeout, and the health check reads a bounded body and reports latency and timeouts correctly. Under the uncached-request model in §5.1, limiting jitter to raised backoff increases prefetch time by about 11 %; real Pacsea selection latency remains to be measured in wave 11.

## 2. Scope

| ID | Sev | Change |
| --- | --- | --- |
| SOL-05 | medium | `client.rs` + `perform_{search,info,comments,pkgbuild}_request`: reset the backoff only after a 2xx; raise it on 429 (with or without `Retry-After`) and on 503 with `Retry-After`; the retry loop sleeps for the larger of the policy delay and the raised backoff. |
| SOL-06 | low | `rate_limit_archlinux`: record the admission time after the sleep. The PKGBUILD limiter (`aur/pkgbuild.rs:72-101`) reserves its slot instead of stamping before the sleep. |
| SOL-16 | medium | `aur/pkgbuild.rs:158`: drop the per-request `.timeout(10 s)` so the client timeout applies (D5). |
| SOL-14 | low | `health.rs`: read the body through `crate::http::read_bounded_response_text` with a 64 KiB cap. |
| SOL-15 | low | `health.rs`: measure latency after the body is read, and classify a body-read timeout as `Timeout`. Add a private `check_health_at` seam. |

**Non-goals**

- `Retry-After` in HTTP-date form (RFC 9110 §10.2.3 allows it). `extract_retry_after` keeps parsing delay-seconds only, as its rustdoc already says. A date value is treated as "no header", so a 429 doubles the backoff and a 503 leaves it unchanged. Parsing dates would mean new date code while wave 10 is replacing `chrono`.
- The archweb fallback in `index/fetch.rs:439-470` (wave 5). It uses `rate_limit_archlinux` and therefore gets the SOL-06 spacing fix automatically, but it does not start reporting statuses to the limiter in this wave.
- Rate limiting for the health check. It does not use the limiter today and keeps it that way.
- New public knobs (configurable base delay, jitter or caps). None are needed for the fix. If one is wanted later, it goes into a new `#[non_exhaustive]` options type, because `RetryPolicy` is exhaustive.
- The overflow and saturation fixes in `retry_delay_ms` and `increase_archlinux_backoff` (wave 1, SOL-07). This wave builds on them.
- Pacsea's own copy of the PKGBUILD limiter pattern (`pacsea/src/sources/pkgbuild.rs:~80-110`), which belongs to wave 11 or later Pacsea work. It is listed under "Discovered while planning".

## 3. Decisions applied

- **D5 (SOL-16):** inherit the client timeout. Default clients go from 10 s to 30 s for PKGBUILD. Pacsea configures 10 s and sees no change.
- **D6:** ships in 0.4.0. Nothing is deprecated, so `since` does not apply.
- **Ground rule 4:** every change here is an in-place fix. The rustdoc already promises exponential backoff (`client.rs:76`), "Respects Retry-After" (`client.rs:300`), "all operations use the client's configured timeout" (`aur/mod.rs:52`) and "round-trip latency" (`health.rs:30`).

Settled in this plan (the brief asked for these decisions):

| Question | Decision | Why |
| --- | --- | --- |
| Which responses change the shared backoff? | **2xx → reset.** **429 → increase** (`Retry-After` seconds if present, otherwise doubling). **503 with a parseable `Retry-After` → increase** to that value. **Everything else → no change:** other 4xx, other 5xx, 503 without the header, 3xx, and transport errors (timeout, connect). | 429 (RFC 6585 §4) and 503 + `Retry-After` (RFC 9110 §15.6.4, §10.2.3) are the server telling us to slow down. A timeout or a connection error during an outage, or while the machine is offline, would otherwise drive the backoff to 60 s, and Pacsea's first request after reconnecting would then hang for up to a minute. A 404 (for example comments of a missing package) proves nothing about throttling. |
| Is the cooldown measured from the request or from the response? | From the **response**. When the backoff is raised, the limiter's last-request time is set to "now" (the moment the 429/503 was received). | RFC 9110 §10.2.3: the delay counts from receipt of the response. Anchoring at the request start would under-wait by one round trip. |
| Jitter at the base delay? | **No.** Jitter (0-500 ms) is added only while the backoff is raised (`consecutive_failures > 0`). | One process with a semaphore cannot cause a thundering herd at the base interval, so jitter there only adds latency. Under backoff, jitter still spreads out clients that were throttled together. See the latency table in §5.1. |
| Retry loop vs. server cooldown (revised per review W06-R1-3) | The public generic `retry_with_policy` keeps its retry count and delay behavior exactly (only wave 1's saturating arithmetic). The four AUR helpers use a new **private** wrapper `retry_archlinux_with_policy` with the same retry count, whose sleep is `max(policy delay incl. jitter, remaining archlinux cooldown)`. The remaining cooldown is measured from the 429/503 response anchor (not from the failure counter) and is already capped at 60 s by `ARCHLINUX_MAX_BACKOFF_MS`. There is **no early exit**. | The AUR operation holds the one global permit across its retries (`aur/search.rs:75,89` etc.), so the cooldown cannot be enforced at admission between attempts; the wrapper enforces it there. Waiting the server-requested cooldown restores the documented "Respects Retry-After". Unrelated callers of `retry_with_policy` are not affected by AUR throttling, and no retry count changes, so no new API or decision is needed. |
| Should the limiter's base 500 ms count while it is raised? | The effective admission interval is `max(current_backoff_ms, ARCHLINUX_BASE_DELAY_MS)` (500 ms floor; W06-R1-2). `increase_archlinux_backoff` keeps its public assignment semantics, so `Retry-After: 0` may store 0, but admission never waits less than 500 ms. Before an internal 429-without-header increase, `record_archlinux_response` lifts a stored value below 500 ms back to 500 ms, so doubling recovers (0 → 500 → 1000). | `Retry-After: 0` is valid (RFC 9110 §10.2.3, non-negative delay-seconds); without the floor one such response would disable spacing and make doubling stick at 0. |
| Health body cap | `64 * 1024` bytes. | The real `rpc/v5/info` reply is about 60 bytes. 64 KiB leaves room for an HTML error page from a proxy and still bounds memory. |
| Health classification of an unreadable body | Timeout during body read → `Timeout`. Oversized, invalid UTF-8, other transport error, invalid JSON, missing `version`/`type` → `Degraded` (as today for JSON errors). | `Timeout` matches the rustdoc ("Timeout = `Timeout`"). The rest keep the existing "responded, but wrong" meaning. |
| Seam signature | `check_health_at(client, url, timeout, degraded_after)`. This adds a fourth parameter to the verifier's `(client, url, timeout)`. Introduced in a behavior-preserving preparation commit (step 7a) before the health tests (W06-R1-5). | Lets tests use a 200 ms threshold instead of the 2 s constant, so the slow-body test takes well under a second. `check_health` passes `DEGRADED_LATENCY_THRESHOLD`. |
| `Retry-After` HTTP-date | Out of scope: the existing public `extract_retry_after` documents delay-seconds only (`client.rs:278-280`). A 503 with only an HTTP-date `Retry-After` gets `Keep` (no shared cooldown); test 7.1 pins this. The 60 s cap is also kept (`ARCHLINUX_MAX_BACKOFF_MS`), so a requested 120 s is honored as 60 s. | Completion claims say "delay-seconds Retry-After", not full RFC 9110 coverage. |

No `OPEN` items.

## 4. Public API changes

None. No public signature, field, variant or feature changes. Every new item is private or `pub(crate)` inside `src/client.rs` (a `pub mod`, so the visibility must be spelled `pub(crate)`, not `pub`), `src/aur/pkgbuild.rs` or `src/health.rs`:

```rust
// src/client.rs, all #[cfg(feature = "aur")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackoffUpdate { Reset, Increase(Option<u64>), Keep }

fn backoff_update_for(status: reqwest::StatusCode, retry_after_seconds: Option<u64>) -> BackoffUpdate;
pub(crate) fn record_archlinux_response(status: reqwest::StatusCode, retry_after_seconds: Option<u64>);
pub(crate) fn note_archlinux_request_start();
fn remaining_archlinux_cooldown(now: Instant) -> Duration;
const fn admission_jitter_max_ms(consecutive_failures: u32) -> u64;
pub(crate) fn admission_delay(elapsed: Duration, interval_ms: u64, jitter_ms: u64) -> Duration;
fn retry_sleep_ms(policy_ms: u64, cooldown: Duration) -> u64;
async fn retry_with_policy_impl<F, Fut, T>(policy: &RetryPolicy, operation: &str, context: &str, f: F, cooldown: impl Fn() -> Duration) -> Result<T>;
pub(crate) async fn retry_archlinux_with_policy<F, Fut, T>(policy: &RetryPolicy, operation: &str, context: &str, f: F) -> Result<T>;
#[cfg(test)] pub(crate) fn reset_archlinux_limiter_for_tests();
#[cfg(test)] pub(crate) fn archlinux_limiter_snapshot() -> (u64, u32); // (current_backoff_ms, consecutive_failures)

// src/aur/pkgbuild.rs
fn reserve_pkgbuild_slot(last_request: &mut Option<Instant>, now: Instant) -> Duration;

// src/health.rs
const MAX_HEALTH_RESPONSE_BYTES: usize = 64 * 1024;
async fn check_health_at(client: &Client, url: &str, timeout: Duration, degraded_after: Duration) -> Result<HealthStatus>;
```

The public functions `rate_limit_archlinux`, `increase_archlinux_backoff`, `reset_archlinux_backoff`, `extract_retry_after`, `is_retryable_error`, `retry_with_policy` and `health::check_health` keep their signatures. `cargo semver-checks` must report no change.

## 5. Behavior changes without compiler signal

### 5.1 Request spacing (SOL-06, jitter decision)

Who sees it: every AUR operation (search, info, comments, PKGBUILD), the archweb fallback in `index/fetch.rs`, and any downstream caller of `rate_limit_archlinux`. Pacsea sees it on every AUR request.

Pacsea's AUR traffic (from `/mnt/SSD_NVME_4TB/GitHub/pacsea/src`):

- `app/runtime/workers/details.rs:35-74`: details requests are batched over a 120 ms window and then fetched **one after another**, one `info(&[name])` each. `logic/prefetch.rs:18-57` queues up to 60 neighbors (radius 30) of the selected row after each search or selection change.
- `app/runtime/workers/search.rs:40-60`: search is debounced by 250 ms and spaced by at least 300 ms on Pacsea's side.
- Selecting an AUR package does not dispatch all requests at once: details go through the cache check and the 120 ms batching worker (`workers/details.rs:35`), PKGBUILD reload requires its panel to be visible, checks the local helper cache first (`sources/pkgbuild.rs:69`) and is debounced 100 ms (`app/runtime/tick_handler.rs:488`), and comments require their panel to be visible (`logic/selection.rs:66`). Uncached requests that do reach the network all wait on the one-permit semaphore.

**Modeled limiter throughput, not measured application latency:** uncached AUR requests, no competing traffic, an assumed (not measured) round trip `r` ≈ 150 ms, jitter J uniform over 0-500 ms (mean 250 ms).

| Scenario | 0.3.0 (stamp before sleep, jitter at base) | Fix with jitter at base | **Chosen: fix, jitter only when raised** |
| --- | --- | --- | --- |
| Sequential prefetch, cost per request | pairs: (500 + J + r)/2 ≈ 450 ms | 500 + J ≈ 750 ms | max(500, r) = 500 ms |
| 60-row prefetch burst | ≈ 27 s | ≈ 45 s (+67 %) | ≈ 30 s (+11 %) |
| Three uncached requests queued back to back: starts at | 0, ≈ 750 (≤ 1000), ≈ 900 ms | 0, ≈ 750, ≈ 1500 ms | 0, 500, 1000 ms |
| First request after ≥ 500 ms idle | 0 | 0 | 0 |

In this model, three back-to-back uncached requests start about as early as before and now at predictable times, and long prefetch bursts get slower by roughly one request in ten. This does not establish real selection latency in Pacsea; a measured application-latency check is a wave-11 follow-up. Pacsea needs no code change.

CHANGELOG (Fixed): "The shared archlinux.org rate limiter now keeps at least 500 ms between request starts. Previously the timestamp was taken before the wait, so every second queued request was sent immediately. The PKGBUILD limiter keeps its 200 ms spacing the same way, also under concurrent calls."
CHANGELOG (Changed): "Random jitter (0-500 ms) is now added only while the archlinux.org backoff is raised after a 429/503, not to every rate-limited request."

### 5.2 Server cooldown (SOL-05)

- After a 429, or a 503 with `Retry-After: N`, the next AUR operation in the process waits until N seconds (capped at 60 s, the existing `ARCHLINUX_MAX_BACKOFF_MS`) after that response, plus jitter. A 429 without a parseable header doubles the backoff: 1 s, 2 s, 4 s and so on, up to 60 s. The first 2xx resets it to 500 ms.
- Pacsea (retries disabled): visible only while the AUR throttles it. AUR requests then pause for the server's cooldown instead of hammering. The limiter's wait happens before reqwest's timeout starts, so for up to 60 s the UI shows "loading". That is intended. Wave 11 may decide whether to show a hint.
- Default clients (retries enabled): a retried AUR 429 with `Retry-After: 3` now waits ≥ 3 s (from the response) instead of about 1 s. The retry count is unchanged.
- Timeouts, connection errors and 5xx other than 503-with-header no longer affect the shared backoff. In 0.3.0 they "reset" it, which made no difference because it was never raised.
- Downstream callers of the public `retry_with_policy` for non-AUR work: no change (same retry count and delays); the cooldown applies only inside the AUR helpers' private wrapper.

CHANGELOG (Fixed): "AUR operations now honor `Retry-After` (delay-seconds) on HTTP 429 and 503. The shared backoff is raised on 429 and on 503 with `Retry-After`, reset only after a successful (2xx) response, and the next request waits for the cooldown. Previously the header was discarded and the backoff was reset by any response, including the 429 itself."
CHANGELOG (Changed): "AUR operations (`search`, `info`, `comments`, `pkgbuild`) wait between retries for the larger of the retry-policy delay and the remaining server-requested cooldown. The public `retry_with_policy` is unchanged."

### 5.3 PKGBUILD timeout (SOL-16, D5)

Clients built with the default timeout wait up to 30 s for a PKGBUILD instead of 10 s. A client with a shorter timeout now gets it (it was ignored before), and one with a longer timeout is no longer cut off at 10 s. Pacsea sets 10 s and sees no change.

CHANGELOG (Fixed): "`pkgbuild()` now uses the client's configured timeout instead of a hard-coded 10 seconds. Clients with the default 30 s timeout wait up to 30 s; set `ArchClientBuilder::timeout` to keep 10 s."

### 5.4 Health check (SOL-14, SOL-15)

Not called by Pacsea (no `health_check`, `health_status` or `check_health` call found); affects other consumers and `examples/health_check.rs`.

- `HealthStatus::latency` now includes reading the body, which matches the documented "round-trip latency". A server that sends headers fast and the body after more than 2 s is reported `Degraded`, not `Healthy`.
- A body that stalls past the health timeout is reported `Timeout`, not `Degraded`.
- A body larger than 64 KiB is reported `Degraded` without being buffered.

CHANGELOG (Fixed): "Health checks read at most 64 KiB of the response body, include the body in the reported latency, and report a body that stalls past the timeout as `Timeout` instead of `Degraded`."

## 6. Implementation steps

Each step is one commit. All new items get What/Inputs/Output/Details rustdoc, cyclomatic and data-flow complexity < 25, no `unwrap`/`expect` outside tests. Do not use `#[allow]` to silence the pedantic/nursery lints; restructure instead.

### Step 1: test helpers for the global limiter (`src/client.rs`)

Add, under `#[cfg(all(test, feature = "aur"))]`:

- `pub(crate) fn reset_archlinux_limiter_for_tests()`: sets `current_backoff_ms = ARCHLINUX_BASE_DELAY_MS`, `consecutive_failures = 0`, and `last_request = Instant::now().checked_sub(Duration::from_secs(3600)).unwrap_or_else(Instant::now)`, so the next admission is immediate. Recover a poisoned mutex with `into_inner()`, as the existing functions do.
- `pub(crate) fn archlinux_limiter_snapshot() -> (u64, u32)`.
- A test-only RAII guard `struct LimiterReset;` whose `new()` and `Drop` both call the reset, so a panicking test cannot leave a 60 s cooldown behind for later tests. Put it in `client.rs` as `pub(crate)` under `cfg(test)` so the `aur/*` test modules can use it.

This commit comes first so the failing-first tests in §7 compile against the unfixed code.

### Step 2: response-driven backoff (SOL-05, `src/client.rs`)

1. Add `BackoffUpdate` and the pure `backoff_update_for(status, retry_after_seconds)`:
   - `status.is_success()` → `Reset`
   - `StatusCode::TOO_MANY_REQUESTS` → `Increase(retry_after_seconds)`
   - `StatusCode::SERVICE_UNAVAILABLE` with `Some(s)` → `Increase(Some(s))`
   - anything else → `Keep`
2. Add `pub(crate) fn record_archlinux_response(status, retry_after_seconds)`. `Reset` → `reset_archlinux_backoff()`. `Increase(ra)` → when `ra` is `None` and the stored `current_backoff_ms < ARCHLINUX_BASE_DELAY_MS`, first lift it to `ARCHLINUX_BASE_DELAY_MS` under the lock (so doubling recovers from a stored 0); then `increase_archlinux_backoff(ra)`, then lock and set `last_request = Instant::now()` (the cooldown counts from the response). `Keep` → nothing, plus a `debug!` with the status.
3. Add `pub(crate) fn note_archlinux_request_start()`: lock and set `last_request = Instant::now()`. Callers hold the permit, so this is exact. It makes the spacing after a retried attempt count from that attempt, not from the first admission.
4. Add `fn remaining_archlinux_cooldown(now: Instant) -> Duration`: when `consecutive_failures > 0`, `max(current_backoff_ms, ARCHLINUX_BASE_DELAY_MS)` minus `now.saturating_duration_since(last_request)`, saturating at zero; otherwise zero. It is based on the response anchor, so a cooldown that has already elapsed yields zero even while the failure counter is still raised.
5. Do not change the public `increase_archlinux_backoff` or `reset_archlinux_backoff` (wave 1 already made `increase` saturating).

### Step 3: wire the four request helpers (SOL-05)

In each of `perform_search_request` (`aur/search.rs:169-194`), `perform_info_request` (`aur/info.rs:126-150`), `perform_comments_request` (`aur/comments.rs:131-165`) and `perform_pkgbuild_request` (`aur/pkgbuild.rs:154-179`):

1. Call `note_archlinux_request_start()` right before `client.get(url)…send()`.
2. In the `Ok(resp)` arm of `send()`, **remove** `reset_archlinux_backoff();`.
3. Replace `let _retry_after = extract_retry_after(&response);` with:
   ```rust
   let retry_after = extract_retry_after(&response);
   record_archlinux_response(response.status(), retry_after);
   ```
   placed before `error_for_status()`, which consumes the response. Remove the stale comments ("If we have retry_after, we could use it…", "For now, the retry logic will handle exponential backoff").
4. Update the `use crate::client::{…}` lists: drop `reset_archlinux_backoff`, add `record_archlinux_response, note_archlinux_request_start`.
5. Leave everything below `error_for_status()` alone; wave 3 (SOL-12) owns the envelope parsing there.

A 2xx whose body later fails to read or parse still counts as a reset: the server answered without throttling.

### Step 4: admission spacing and jitter (SOL-06, `src/client.rs:82-125`)

1. Add the pure `pub(crate) fn admission_delay(elapsed, interval_ms, jitter_ms) -> Duration`: if `elapsed < Duration::from_millis(interval_ms)`, return `(interval - elapsed).saturating_add(Duration::from_millis(jitter_ms))`; otherwise `Duration::ZERO`. At `elapsed == interval` no delay, the same boundary as today's `elapsed < min_delay`.
2. Add `const fn admission_jitter_max_ms(consecutive_failures: u32) -> u64`: `0` when 0, else `JITTER_MAX_MS`.
3. Rewrite the body of `rate_limit_archlinux` after the semaphore acquire:
   - Lock. Read `elapsed`, `current_backoff_ms` and `consecutive_failures`. Draw `jitter_ms = rand::rng().random_range(0..=admission_jitter_max_ms(failures))`. Compute `delay = admission_delay(elapsed, backoff.max(ARCHLINUX_BASE_DELAY_MS), jitter_ms)` (500 ms floor, W06-R1-2). Do **not** touch `last_request`. Drop the guard (never hold the std mutex across `.await`).
   - If `delay` is non-zero: keep the existing `debug!` fields and `sleep(delay)`. Drop the `#[allow(clippy::cast_possible_truncation)]` cast and use `u64::try_from(delay.as_millis()).unwrap_or(u64::MAX)`.
   - Lock again and set `last_request = Instant::now()`. Return the permit.
   - The permit serializes callers, so the two-lock sequence cannot race with another admission. `record_archlinux_response` and `note_archlinux_request_start` run only while a permit is held.
4. Rustdoc of `rate_limit_archlinux`: replace "Adds random jitter (0-500ms)…" with "Adds random jitter (0-500 ms) only while the backoff is raised after a 429/503; at the base delay requests are spaced exactly 500 ms apart (start to start)". Also say that the admission time is recorded after the wait.

### Step 5: AUR retries honor the cooldown (SOL-05; public `retry_with_policy` unchanged)

**5a. Preparation commit (behavior-preserving, W06-R2-1).** Add the private `retry_archlinux_with_policy` with its final signature, delegating directly to the public `retry_with_policy`, and switch the four AUR helpers to it. Run `sol05_retry_after_is_honored` and `aur_retry_waits_remaining_cooldown_each_attempt` and record their assertion failures. Then 5b replaces the delegation with the steps below.

**5b. Fix.**

1. Move the body of `retry_with_policy` into a private `async fn retry_with_policy_impl<F, Fut, T>(policy, operation, context, f, cooldown: impl Fn() -> Duration)`. The public `retry_with_policy` calls it with `|| Duration::ZERO`, so its retry count, delays and errors are exactly as today (plus wave 1's arithmetic). Delete the dead `retry_after_seconds` variable (`client.rs:329`, `:410`) and its branch; it never held a value.
2. Add the pure `fn retry_sleep_ms(policy_ms: u64, cooldown: Duration) -> u64`: `policy_ms.max(u64::try_from(cooldown.as_millis()).unwrap_or(u64::MAX))`. In `retry_with_policy_impl`, after the "max retries exhausted" check, compute `policy_ms = retry_delay_ms(policy, attempt, None, jitter_ms)` (wave 1) and sleep `retry_sleep_ms(policy_ms, cooldown())`. No early exit; the retry count never depends on the cooldown.
3. Add `pub(crate) async fn retry_archlinux_with_policy(...)` = `retry_with_policy_impl(..., || remaining_archlinux_cooldown(Instant::now()))`. The four AUR helpers (`aur/search.rs:89`, `aur/info.rs:93`, `aur/comments.rs:95`, `aur/pkgbuild.rs:119`) call it instead of `retry_with_policy`. Their permit is held across retries, so this is where the cooldown must be waited.
4. If the extra parameter pushes the impl toward the complexity limit, move the network-error arm into a private `fn next_retry_delay(...) -> Option<Duration>`.
5. Rustdoc of `retry_with_policy`: remove the inaccurate "Respects Retry-After header when available from response errors" and say that server cooldowns are applied by the AUR operations themselves. Rustdoc of the private wrapper: "Waits at least the remaining archlinux.org cooldown requested by the server (delay-seconds `Retry-After` on 429/503, capped at 60 s) between attempts; same retry count as `retry_with_policy`."

### Step 6: PKGBUILD limiter and timeout (SOL-06, SOL-16, `src/aur/pkgbuild.rs`)

1. Add `fn reserve_pkgbuild_slot(last_request: &mut Option<Instant>, now: Instant) -> Duration`. `slot = match *last_request { None => now, Some(last) => last.checked_add(PKGBUILD_MIN_INTERVAL).map_or(now, |next| next.max(now)) }` (on `checked_add` overflow, which needs an `Instant` near the platform maximum, fall back to `now`), `*last_request = Some(slot)`, return `slot.saturating_duration_since(now)`. A future `last` (a reservation not yet sent) is therefore chained, not collapsed (W06-R1-1). Storing the **scheduled send time** keeps concurrent callers' reservations 200 ms apart. This is a reservation contract; it does not prove the scheduler wakes each task exactly on time. This limiter has no semaphore, so the record-after-sleep form used in step 4 would let two concurrent callers compute from the same old stamp.
2. Replace `pkgbuild.rs:72-101` with: lock (keep the existing poisoned-mutex `Parse` error), `let delay = reserve_pkgbuild_slot(&mut guard, Instant::now())`, drop the guard, `if !delay.is_zero() { debug!(…); sleep(delay).await }`. The unreachable "Invalid delay calculation" error goes away.
3. `perform_pkgbuild_request`: remove `.timeout(Duration::from_secs(10))` (`:158`) and the "Fetch with timeout" comment. Remove `Duration` from the imports if it becomes unused.
4. Rustdoc of `pkgbuild` (`:36-37`): "Applies rate limiting (at least 200 ms between PKGBUILD request starts, then the shared archlinux.org limiter)" and "Uses the client's configured timeout (default 30 seconds)".

### Step 7: health check (SOL-14, SOL-15, `src/health.rs`)

**7a. Preparation commit (behavior-preserving, before the failing tests).** Extract `check_health_at(client, url, timeout, degraded_after)` with the **old** logic unchanged: unbounded JSON read, latency taken at headers, body errors classified as today. `check_health` calls it with `HEALTH_CHECK_URL`, the default timeout and `DEGRADED_LATENCY_THRESHOLD`. The 7.5 tests are written against this seam and observed failing on assertions (not on compilation). Then 7b applies the fix below.

**7b. Fix.**

1. `check_health(client, timeout)` becomes `check_health_at(client, HEALTH_CHECK_URL, timeout.unwrap_or(DEFAULT_HEALTH_CHECK_TIMEOUT), DEGRADED_LATENCY_THRESHOLD).await`. Signature unchanged.
2. `check_health_at`:
   - `start = Instant::now()`, send with `.timeout(timeout)` (reqwest's per-request timeout covers connect through the end of the body).
   - `send()` error → `Timeout` if `e.is_timeout()`, else `Unreachable`, with latency `start.elapsed()` (unchanged).
   - Non-2xx → `Unreachable` with latency at headers (unchanged; the body is not read).
   - Otherwise `read_bounded_response_text(response, MAX_HEALTH_RESPONSE_BYTES, "AUR health check", ArchToolkitError::Network)`, then `latency = start.elapsed()`.
   - Body `Err(ArchToolkitError::Network(e))` with `e.is_timeout()` → `Timeout`. Any other body error → `Degraded`.
   - Body `Ok(text)` → `classify_health_body(&text, latency, degraded_after)`.
3. Private pure `fn classify_health_body(text: &str, latency: Duration, degraded_after: Duration) -> ServiceStatus`: invalid JSON or missing `version`/`type` → `Degraded`; else `Degraded` if `latency > degraded_after`, else `Healthy` (same `>` comparison as today).
4. Private `fn health_status(status: ServiceStatus, latency: Duration, checked_at: Instant) -> HealthStatus`, to remove the five repeated struct literals. Keep one `debug!` per outcome, without the body content.
5. Rustdoc of `check_health`: "Measures latency until the response body has been read", "Reads at most 64 KiB of body", "A timeout while reading the body = `Timeout`".

### Step 8: final pass

Run §8. Add the CHANGELOG entries (§9) and the PR file.

## 7. Tests

Every network test is hermetic:

- Use an ephemeral loopback `wiremock::MockServer` or a raw `std::net::TcpListener::bind("127.0.0.1:0")`; no fixed ports and no internet.
- Build clients with `reqwest::Client::builder().no_proxy().timeout(…)`, never `Client::new()`, which honors `*_PROXY` from the environment.
- Create a `LimiterReset` guard at the start of every test that touches the global limiter, and keep it alive to the end.
- Run with `--test-threads=1`.
- Time assertions are lower bounds only (`tokio::time::sleep` never wakes early). No elapsed-time upper bound is asserted (W06-R1-4): jitter-off is proven through the pure helper, aborts and timeouts through request counts and typed errors. Each timing test has a broad watchdog (`tokio::time::timeout(30 s)`) only to prevent hangs.
- `tokio::time::pause` is not used: the limiter uses `std::time::Instant`, and the dev `tokio` has no `test-util`. The timing decisions are tested deterministically through the pure helpers instead.

Expected values come from HTTP semantics (RFC 9110 §10.2.3 `Retry-After`, §15.6.4 503; RFC 6585 §4 429), from reqwest's documented timeout semantics, and from the documented 500 ms / 200 ms intervals, not from the new code.

"Fails on baseline" means: on `0f3a06f` plus waves 0-1 plus the step 1 helpers plus the step 7a health seam plus the step 5a retry seam (both behavior-preserving), observed as assertion failures.

### 7.1 Pure helpers (`src/client.rs` tests, feature `aur`, no I/O)

- `backoff_update_for_follows_http_semantics` (new helper): 200, 204 → `Reset`. 429 + `Some(3)` → `Increase(Some(3))`. 429 + `None` → `Increase(None)`. 503 + `Some(5)` → `Increase(Some(5))`. 503 + `None` → `Keep`. 500 + `Some(5)` → `Keep` (RFC 9110 defines `Retry-After` for 503 and 3xx, RFC 6585 for 429). 404, 400 → `Keep`.
- `admission_delay_table` (new helper), interval 500: elapsed 100 ms, jitter 0 → 400 ms. Elapsed 100 ms, jitter 200 → 600 ms. Elapsed 500 ms → 0. Elapsed 900 ms, jitter 300 → 0 (no jitter when no wait is needed, as in 0.3.0). Elapsed 0, interval `u64::MAX`, jitter `u64::MAX` → no panic.
- `admission_jitter_only_when_backoff_raised`: `admission_jitter_max_ms(0) == 0`, `admission_jitter_max_ms(1) == 500`.
- `retry_sleep_ms_table` (new helper): `(1000, 0 ms)` → 1000; `(1000, 3 s)` → 3000; `(4000, 1 s)` → 4000 (policy delay wins); `(1000, 60 s)` → 60_000 (no early exit).
- `admission_floor_after_zero_retry_after` (W06-R1-2): `admission_delay(elapsed 0, max(0, 500), 0)` → 500 ms; guard, `record_archlinux_response(429, Some(0))` then `(429, None)` → snapshot backoff ≥ 1000 (doubling recovered from 0), and a following admission waits ≥ 500 ms.
- `retry_after_http_date_is_keep`: `backoff_update_for(503, extract_retry_after(<response with "Retry-After: Wed, 21 Oct 2026 07:28:00 GMT">))` → `Keep` (pins the delay-seconds-only scope).
- `remaining_cooldown_uses_response_anchor`: with failures > 0 and `last_request` set 2 s before `now` and backoff 1000 → `Duration::ZERO`.

### 7.2 Limiter state and spacing (`src/client.rs` tests)

- `sol06_consecutive_admissions_are_spaced` (port from `repro/sol/verify-sol-tests.diff`, client.rs hunk): the guard resets the limiter. Take 4 admissions back to back, dropping each permit at once, and record `Instant::now()` after each returns. Assert every gap ≥ 500 ms. **Fails on baseline**: observed gaps `[940, 0, 887]`. No upper bound; that jitter is off at the base delay is proven by `admission_jitter_only_when_backoff_raised`. Runtime about 1.5 s.
- `record_response_raises_and_resets_backoff`: guard. `record_archlinux_response(429, Some(3))` → snapshot `(3000, 1)`. `(503, None)` → unchanged `(3000, 1)`. `(500, None)` → unchanged. `(200, None)` → `(500, 0)`. New helper, so it claims no baseline failure.
- `cooldown_applies_to_next_admission`: guard. `start = Instant::now()`. `record_archlinux_response(429, Some(1))`, then `rate_limit_archlinux().await`. Assert `start.elapsed() >= 1 s` (the RFC requires at least 1 s after the response, and the response anchor is ≥ `start`).

### 7.3 Request helpers (`aur/{search,info,comments,pkgbuild}.rs` tests, wiremock)

- `<op>_429_retry_after_raises_shared_backoff`, one per helper (`search`, `info`, `comments`, `pkgbuild`): the mock answers `429` with `Retry-After: 1`. Call `perform_<op>_request` directly; assert `Err` and snapshot `(1000, 1)`. **Fails on baseline** (snapshot `(500, 0)`, because baseline resets on any response and never increases). No sleeping.
- `search_success_after_raised_backoff_resets_it` and `info_server_error_keeps_raised_backoff` (search.rs / info.rs): guard. Call the **public** `increase_archlinux_backoff(Some(2))`, which exists on baseline. Then a 500 response through `perform_info_request` → snapshot still `(2000, 1)` (**fails on baseline**: reset to `(500, 0)`). Then a 200 `{"version":5,"type":"search","resultcount":0,"results":[]}` through `perform_search_request` → `(500, 0)` (regression).
- `comments_503_without_retry_after_keeps_backoff`: 503 with no header → snapshot unchanged `(500, 0)`.
- `sol05_retry_after_is_honored` (port, search.rs): first 429 with `Retry-After: 1` (`up_to_n_times(1)`, priority 1), then 200 with an empty search body. Policy `RetryPolicy { initial_delay_ms: 10, jitter_max_ms: 0, ..RetryPolicy::default() }`, run through `retry_archlinux_with_policy` around `perform_search_request`. Assert `Ok`, exactly 2 received requests, elapsed ≥ 1 s. **Fails on baseline** (≈ 12 ms). The verifier used `Retry-After: 3`; 1 keeps the test fast.
- `aur_retry_waits_remaining_cooldown_each_attempt` (search.rs): always 429 with `Retry-After: 1`. Policy `max_retries: 2, initial_delay_ms: 10, jitter_max_ms: 0`. Assert `Err`, exactly 3 received requests (retry count unchanged), elapsed ≥ 2 s. **Fails on baseline** (3 requests in ≈ 30 ms).
- `generic_retry_unaffected_by_aur_backoff` (client.rs, W06-R1-3): guard; `increase_archlinux_backoff(Some(3))`; a public `retry_with_policy` around an unrelated loopback wiremock operation that always returns 503 (no `Retry-After`), policy `max_retries: 3, initial_delay_ms: 10, max_delay_ms: 1000, jitter_max_ms: 0` → `Err` with exactly 4 server calls (same as 0.3.0).
- Wave 1's `sol07_retry_with_huge_initial_delay_and_tiny_cap` stays unchanged and still observes exactly 4 calls with a reset limiter.
- `pacsea_style_no_retry_waits_for_cooldown` (search.rs): retries disabled (call `perform_search_request` directly, as `search()` does when `retry_search` is false). Take `start`, get a 429 with `Retry-After: 1`, then `rate_limit_archlinux().await`. Assert `start.elapsed() >= 1 s`. **Fails on baseline**: immediate, because the guard set the last request an hour back.

### 7.4 PKGBUILD (`src/aur/pkgbuild.rs` tests)

- `sol16_client_timeout_applies_to_pkgbuild` (port): client `.no_proxy().timeout(100 ms)`, mock 200 `pkgname=x` with `set_delay(600 ms)`. `perform_pkgbuild_request` → `Err(ArchToolkitError::PkgbuildFailed { source, .. })` with `source.is_timeout()` (no elapsed upper bound). **Fails on baseline** (`Ok` after about 600 ms). Expected per reqwest `ClientBuilder::timeout` and D5.
- `pkgbuild_within_client_timeout_succeeds` (regression; a real ">10 s" test would be too slow): timeout 2 s, delay 50 ms → `Ok("pkgname=x")`.
- `reserve_pkgbuild_slot_spaces_requests` (new helper; fixed `now` built from one `Instant`): `None` → delay 0, stored `now`. Stored `now - 50 ms`, then three reservations at the same `now` → delays 150, 350 and 550 ms, stored `now + 550 ms` (the 0.3.0-plan formula gives 150, 200, 200). Stored `now - 1 s` → delay 0, stored `now`.

### 7.5 Health (`src/health.rs` tests)

Raw-TCP helper `fn one_shot_server(head_delay: Duration, body_delay: Duration, head: String, body: Vec<u8>) -> String` (port of the verifier's `slow_body_server`, `repro/sol/verify-sol-tests.diff` health hunk): bind `127.0.0.1:0`, accept once on a `std::thread`, read the request, write the head, sleep, write the body, ignore write errors. Clients are built with `.no_proxy()`. Valid body: `{"version":5,"type":"multiinfo","resultcount":0,"results":[]}`.

- `sol14_health_body_is_bounded` (port, smaller): wiremock 200 with a 128 KiB JSON string (`{"version":5,"type":"x","pad":"aaa…"}`) → `Degraded`. Plus `health_streamed_body_over_cap_is_degraded`: the raw server sends `Transfer-Encoding: chunked` with 70 KiB in 8 KiB chunks and no `Content-Length` → `Degraded`. **Both fail on baseline** (`Healthy`).
- `sol15_slow_body_is_degraded_with_full_latency` (port, faster): headers at once, body after 400 ms; `check_health_at(…, timeout 5 s, degraded_after 200 ms)` → `Degraded`, `latency >= 400 ms`. **Fails on baseline** (`Healthy`, sub-ms latency).
- `sol15_body_timeout_is_timeout` (port): the raw server sends headers at once and then blocks on a `std::sync::mpsc` release signal before writing the body. `check_health_at(…, timeout 300 ms, …)` → `Timeout` with `latency >= 300 ms`; only after it has returned does the test send the release signal and join the server thread. No sleep race, no upper bound. **Fails on baseline** (`Degraded`).
- Regressions: a fast valid body → `Healthy`, `latency.is_some()`. A wiremock 503 → `Unreachable`. 200 with `{"foo":1}` → `Degraded`. 200 with `not json` → `Degraded`. An unused port (bind `127.0.0.1:0`, read the address, drop the listener) → `Unreachable`. A `classify_health_body` table covering the same cases.

The existing `test_health_check_integration` / `test_health_status_integration` (`client.rs:1405-1435`) contact the real AUR and accept either result; leave them unchanged. They are out of scope.

## 8. Verification

```sh
cd <worktree>
t3-build cargo fmt --all
t3-build cargo fmt --all -- --check
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo clippy --all-targets --all-features -- -D warnings
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo clippy --all-targets -- -D warnings                       # default features (aur)
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo check --no-default-features
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo check --no-default-features --features aur
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo check --no-default-features --features index             # rate_limit_archlinux consumer path
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo check --no-default-features --features aur,deps,index,install,news,sandbox   # Pacsea projection
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo test -- --test-threads=1
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo test --all-features -- --test-threads=1
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build env RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo semver-checks check-release --release-type minor --default-features
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo semver-checks check-release --release-type minor --all-features
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo semver-checks check-release --release-type minor --only-explicit-features --features aur,deps,index,install,news,sandbox
! grep -n "reset_archlinux_backoff" src/aur/*.rs        # exit 1 expected: no request helper resets on any response
! grep -n "let _retry_after" src/aur/*.rs               # exit 1 expected: dead binding gone
! grep -n "from_secs(10)" src/aur/pkgbuild.rs           # exit 1 expected: per-request timeout removed
grep -c "retry_archlinux_with_policy" src/aur/search.rs src/aur/info.rs src/aur/comments.rs src/aur/pkgbuild.rs   # each ≥ 1
```

Expected: everything clean and green. semver-checks reports no change. No dependency changes, so no MSRV run is needed (`saturating_duration_since`, `Duration::saturating_add` and `checked_add` are all far below 1.91). The new timing tests add about 6 s to the serial run.

## 9. CHANGELOG and PR file

Add under the 0.4.0 section of `CHANGELOG.md` (`## [Unreleased]` until the release is cut, per wave 0):

### Fixed

- AUR operations now honor `Retry-After` (delay-seconds) on HTTP 429 and 503. The shared archlinux.org backoff is raised on 429 (doubling when no header is sent) and on 503 with `Retry-After`. It is reset only after a successful (2xx) response, and the next request waits out the cooldown, counted from the throttling response. Previously the header was discarded and any response, including the 429 itself, reset the backoff.
- The shared archlinux.org rate limiter now keeps at least 500 ms between request starts. Previously the timestamp was taken before the wait, so every second queued request was sent immediately. The PKGBUILD limiter keeps its 200 ms spacing the same way, also under concurrent calls.
- `pkgbuild()` now uses the client's configured timeout instead of a hard-coded 10 seconds. Clients with the default 30 s timeout wait up to 30 s; call `ArchClientBuilder::timeout(Duration::from_secs(10))` to keep the old limit.
- Health checks read at most 64 KiB of the response body, include the body in the reported latency, and report a body that stalls past the timeout as `Timeout` instead of `Degraded`.

### Changed

- Random jitter (0-500 ms) is now added only while the archlinux.org backoff is raised, not to every rate-limited request. Bursts of AUR requests are spaced exactly 500 ms apart.
- AUR operations wait between retries for the larger of the policy delay and the remaining server-requested cooldown; the public `retry_with_policy` is unchanged. Timeouts, connection errors and 5xx other than 503 with `Retry-After` no longer change the shared backoff.

No Deprecated, Added or Security entries. No migration hints are needed (no API change).

PR file: create `dev/PR/PR_wave06-http-ratelimit-health.md` from `.github/PULL_REQUEST_TEMPLATE.md`.

- Summary: the five findings in one paragraph each, written in user terms.
- Type of change: bug fix.
- How to test: the §8 commands.
- Notes for reviewers: the decision table from §3 and the latency table from §5.1.
- Breaking changes: "None (semver-checks clean); behavior changes listed in CHANGELOG".

Keep it in sync with the branch as the AGENTS.md PR-file rules require.

## 10. Cross-wave dependencies and file ownership

Files edited: `src/client.rs`, `src/aur/search.rs`, `src/aur/info.rs`, `src/aur/comments.rs`, `src/aur/pkgbuild.rs`, `src/health.rs`, `CHANGELOG.md`, `dev/PR/PR_wave06-http-ratelimit-health.md`.

| Wave | Overlap | Order / contract |
| --- | --- | --- |
| 0 | CHANGELOG skeleton, green clippy and semver gates | **Required before.** |
| 1 (SOL-07) | `client.rs` `increase_archlinux_backoff` and `retry_with_policy` | **Required before.** This wave calls wave 1's private `retry_delay_ms(policy, attempt, retry_after_seconds, jitter_ms)` with `retry_after_seconds = None`, relies on its saturating `increase_archlinux_backoff`, and removes the dead `retry_after_seconds` local that wave 1 keeps. If wave 1 named the helper differently, adapt the call; do not redo its arithmetic. |
| 3 (SOL-12) | `perform_search_request`, `perform_info_request` | Different hunks: wave 3 edits the `results` parsing below `error_for_status()`, this wave edits the lines above it. Either order; expect a nearby-hunk merge. A 200 with an RPC error envelope is a 2xx and resets the backoff in both orders. |
| 5 (SON-12/SON-V-02) | `index/fetch.rs` uses `rate_limit_archlinux`; the findings also cite `health.rs:72` | **Wave 6 owns `src/health.rs`.** SOL-14 here bounds the health body, so wave 5 must not edit `health.rs`. Wave 5's archweb pages get the SOL-06 spacing automatically. Wave 6 provides `pub(crate) record_archlinux_response(status, retry_after)`. Wave 5 may call it for archweb responses only if it merges after wave 6; the default is not to, and it is not required for D7. |
| 7 (SOL-17) | `client.rs:833-837` (`CacheInvalidator::package`) | Separate hunk far from the limiter. Either order. |
| 9 (SON-17, SOL-20) | `client.rs` builder / env area | Separate hunks; either order. |
| 11 (Pacsea) | Behavior only (§5.1-5.3) | No Pacsea code change required. Pacsea's 10 s timeout makes SOL-16 a no-op there. Wave 11 should sanity-check a 60-row prefetch and may add a "rate limited, waiting" hint. |

Do not run this wave as a concurrent writer with waves 1, 3, 7 or 9 on the same checkout.

## 11. Risks and rollback

- **A long cooldown makes the AUR side of the app look hung** (up to 60 s after a 429 with a large `Retry-After`). This is the intended server-friendly behavior. The 60 s cap is the existing constant. Mitigation: the `warn!` in `increase_archlinux_backoff` already logs it, and wave 11 can surface it.
- **Global state leaking between tests** (a raised backoff turns later tests into 60 s waits). Mitigation: the `LimiterReset` guard resets on creation and on drop, including on panic. Tests run serially.
- **Timing tests flake on a loaded host.** Only lower bounds are asserted; upper limits are proven by request counts, typed errors and pure helpers, and watchdogs only prevent hangs.
- **An AUR operation holds the global permit while waiting a cooldown** (up to 60 s per attempt). Other AUR operations would have to wait out the same cooldown anyway; the retry count is unchanged and the public `retry_with_policy` is unaffected.
- **Missed reset path:** a 2xx whose body fails the size cap still resets. That is correct, since the server was not throttling.
- **Rollback:** steps 2-7 are separate commits. Revert step 7 (health) or step 6 (PKGBUILD) on their own. Steps 3 and 5 depend on step 2; revert 5 → 3 → 2 together. Step 4 is independent. No stored data or format changes.

## 12. Acceptance criteria

- [ ] The step 5a and 7a preparation commits precede the fixes, and the PR file records the assertion failures of the retry and health tests on that baseline.
- [ ] No `reset_archlinux_backoff()` call remains in the `Ok(send)` arms of the four `perform_*_request` helpers. Each helper calls `record_archlinux_response(status, extract_retry_after(..))` before `error_for_status()`, and `note_archlinux_request_start()` before `send()`.
- [ ] `backoff_update_for` matches the §3 table, pinned by `backoff_update_for_follows_http_semantics`.
- [ ] `rate_limit_archlinux` sets `last_request` after the sleep and draws jitter only when `consecutive_failures > 0`. `sol06_consecutive_admissions_are_spaced` passes.
- [ ] `retry_with_policy` has no dead `retry_after_seconds`. `sol05_retry_after_is_honored`, `aur_retry_waits_remaining_cooldown_each_attempt` and `generic_retry_unaffected_by_aur_backoff` pass.
- [ ] `pacsea_style_no_retry_waits_for_cooldown` and all four `<op>_429_retry_after_raises_shared_backoff` pass.
- [ ] `perform_pkgbuild_request` sets no per-request timeout. `sol16_client_timeout_applies_to_pkgbuild` passes. The PKGBUILD limiter uses `reserve_pkgbuild_slot`.
- [ ] `check_health` delegates to `check_health_at`. The body is read through `read_bounded_response_text` with 64 KiB. The four SOL-14/15 tests and the health regressions pass.
- [ ] Each test marked "fails on baseline" was run on the baseline (with step 1 applied) and its failure output is recorded in the PR file.
- [ ] Every test touching the limiter holds a `LimiterReset` guard. No test uses a fixed port, the internet, or `Client::new()`.
- [ ] §8 is all green, and semver-checks reports no change in all three feature sets.
- [ ] CHANGELOG has the §9 entries. `dev/PR/PR_wave06-http-ratelimit-health.md` exists.
- [ ] New items have What/Inputs/Output/Details rustdoc. The updated rustdoc of `rate_limit_archlinux`, `retry_with_policy`, `pkgbuild` and `check_health` matches the new behavior.

## 13. Branch

`wave06/http-ratelimit-health`, merged into `release/0.4.0`.

## Discovered while planning

- **Pacsea duplicates the PKGBUILD limiter with the same stamp-before-sleep pattern** (`pacsea/src/sources/pkgbuild.rs`, around lines 80-110: `*last_request = Some(Instant::now())` before `tokio::time::sleep(delay)`). This is Pacsea code, outside this crate. For AUR PKGBUILDs it is now redundant with the toolkit's limiters. Hand it to wave 11 as an optional cleanup; it is not a toolkit defect.
- **AUR and archweb (`archlinux.org/packages/search/json`) share one limiter and one backoff** (`index/fetch.rs:439`). A 429 from aur.archlinux.org would slow the archweb fallback and the other way round, once wave 5 reports statuses. This is acceptable because both are Arch infrastructure, and it is unchanged by this wave. Noted for wave 5.
