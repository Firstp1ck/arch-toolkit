//! AUR package info/details functionality.

use crate::aur::utils::{arrs, rpc_results, s, u64_of};
use crate::aur::validation::validate_package_names;
use crate::cache::cache_key_info;
use crate::client::{
    ArchClient, extract_retry_after, is_archlinux_url, note_archlinux_request_start,
    rate_limit_archlinux, record_archlinux_response, retry_archlinux_with_policy,
};
use crate::error::{ArchToolkitError, Result};
use crate::types::AurPackageDetails;
use reqwest::Client;
use serde_json::Value;
use tracing::{debug, warn};

/// Maximum accepted AUR info response body size in bytes.
const MAX_AUR_INFO_RESPONSE_BYTES: usize = 10 * 1024 * 1024;

/// What: Fetch detailed information for one or more AUR packages.
///
/// Inputs:
/// - `client`: `ArchClient` to use for requests.
/// - `names`: Slice of package names to fetch info for.
///
/// Output:
/// - `Result<Vec<AurPackageDetails>>` containing package details, or an error.
///
/// Details:
/// - Uses AUR RPC v5 info endpoint.
/// - Fetches info for all packages in a single request (more efficient).
/// - Returns empty vector if no packages found (not an error).
/// - Applies rate limiting for archlinux.org requests.
/// - Uses retry policy if enabled for info operations.
/// - Checks cache before making network request if caching is enabled.
///
/// # Errors
/// - Returns `Err(ArchToolkitError::Network)` if the HTTP request fails
/// - Returns `Err(ArchToolkitError::InvalidInput)` if the URL is not from archlinux.org
/// - Returns `Err(ArchToolkitError::EmptyInput)` if names slice is empty and strict mode is enabled
/// - Returns `Err(ArchToolkitError::InvalidPackageName)` if any package name is invalid
/// - Returns `Err(ArchToolkitError::InputTooLong)` if any package name exceeds maximum length
/// - Returns `ArchToolkitError::Parse` when the AUR RPC answers with an error envelope (for
///   example `Too many package results.`) or a body without a `results` array.
pub async fn info(client: &ArchClient, names: &[&str]) -> Result<Vec<AurPackageDetails>> {
    // Validate input
    let validation_config = client.validation_config();
    validate_package_names(names, Some(validation_config))?;

    // In lenient mode, empty slice returns empty results
    if names.is_empty() {
        return Ok(Vec::new());
    }

    // Check cache if enabled
    if let Some(cache_config) = client.cache_config()
        && cache_config.enable_info
        && let Some(cache) = client.cache()
    {
        let cache_key = cache_key_info(names);
        if let Some(cached) = cache.get::<Vec<AurPackageDetails>>(&cache_key) {
            debug!(names = ?names, "cache hit for info");
            return Ok(cached);
        }
    }

    // Build URL with multiple arg parameters using array notation
    // AUR RPC v5 requires arg[]=name1&arg[]=name2 format for multiple packages.
    // Names must be percent-encoded: a raw `+` (valid in package names) would
    // otherwise be decoded as a space by the server.
    let mut url = String::from("https://aur.archlinux.org/rpc/v5/info?");
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            url.push('&');
        }
        url.push_str("arg[]=");
        url.push_str(&crate::aur::utils::percent_encode(name));
    }

    debug!(names = ?names, url = %url, "fetching AUR package info");

    // Apply rate limiting for archlinux.org
    let permit = if is_archlinux_url(&url) {
        rate_limit_archlinux().await
    } else {
        return Err(ArchToolkitError::InvalidInput(format!(
            "Unexpected URL domain: {url}"
        )));
    };

    let retry_policy = client.retry_policy();
    let http_client = client.http_client();

    // Wrap the request in retry logic if enabled
    let result = if retry_policy.enabled && retry_policy.retry_info {
        retry_archlinux_with_policy(retry_policy, "info", &names.join(", "), || async {
            perform_info_request(http_client, &url, names).await
        })
        .await
    } else {
        perform_info_request(http_client, &url, names).await
    }?;
    // The permit only serializes HTTP requests; release it before parsing and cache I/O.
    drop(permit);

    // Store in cache if enabled
    if let Some(cache_config) = client.cache_config()
        && cache_config.enable_info
        && let Some(cache) = client.cache()
    {
        let cache_key = cache_key_info(names);
        let _ = cache.set(&cache_key, &result, cache_config.info_ttl);
    }

    Ok(result)
}

