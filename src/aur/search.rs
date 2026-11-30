//! AUR search functionality.

use crate::aur::utils::{percent_encode, rpc_results, s};
use crate::aur::validation::validate_search_query;
use crate::cache::cache_key_search;
use crate::client::{
    ArchClient, extract_retry_after, is_archlinux_url, note_archlinux_request_start,
    rate_limit_archlinux, record_archlinux_response, retry_archlinux_with_policy,
};
use crate::error::{ArchToolkitError, Result};
use crate::types::AurPackage;
use std::num::NonZeroUsize;

use reqwest::Client;
use serde_json::Value;
use tracing::{debug, warn};

/// Maximum bytes accepted from one AUR RPC search response.
const MAX_AUR_SEARCH_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// What: Search for packages in the AUR by name.
///
/// Inputs:
/// - `client`: `ArchClient` to use for requests.
/// - `query`: Search query string.
///
/// Output:
/// - `Result<Vec<AurPackage>>` containing search results, or an error.
///
/// Details:
/// - Uses AUR RPC v5 search endpoint.
/// - Returns every package row supplied by the single AUR RPC response; it
///   neither assumes an upstream result cap nor requests unsupported pagination.
/// - Use [`search_with_limit`] for an explicit caller-selected client-side cap.
/// - Percent-encodes the query string for URL safety.
/// - Applies rate limiting for archlinux.org requests.
/// - Returns empty vector if no results found (not an error).
/// - Uses retry policy if enabled for search operations.
/// - Checks cache before making network request if caching is enabled.
///
/// # Errors
/// - Returns `Err(ArchToolkitError::Network)` if the HTTP request fails
/// - Returns `Err(ArchToolkitError::InvalidInput)` if the URL is not from archlinux.org
/// - Returns `Err(ArchToolkitError::EmptyInput)` if query is empty and strict mode is enabled
/// - Returns `Err(ArchToolkitError::InputTooLong)` if query exceeds maximum length
/// - Returns `ArchToolkitError::Parse` when the AUR RPC answers with an error envelope (for
///   example `Too many package results.`) or a body without a `results` array.
pub async fn search(client: &ArchClient, query: &str) -> Result<Vec<AurPackage>> {
    // Validate input
    let validation_config = client.validation_config();
    let trimmed_query = validate_search_query(query, Some(validation_config))?;

    // In lenient mode, empty queries return empty results
    if trimmed_query.is_empty() {
        return Ok(Vec::new());
    }

    // Check cache if enabled
    if let Some(cache_config) = client.cache_config()
        && cache_config.enable_search
        && let Some(cache) = client.cache()
    {
        let cache_key = cache_key_search(trimmed_query);
        if let Some(cached) = cache.get::<Vec<AurPackage>>(&cache_key) {
            debug!(query = trimmed_query, "cache hit for search");
            return Ok(cached);
        }
    }

    let encoded_query = percent_encode(trimmed_query);
    let url = format!("https://aur.archlinux.org/rpc/v5/search?by=name&arg={encoded_query}");

    debug!(query = trimmed_query, url = %url, "searching AUR");

    // Apply rate limiting for archlinux.org
    let permit = if is_archlinux_url(&url) {
        rate_limit_archlinux().await
    } else {
        // For non-archlinux.org URLs, we don't need rate limiting
        // This shouldn't happen for AUR search, but handle gracefully
        return Err(ArchToolkitError::InvalidInput(format!(
            "Unexpected URL domain: {url}"
        )));
    };

    let retry_policy = client.retry_policy();
    let http_client = client.http_client();

    // Wrap the request in retry logic if enabled
    let result = if retry_policy.enabled && retry_policy.retry_search {
        retry_archlinux_with_policy(retry_policy, "search", trimmed_query, || async {
            perform_search_request(http_client, &url, trimmed_query).await
        })
        .await
    } else {
        perform_search_request(http_client, &url, trimmed_query).await
    }?;
    // The permit only serializes HTTP requests; release it before parsing and cache I/O.
    drop(permit);

    // Store in cache if enabled
    if let Some(cache_config) = client.cache_config()
        && cache_config.enable_search
        && let Some(cache) = client.cache()
    {
        let cache_key = cache_key_search(trimmed_query);
        let _ = cache.set(&cache_key, &result, cache_config.search_ttl);
    }

    Ok(result)
}

/// What: Search AUR packages with an explicit client-side result limit.
///
/// Inputs:
/// - `client`: `ArchClient` used for the normal AUR RPC request.
/// - `query`: Search query string.
/// - `maximum_results`: Non-zero maximum number of rows returned to the caller.
///
/// Output:
/// - AUR search rows in RPC order, truncated to `maximum_results` after fetch.
///
/// Details:
/// - Delegates to [`search`] so validation, retry, rate limiting, and caching
///   are identical to an uncapped request.
/// - The cap is entirely local. It does not infer an upstream numeric cap,
///   invent pagination, or make cache entries depend on a caller's limit.
///
/// # Errors
/// - Returns the same errors as [`search`].
/// - Returns `ArchToolkitError::Parse` when the AUR RPC answers with an error envelope (for
///   example `Too many package results.`) or a body without a `results` array.
pub async fn search_with_limit(
    client: &ArchClient,
    query: &str,
    maximum_results: NonZeroUsize,
) -> Result<Vec<AurPackage>> {
    let packages = search(client, query).await?;
    Ok(limit_search_results(packages, maximum_results))
}

/// What: Apply an explicit caller-selected cap to fetched search rows.
///
/// Inputs:
/// - `packages`: Complete parsed result array from one AUR RPC response.
/// - `maximum_results`: Non-zero maximum number of rows to retain.
///
/// Output:
/// - The first `maximum_results` rows in existing response order.
///
/// Details:
/// - This helper has no network or cache side effects, making the cap semantics
///   deterministic and independent from unsupported server pagination.
fn limit_search_results(
    mut packages: Vec<AurPackage>,
    maximum_results: NonZeroUsize,
) -> Vec<AurPackage> {
    packages.truncate(maximum_results.get());
    packages
}

/// What: Perform the actual search request without retry logic.
///
/// Inputs:
/// - `client`: HTTP client to use for requests.
/// - `url`: URL to request.
/// - `query`: Search query for error context.
///
/// Output:
/// - `Result<Vec<AurPackage>>` containing search results, or an error.
///
/// Details:
/// - Internal helper function that performs the HTTP request and parsing
/// - Used by both retry and non-retry code paths
async fn perform_search_request(
    client: &Client,
    url: &str,
    query: &str,
) -> Result<Vec<AurPackage>> {
    note_archlinux_request_start();
    let response = match client.get(url).send().await {
        Ok(resp) => resp,
        Err(e) => {
            warn!(error = %e, query = %query, "AUR search request failed");
            return Err(ArchToolkitError::search_failed(query, e));
        }
    };

    // error_for_status() consumes the response, so read Retry-After first.
    let retry_after = extract_retry_after(&response);
    record_archlinux_response(response.status(), retry_after);

    let response = match response.error_for_status() {
        Ok(resp) => resp,
        Err(e) => {
            warn!(error = %e, query = %query, "AUR search returned non-success status");
            return Err(ArchToolkitError::search_failed(query, e));
        }
    };

    let json = read_bounded_search_json(response, query).await?;

    let results = rpc_results(&json, "AUR search", &format!("query '{query}'"))?;
    let mut packages = Vec::new();

    for pkg in results {
        let name = s(pkg, "Name");
        if name.is_empty() {
            continue;
        }

        let version = s(pkg, "Version");
        let description = s(pkg, "Description");
        let popularity = pkg.get("Popularity").and_then(Value::as_f64);

        // Extract OutOfDate timestamp (i64 or null)
        let out_of_date = pkg
            .get("OutOfDate")
            .and_then(Value::as_i64)
            .and_then(|ts| u64::try_from(ts).ok())
            .filter(|&ts| ts > 0);

        // Extract Maintainer and determine if orphaned (empty or null means orphaned)
        let maintainer_str = s(pkg, "Maintainer");
        let maintainer = if maintainer_str.is_empty() {
            None
        } else {
            Some(maintainer_str)
        };
        let orphaned = maintainer.is_none();

        packages.push(AurPackage {
            name,
            version,
            description,
            popularity,
            out_of_date,
            orphaned,
            maintainer,
        });
    }

    debug!(count = packages.len(), "AUR search completed");

    Ok(packages)
}