/// What: Perform the actual info request without retry logic.
///
/// Inputs:
/// - `client`: HTTP client to use for requests.
/// - `url`: URL to request.
/// - `package_names`: Package names retained in every operation error.
///
/// Output:
/// - `Result<Vec<AurPackageDetails>>` containing package details, or an error.
///
/// Details:
/// - Internal helper function that performs the HTTP request and parsing
/// - Used by both retry and non-retry code paths
async fn perform_info_request(
    client: &Client,
    url: &str,
    package_names: &[&str],
) -> Result<Vec<AurPackageDetails>> {
    note_archlinux_request_start();
    let response = match client.get(url).send().await {
        Ok(resp) => resp,
        Err(e) => {
            warn!(error = %e, packages = ?package_names, "AUR info request failed");
            return Err(ArchToolkitError::info_failed(package_names, e));
        }
    };

    // error_for_status() consumes the response, so read Retry-After first.
    let retry_after = extract_retry_after(&response);
    record_archlinux_response(response.status(), retry_after);

    let response = match response.error_for_status() {
        Ok(resp) => resp,
        Err(e) => {
            warn!(error = %e, packages = ?package_names, "AUR info returned non-success status");
            return Err(ArchToolkitError::info_failed(package_names, e));
        }
    };

    let resource_label = format!("AUR info for packages [{}]", package_names.join(", "));
    let text = crate::http::read_bounded_response_text(
        response,
        MAX_AUR_INFO_RESPONSE_BYTES,
        &resource_label,
        |error| ArchToolkitError::info_failed(package_names, error),
    )
    .await?;
    let json: Value = serde_json::from_str(&text).map_err(|error| {
        ArchToolkitError::Parse(format!("failed to parse {resource_label} JSON: {error}"))
    })?;

    let results = rpc_results(
        &json,
        "AUR info",
        &format!("packages [{}]", package_names.join(", ")),
    )?;
    let mut packages = Vec::new();

    for pkg in results {
        let name = s(pkg, "Name");
        if name.is_empty() {
            continue;
        }

        let version = s(pkg, "Version");
        let description = s(pkg, "Description");
        let url = s(pkg, "URL");

        // Extract arrays
        let licenses = arrs(pkg, &["License", "Licenses"]);
        let groups = arrs(pkg, &["Groups", "Group"]);
        let provides = arrs(pkg, &["Provides"]);
        let depends = arrs(pkg, &["Depends"]);
        let make_depends = arrs(pkg, &["MakeDepends"]);
        let opt_depends = arrs(pkg, &["OptDepends"]);
        let conflicts = arrs(pkg, &["Conflicts"]);
        let replaces = arrs(pkg, &["Replaces"]);

        // Extract maintainer
        let maintainer_str = s(pkg, "Maintainer");
        let maintainer = if maintainer_str.is_empty() {
            None
        } else {
            Some(maintainer_str)
        };

        // Extract timestamps
        let first_submitted = pkg
            .get("FirstSubmitted")
            .and_then(Value::as_i64)
            .filter(|&ts| ts > 0);
        let last_modified = pkg
            .get("LastModified")
            .and_then(Value::as_i64)
            .filter(|&ts| ts > 0);

        // Extract popularity and votes
        let popularity = pkg.get("Popularity").and_then(Value::as_f64);
        let num_votes = u64_of(pkg, &["NumVotes", "Votes"]);

        // Extract out-of-date timestamp
        let out_of_date = pkg
            .get("OutOfDate")
            .and_then(Value::as_i64)
            .and_then(|ts| u64::try_from(ts).ok())
            .filter(|&ts| ts > 0);

        let orphaned = maintainer.is_none();

        packages.push(AurPackageDetails {
            name,
            version,
            description,
            url,
            licenses,
            groups,
            provides,
            depends,
            make_depends,
            opt_depends,
            conflicts,
            replaces,
            maintainer,
            first_submitted,
            last_modified,
            popularity,
            num_votes,
            out_of_date,
            orphaned,
        });
    }

    debug!(found = packages.len(), "AUR info fetch completed");

    Ok(packages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ArchToolkitError;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn test_info_error_includes_package_context() {
        // Test that InfoFailed error includes the package names
        let packages = &["yay", "paru"];
        let mock_error = crate::aur::utils::mock_reqwest_error();
        let error = ArchToolkitError::info_failed(packages, mock_error);
        let error_msg = format!("{error}");
        assert!(
            error_msg.contains("yay"),
            "Error message should include package names: {error_msg}"
        );
        assert!(
            error_msg.contains("paru"),
            "Error message should include all package names: {error_msg}"
        );
        assert!(
            error_msg.contains("AUR info fetch failed"),
            "Error message should indicate info operation: {error_msg}"
        );
    }

    #[tokio::test]
    /// What: Verify an oversized AUR info body is rejected before JSON parsing.
    ///
    /// Inputs:
    /// - A local response declaring a body one byte above the approved 10 MiB ceiling.
    ///
    /// Output:
    /// - `InputTooLong` retaining AUR info and package context.
    ///
    /// Details:
    /// - This regression test uses a deterministic wiremock endpoint and no live service.
    async fn oversized_aur_info_response_is_rejected() {
        let _limiter = crate::client::LimiterReset::new();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/info"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![
                b'x';
                MAX_AUR_INFO_RESPONSE_BYTES
                    + 1
            ]))
            .mount(&server)
            .await;

        let error =
            perform_info_request(&Client::new(), &format!("{}/info", server.uri()), &["yay"])
                .await
                .expect_err("oversized AUR info response must fail");
        let message = error.to_string();

        assert!(matches!(
            error,
            ArchToolkitError::InputTooLong {
                max_length: MAX_AUR_INFO_RESPONSE_BYTES,
                ..
            }
        ));
        assert!(message.contains("info"));
        assert!(message.contains("yay"));
    }

    #[tokio::test]
    /// What: Preserve operation and package context for empty or malformed AUR info JSON.
    ///
    /// Inputs:
    /// - Local empty and syntactically malformed successful responses.
    ///
    /// Output:
    /// - Contextual `Parse` errors for both bodies.
    ///
    /// Details:
    /// - Explicit serde JSON parsing occurs only after the bounded UTF-8 read.
    async fn empty_and_malformed_aur_info_bodies_are_contextual() {
        let _limiter = crate::client::LimiterReset::new();
        for (path_value, body) in [("/empty", ""), ("/malformed", "{")] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path(path_value))
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .mount(&server)
                .await;

            let error = perform_info_request(
                &Client::new(),
                &format!("{}{path_value}", server.uri()),
                &["yay"],
            )
            .await
            .expect_err("invalid AUR info JSON must fail");
            let message = error.to_string();

            assert!(matches!(error, ArchToolkitError::Parse(_)));
            assert!(message.contains("AUR info"));
            assert!(message.contains("yay"));
        }
    }

    #[tokio::test]
    /// What: Preserve info-operation context for a non-success status.
    ///
    /// Inputs:
    /// - A local HTTP 503 response for package `yay`.
    ///
    /// Output:
    /// - Existing `InfoFailed` with status and package context.
    ///
    /// Details:
    /// - Status handling remains ahead of bounded body consumption.
    async fn non_success_aur_info_status_is_contextual() {
        let _limiter = crate::client::LimiterReset::new();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/info"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;

        let error =
            perform_info_request(&Client::new(), &format!("{}/info", server.uri()), &["yay"])
                .await
                .expect_err("non-success AUR info status must fail");
        let message = error.to_string();

        assert!(matches!(error, ArchToolkitError::InfoFailed { .. }));
        assert!(message.contains("yay"));
        assert!(message.contains("503"));
    }

    #[tokio::test]
    /// What: Parse a normal bounded AUR info fixture through the request path.
    ///
    /// Inputs:
    /// - One valid AUR RPC result from a local HTTP server.
    ///
    /// Output:
    /// - One populated `AurPackageDetails` entry.
    ///
    /// Details:
    /// - Covers the explicit JSON parser after streamed response reading.
    async fn normal_aur_info_fixture_is_parsed() {
        let _limiter = crate::client::LimiterReset::new();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [{
                    "Name": "yay",
                    "Version": "12.3.4-1",
                    "Description": "AUR helper",
                    "Depends": ["git"]
                }]
            })))
            .mount(&server)
            .await;

        let packages =
            perform_info_request(&Client::new(), &format!("{}/info", server.uri()), &["yay"])
                .await
                .expect("normal AUR info fixture");

        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].name, "yay");
        assert_eq!(packages[0].depends, ["git"]);
    }

    /// What: Serve one AUR RPC body on a local server and run the info request path.
    ///
    /// Inputs:
    /// - `body`: Raw response body.
    ///
    /// Output:
    /// - The result of `perform_info_request` for package `yay`.
    ///
    /// Details:
    /// - Uses wiremock only; no live AUR endpoint.
    async fn info_with_body(body: &str) -> Result<Vec<AurPackageDetails>> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/info"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        perform_info_request(&Client::new(), &format!("{}/info", server.uri()), &["yay"]).await
    }

    #[tokio::test]
    /// What: SOL-12: an info error envelope is an error.
    ///
    /// Inputs:
    /// - aurweb v5 `type: "error"` body "Incorrect by field specified.".
    ///
    /// Output:
    /// - `Err(Parse)` naming the server message and `yay`.
    ///
    /// Details:
    /// - 0.3.0 returned `Ok([])`.
    async fn info_rejects_error_envelope() {
        let _limiter = crate::client::LimiterReset::new();
        let result = info_with_body(
            r#"{"version":5,"type":"error","resultcount":0,"results":[],"error":"Incorrect by field specified."}"#,
        )
        .await;
        let Err(ArchToolkitError::Parse(message)) = result else {
            panic!("expected Parse, got {result:?}");
        };
        assert!(
            message.contains("Incorrect by field specified."),
            "{message}"
        );
        assert!(message.contains("yay"), "{message}");
    }

    #[tokio::test]
    /// What: Regression: a real empty multiinfo result stays `Ok([])`.
    ///
    /// Inputs:
    /// - `{"version":5,"type":"multiinfo","resultcount":0,"results":[]}`.
    ///
    /// Output:
    /// - `Ok(vec![])`.
    ///
    /// Details:
    /// - None.
    async fn info_keeps_empty_multiinfo_ok() {
        let _limiter = crate::client::LimiterReset::new();
        let packages =
            info_with_body(r#"{"version":5,"type":"multiinfo","resultcount":0,"results":[]}"#)
                .await
                .expect("empty info result");
        assert_eq!(packages.len(), 0);
    }

    #[test]
    fn test_info_parses_valid_response() {
        let json = json!({
            "results": [
                {
                    "Name": "yay",
                    "Version": "12.3.4-1",
                    "Description": "AUR helper",
                    "URL": "https://github.com/Jguer/yay",
                    "License": ["MIT"],
                    "Groups": [],
                    "Provides": [],
                    "Depends": ["git", "go"],
                    "MakeDepends": ["git"],
                    "OptDepends": ["sudo: privilege escalation"],
                    "Conflicts": [],
                    "Replaces": [],
                    "Maintainer": "someuser",
                    "FirstSubmitted": 1_234_567_890,
                    "LastModified": 1_234_567_891,
                    "Popularity": 3.0,
                    "NumVotes": 100,
                    "OutOfDate": null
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
            let url = s(pkg, "URL");

            let licenses = arrs(pkg, &["License", "Licenses"]);
            let groups = arrs(pkg, &["Groups", "Group"]);
            let provides = arrs(pkg, &["Provides"]);
            let depends = arrs(pkg, &["Depends"]);
            let make_depends = arrs(pkg, &["MakeDepends"]);
            let opt_depends = arrs(pkg, &["OptDepends"]);
            let conflicts = arrs(pkg, &["Conflicts"]);
            let replaces = arrs(pkg, &["Replaces"]);

            let maintainer_str = s(pkg, "Maintainer");
            let maintainer = if maintainer_str.is_empty() {
                None
            } else {
                Some(maintainer_str)
            };

            let first_submitted = pkg
                .get("FirstSubmitted")
                .and_then(Value::as_i64)
                .filter(|&ts| ts > 0);
            let last_modified = pkg
                .get("LastModified")
                .and_then(Value::as_i64)
                .filter(|&ts| ts > 0);

            let popularity = pkg.get("Popularity").and_then(Value::as_f64);
            let num_votes = u64_of(pkg, &["NumVotes", "Votes"]);

            let out_of_date = pkg
                .get("OutOfDate")
                .and_then(Value::as_i64)
                .and_then(|ts| u64::try_from(ts).ok())
                .filter(|&ts| ts > 0);

            let orphaned = maintainer.is_none();

            packages.push(AurPackageDetails {
                name,
                version,
                description,
                url,
                licenses,
                groups,
                provides,
                depends,
                make_depends,
                opt_depends,
                conflicts,
                replaces,
                maintainer,
                first_submitted,
                last_modified,
                popularity,
                num_votes,
                out_of_date,
                orphaned,
            });
        }

        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].name, "yay");
        assert_eq!(packages[0].version, "12.3.4-1");
        assert_eq!(packages[0].depends, vec!["git", "go"]);
        assert_eq!(packages[0].opt_depends, vec!["sudo: privilege escalation"]);
        assert_eq!(packages[0].num_votes, Some(100));
    }

    #[tokio::test]
    /// What: SOL-05: a 429 with `Retry-After: 1` raises the shared backoff to 1 s.
    ///
    /// Inputs:
    /// - Loopback 429 with `Retry-After: 1` for `perform_info_request`.
    ///
    /// Output:
    /// - `Err`, limiter snapshot `(1000, 1)`.
    ///
    /// Details:
    /// - 0.3.0 reset the backoff on any response and never raised it.
    async fn info_429_retry_after_raises_shared_backoff() {
        let _limiter = crate::client::LimiterReset::new();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
            .mount(&server)
            .await;
        let client = crate::client::loopback_test_client(std::time::Duration::from_secs(5));
        let result = perform_info_request(&client, &server.uri(), &["yay"]).await;
        assert!(result.is_err());
        assert_eq!(crate::client::archlinux_limiter_snapshot(), (1000, 1));
    }

    #[tokio::test]
    /// What: A 500 response does not change a raised shared backoff.
    ///
    /// Inputs:
    /// - Public `increase_archlinux_backoff(Some(2))`, then a loopback 500.
    ///
    /// Output:
    /// - `Err`, limiter snapshot still `(2000, 1)`.
    ///
    /// Details:
    /// - Only 2xx resets; 0.3.0 reset to `(500, 0)` on any response.
    async fn info_server_error_keeps_raised_backoff() {
        let _limiter = crate::client::LimiterReset::new();
        crate::client::increase_archlinux_backoff(Some(2));
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let client = crate::client::loopback_test_client(std::time::Duration::from_secs(5));
        let result = perform_info_request(&client, &server.uri(), &["yay"]).await;
        assert!(result.is_err());
        assert_eq!(crate::client::archlinux_limiter_snapshot(), (2000, 1));
    }
}