/// What: Read and parse one bounded AUR RPC search response.
///
/// Inputs:
/// - `response`: Successful HTTP response.
/// - `query`: Search query retained for actionable parse/transport context.
///
/// Output:
/// - Parsed JSON document within [`MAX_AUR_SEARCH_RESPONSE_BYTES`].
///
/// Details:
/// - Checks both `Content-Length` and streamed chunks so omitted or inaccurate headers cannot
///   bypass the memory bound. The result array remains uncapped; only response bytes are bounded.
async fn read_bounded_search_json(mut response: reqwest::Response, query: &str) -> Result<Value> {
    if let Some(length) = response.content_length()
        && length > MAX_AUR_SEARCH_RESPONSE_BYTES as u64
    {
        return Err(ArchToolkitError::InputTooLong {
            field: "aur_search_response".to_string(),
            max_length: MAX_AUR_SEARCH_RESPONSE_BYTES,
            actual_length: usize::try_from(length).unwrap_or(usize::MAX),
        });
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| ArchToolkitError::search_failed(query, error))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_AUR_SEARCH_RESPONSE_BYTES {
            return Err(ArchToolkitError::InputTooLong {
                field: "aur_search_response".to_string(),
                max_length: MAX_AUR_SEARCH_RESPONSE_BYTES,
                actual_length: body.len().saturating_add(chunk.len()),
            });
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|error| {
        ArchToolkitError::Parse(format!(
            "failed to parse AUR search JSON for '{query}': {error}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ArchToolkitError;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn test_search_error_includes_query_context() {
        // Test that SearchFailed error includes the query
        let query = "test-package";
        let mock_error = crate::aur::utils::mock_reqwest_error();
        let error = ArchToolkitError::search_failed(query, mock_error);
        let error_msg = format!("{error}");
        assert!(
            error_msg.contains(query),
            "Error message should include query: {error_msg}"
        );
        assert!(
            error_msg.contains("AUR search failed"),
            "Error message should indicate search operation: {error_msg}"
        );
    }

    #[test]
    /// What: Verify result limits are client-selected rather than assumed upstream caps.
    ///
    /// Inputs:
    /// - Three already-parsed AUR package rows and a limit of two.
    ///
    /// Output:
    /// - The first two rows in response order.
    ///
    /// Details:
    /// - The pure helper proves result limiting neither fetches a second page nor
    ///   changes the uncapped parser behavior.
    fn search_limit_is_explicit_and_ordered() {
        let package = |name: &str| AurPackage {
            name: name.to_string(),
            version: "1.0".to_string(),
            description: String::new(),
            popularity: None,
            out_of_date: None,
            orphaned: false,
            maintainer: None,
        };
        let limited = limit_search_results(
            vec![package("first"), package("second"), package("third")],
            NonZeroUsize::new(2).expect("non-zero test limit"),
        );

        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].name, "first");
        assert_eq!(limited[1].name, "second");
    }

    #[tokio::test]
    /// What: Verify oversized AUR search responses are rejected before JSON parsing.
    ///
    /// Inputs:
    /// - A deterministic local HTTP response one byte above the 4 MiB limit.
    ///
    /// Output:
    /// - An [`ArchToolkitError::InputTooLong`] with the configured response bound.
    ///
    /// Details:
    /// - Uses wiremock only; no live AUR endpoint or external state is involved.
    /// - Directly exercises the bounded response reader used by every search request.
    async fn oversized_search_response_is_rejected() {
        let _limiter = crate::client::LimiterReset::new();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rpc/v5/search"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![
                b'x';
                MAX_AUR_SEARCH_RESPONSE_BYTES
                    + 1
            ]))
            .mount(&server)
            .await;

        let response = reqwest::Client::new()
            .get(format!("{}/rpc/v5/search", server.uri()))
            .send()
            .await
            .expect("local oversized search response");
        let error = read_bounded_search_json(response, "fixture")
            .await
            .expect_err("oversized response must fail");

        assert!(matches!(
            error,
            ArchToolkitError::InputTooLong {
                max_length: MAX_AUR_SEARCH_RESPONSE_BYTES,
                actual_length,
                ..
            } if actual_length > MAX_AUR_SEARCH_RESPONSE_BYTES
        ));
    }

    /// What: Serve one AUR RPC body on a local server and run the search request path.
    ///
    /// Inputs:
    /// - `body`: Raw response body.
    ///
    /// Output:
    /// - The result of `perform_search_request` for query `python`.
    ///
    /// Details:
    /// - Uses wiremock only; no live AUR endpoint.
    async fn search_with_body(body: &str) -> Result<Vec<AurPackage>> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rpc/v5/search"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        perform_search_request(
            &crate::client::loopback_test_client(std::time::Duration::from_secs(5)),
            &format!("{}/rpc/v5/search", server.uri()),
            "python",
        )
        .await
    }

    #[tokio::test]
    /// What: SOL-12: an error envelope with an empty `results` array is an error.
    ///
    /// Inputs:
    /// - aurweb v5 `type: "error"` body for "Too many package results.".
    ///
    /// Output:
    /// - `Err(Parse)` naming the server message and the query.
    ///
    /// Details:
    /// - 0.3.0 returned `Ok([])`, shown downstream as "no results".
    async fn search_rejects_error_envelope_with_empty_results() {
        let _limiter = crate::client::LimiterReset::new();
        let result = search_with_body(
            r#"{"version":5,"type":"error","resultcount":0,"results":[],"error":"Too many package results."}"#,
        )
        .await;
        let Err(ArchToolkitError::Parse(message)) = result else {
            panic!("expected Parse, got {result:?}");
        };
        assert!(message.contains("Too many package results."), "{message}");
        assert!(message.contains("python"), "{message}");
    }

    #[tokio::test]
    /// What: SOL-12: an error envelope without `results` is an error.
    ///
    /// Inputs:
    /// - `{"version":5,"type":"error","error":"Query arg too small."}`.
    ///
    /// Output:
    /// - `Err(Parse)` naming the server message.
    ///
    /// Details:
    /// - None.
    async fn search_rejects_error_envelope_without_results() {
        let _limiter = crate::client::LimiterReset::new();
        let result =
            search_with_body(r#"{"version":5,"type":"error","error":"Query arg too small."}"#)
                .await;
        let Err(ArchToolkitError::Parse(message)) = result else {
            panic!("expected Parse, got {result:?}");
        };
        assert!(message.contains("Query arg too small."), "{message}");
    }

    #[tokio::test]
    /// What: SOL-12: a body without a `results` array is an error.
    ///
    /// Inputs:
    /// - `{}` and a body whose `results` is a string.
    ///
    /// Output:
    /// - `Err(Parse)` mentioning an invalid AUR RPC response.
    ///
    /// Details:
    /// - None.
    async fn search_rejects_body_without_results_array() {
        let _limiter = crate::client::LimiterReset::new();
        for body in ["{}", r#"{"version":5,"type":"search","results":"oops"}"#] {
            let result = search_with_body(body).await;
            let Err(ArchToolkitError::Parse(message)) = result else {
                panic!("expected Parse for {body}, got {result:?}");
            };
            assert!(message.contains("invalid AUR RPC response"), "{message}");
        }
    }

    #[tokio::test]
    /// What: Regression: a real empty search result stays `Ok([])`.
    ///
    /// Inputs:
    /// - `{"version":5,"type":"search","resultcount":0,"results":[]}`.
    ///
    /// Output:
    /// - `Ok(vec![])`.
    ///
    /// Details:
    /// - None.
    async fn search_keeps_empty_search_result_ok() {
        let _limiter = crate::client::LimiterReset::new();
        let packages =
            search_with_body(r#"{"version":5,"type":"search","resultcount":0,"results":[]}"#)
                .await
                .expect("empty search result");
        assert_eq!(packages.len(), 0);
    }

    #[test]
    fn test_search_parses_valid_response() {
        let json = json!({
            "results": [
                {
                    "Name": "yay",
                    "Version": "12.3.4",
                    "Description": "AUR helper",
                    "Popularity": 3.0,
                    "OutOfDate": null,
                    "Maintainer": "someuser"
                },
                {
                    "Name": "paru",
                    "Version": "1.2.3",
                    "Description": "Another AUR helper",
                    "Popularity": 2.5,
                    "OutOfDate": 1_234_567_890,
                    "Maintainer": ""
                }
            ]
        });

        let results = json
            .get("results")
            .and_then(Value::as_array)
            .expect("test JSON should have results array");
        let mut packages = Vec::new();

        for pkg in results {
            let name = s(pkg, "Name");
            if name.is_empty() {
                continue;
            }

            let version = s(pkg, "Version");
            let description = s(pkg, "Description");
            let popularity = pkg.get("Popularity").and_then(Value::as_f64);

            let out_of_date = pkg
                .get("OutOfDate")
                .and_then(Value::as_i64)
                .and_then(|ts| u64::try_from(ts).ok())
                .filter(|&ts| ts > 0);

            let maintainer_str = s(pkg, "Maintainer");
            let maintainer = if maintainer_str.is_empty() {
                None
            } else {
                Some(maintainer_str)
            };
            let orphaned = maintainer.is_none();

            packages.push(AurPackage {
                name,
                version,
                description,
                popularity,
                out_of_date,
                orphaned,
                maintainer,
            });
        }

        assert_eq!(packages.len(), 2);
        assert_eq!(packages[0].name, "yay");
        assert_eq!(packages[0].version, "12.3.4");
        assert!(!packages[0].orphaned);
        assert_eq!(packages[1].name, "paru");
        assert!(packages[1].orphaned);
        assert_eq!(packages[1].out_of_date, Some(1_234_567_890));
    }

    /// Empty but valid AUR RPC search reply.
    const EMPTY_SEARCH_BODY: &str = r#"{"version":5,"type":"search","resultcount":0,"results":[]}"#;

    /// What: Start a loopback server that always answers `429` with `Retry-After: 1`.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - The running wiremock server.
    ///
    /// Details:
    /// - Hermetic: binds an ephemeral loopback port.
    async fn always_throttled_server() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    /// What: SOL-05: a 429 with `Retry-After: 1` raises the shared backoff to 1 s.
    ///
    /// Inputs:
    /// - Loopback 429 with `Retry-After: 1` for `perform_search_request`.
    ///
    /// Output:
    /// - `Err`, limiter snapshot `(1000, 1)`.
    ///
    /// Details:
    /// - RFC 6585 §4 / RFC 9110 §10.2.3. 0.3.0 reset the backoff on any response.
    async fn search_429_retry_after_raises_shared_backoff() {
        let _limiter = crate::client::LimiterReset::new();
        let server = always_throttled_server().await;
        let client = crate::client::loopback_test_client(std::time::Duration::from_secs(5));
        let result = perform_search_request(&client, &server.uri(), "python").await;
        assert!(result.is_err());
        assert_eq!(crate::client::archlinux_limiter_snapshot(), (1000, 1));
    }

    #[tokio::test]
    /// What: A 2xx response resets a raised shared backoff.
    ///
    /// Inputs:
    /// - Public `increase_archlinux_backoff(Some(2))`, then a loopback 200 empty search.
    ///
    /// Output:
    /// - `Ok(empty)`, limiter snapshot `(500, 0)`.
    ///
    /// Details:
    /// - Regression: the reset after success must survive the SOL-05 change.
    async fn search_success_after_raised_backoff_resets_it() {
        let _limiter = crate::client::LimiterReset::new();
        crate::client::increase_archlinux_backoff(Some(2));
        assert_eq!(crate::client::archlinux_limiter_snapshot(), (2000, 1));
        let packages = search_with_body(EMPTY_SEARCH_BODY)
            .await
            .expect("empty search");
        assert_eq!(packages.len(), 0);
        assert_eq!(crate::client::archlinux_limiter_snapshot(), (500, 0));
    }

    #[tokio::test]
    /// What: SOL-05: the AUR retry path waits the server-requested cooldown.
    ///
    /// Inputs:
    /// - First reply 429 with `Retry-After: 1`, then 200; policy with a 10 ms delay
    ///   and no jitter, run through `retry_archlinux_with_policy`.
    ///
    /// Output:
    /// - `Ok`, exactly two requests, elapsed at least 1 s.
    ///
    /// Details:
    /// - 0.3.0 retried after about 12 ms. Lower bound only.
    async fn sol05_retry_after_is_honored() {
        let _limiter = crate::client::LimiterReset::new();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(EMPTY_SEARCH_BODY))
            .with_priority(2)
            .mount(&server)
            .await;
        let client = crate::client::loopback_test_client(std::time::Duration::from_secs(5));
        let policy = crate::client::RetryPolicy {
            initial_delay_ms: 10,
            jitter_max_ms: 0,
            ..crate::client::RetryPolicy::default()
        };
        let url = server.uri();
        let start = std::time::Instant::now();
        let run = crate::client::retry_archlinux_with_policy(&policy, "search", "python", || {
            perform_search_request(&client, &url, "python")
        });
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), run)
            .await
            .expect("watchdog");
        let elapsed = start.elapsed();
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            server.received_requests().await.unwrap_or_default().len(),
            2
        );
        assert!(elapsed >= std::time::Duration::from_secs(1), "{elapsed:?}");
    }

    #[tokio::test]
    /// What: Every AUR retry waits the remaining cooldown; the retry count is unchanged.
    ///
    /// Inputs:
    /// - Always 429 with `Retry-After: 1`; policy `max_retries: 2`, 10 ms delay, no jitter.
    ///
    /// Output:
    /// - `Err`, exactly three requests, elapsed at least 2 s.
    ///
    /// Details:
    /// - 0.3.0 sent all three requests within about 30 ms.
    async fn aur_retry_waits_remaining_cooldown_each_attempt() {
        let _limiter = crate::client::LimiterReset::new();
        let server = always_throttled_server().await;
        let client = crate::client::loopback_test_client(std::time::Duration::from_secs(5));
        let policy = crate::client::RetryPolicy {
            max_retries: 2,
            initial_delay_ms: 10,
            jitter_max_ms: 0,
            ..crate::client::RetryPolicy::default()
        };
        let url = server.uri();
        let start = std::time::Instant::now();
        let run = crate::client::retry_archlinux_with_policy(&policy, "search", "python", || {
            perform_search_request(&client, &url, "python")
        });
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), run)
            .await
            .expect("watchdog");
        let elapsed = start.elapsed();
        assert!(result.is_err());
        assert_eq!(
            server.received_requests().await.unwrap_or_default().len(),
            3
        );
        assert!(elapsed >= std::time::Duration::from_secs(2), "{elapsed:?}");
    }

    #[tokio::test]
    /// What: With retries disabled (Pacsea), the next admission waits for the cooldown.
    ///
    /// Inputs:
    /// - A 429 with `Retry-After: 1` through `perform_search_request`, then
    ///   `rate_limit_archlinux()`.
    ///
    /// Output:
    /// - At least 1 s between the start of the request and the admission.
    ///
    /// Details:
    /// - 0.3.0 admitted immediately, because the guard placed the last request an hour back.
    async fn pacsea_style_no_retry_waits_for_cooldown() {
        let _limiter = crate::client::LimiterReset::new();
        let server = always_throttled_server().await;
        let client = crate::client::loopback_test_client(std::time::Duration::from_secs(5));
        let start = std::time::Instant::now();
        let result = perform_search_request(&client, &server.uri(), "python").await;
        assert!(result.is_err());
        let permit = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            crate::client::rate_limit_archlinux(),
        )
        .await
        .expect("watchdog");
        let elapsed = start.elapsed();
        drop(permit);
        assert!(elapsed >= std::time::Duration::from_secs(1), "{elapsed:?}");
    }
}
