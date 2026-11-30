//! Health check functionality for archlinux.org services.

use crate::error::{ArchToolkitError, Result};
use crate::http::read_bounded_response_text;
use crate::types::{HealthStatus, ServiceStatus};
use reqwest::Client;
use std::time::{Duration, Instant};
use tracing::debug;

/// Health check endpoint (minimal AUR RPC request).
const HEALTH_CHECK_URL: &str = "https://aur.archlinux.org/rpc/v5/info";

/// Default timeout for health checks (shorter than regular operations).
const DEFAULT_HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Latency threshold for "degraded" status (2 seconds).
const DEGRADED_LATENCY_THRESHOLD: Duration = Duration::from_secs(2);

/// Maximum health-check response body size in bytes.
const MAX_HEALTH_RESPONSE_BYTES: usize = 64 * 1024;

/// What: Perform health check against AUR API.
///
/// Inputs:
/// - `client`: HTTP client to use for the request
/// - `timeout`: Optional timeout override (uses default if None)
///
/// Output:
/// - `Result<HealthStatus>` with service status and latency
///
/// Details:
/// - Uses minimal RPC request (info with no packages)
/// - Reads at most 64 KiB of body and validates it is JSON with the expected structure
/// - Measures latency until the response body has been read
/// - Returns `HealthStatus` with appropriate `ServiceStatus` based on:
///   - Success + latency < 2s = `Healthy`
///   - Success + latency >= 2s = `Degraded`
///   - Oversized, unreadable or unexpected body = `Degraded`
///   - HTTP error = `Unreachable`
///   - Timeout (including a timeout while reading the body) = `Timeout`
///
/// # Errors
/// - Never returns an error - always returns `Ok(HealthStatus)` with appropriate status
/// - Network errors are represented as `ServiceStatus::Unreachable` or `ServiceStatus::Timeout`
pub async fn check_health(client: &Client, timeout: Option<Duration>) -> Result<HealthStatus> {
    check_health_at(
        client,
        HEALTH_CHECK_URL,
        timeout.unwrap_or(DEFAULT_HEALTH_CHECK_TIMEOUT),
        DEGRADED_LATENCY_THRESHOLD,
    )
    .await
}

/// What: Perform a health check against an explicit endpoint.
///
/// Inputs:
/// - `client`: HTTP client to use for the request.
/// - `url`: Health endpoint (the AUR RPC info URL in production).
/// - `timeout`: Per-request timeout, covering connect through the end of the body.
/// - `degraded_after`: Latency above which a valid response is `Degraded`.
///
/// Output:
/// - `Result<HealthStatus>`; always `Ok`, as for [`check_health`].
///
/// Details:
/// - Test seam: lets tests use a loopback server and a short degraded threshold.
/// - Non-2xx replies are `Unreachable` with latency at the headers; the body is not read.
/// - A body-read timeout is `Timeout`; any other body error is `Degraded`.
async fn check_health_at(
    client: &Client,
    url: &str,
    timeout: Duration,
    degraded_after: Duration,
) -> Result<HealthStatus> {
    let start = Instant::now();

    let response = match client.get(url).timeout(timeout).send().await {
        Ok(response) => response,
        Err(e) => {
            let status = if e.is_timeout() {
                ServiceStatus::Timeout
            } else {
                ServiceStatus::Unreachable
            };
            let latency = start.elapsed();
            debug!(error = %e, ?status, latency_ms = latency.as_millis(), "health check failed");
            return Ok(health_status(status, latency, start));
        }
    };

    if !response.status().is_success() {
        let latency = start.elapsed();
        debug!(
            status = %response.status(),
            latency_ms = latency.as_millis(),
            "health check returned non-success status"
        );
        return Ok(health_status(ServiceStatus::Unreachable, latency, start));
    }

    let body = read_bounded_response_text(
        response,
        MAX_HEALTH_RESPONSE_BYTES,
        "AUR health check",
        ArchToolkitError::Network,
    )
    .await;
    let latency = start.elapsed();

    let status = match body {
        Ok(text) => classify_health_body(&text, latency, degraded_after),
        Err(ArchToolkitError::Network(e)) if e.is_timeout() => ServiceStatus::Timeout,
        Err(e) => {
            debug!(error = %e, "health check could not read the response body");
            ServiceStatus::Degraded
        }
    };
    debug!(
        latency_ms = latency.as_millis(),
        ?status,
        "health check completed"
    );
    Ok(health_status(status, latency, start))
}

/// What: Classify a fully read health-check body.
///
/// Inputs:
/// - `text`: Response body.
/// - `latency`: Latency including the body read.
/// - `degraded_after`: Latency above which the service is `Degraded`.
///
/// Output:
/// - `Degraded` for invalid JSON or a missing `version`/`type`; otherwise `Degraded` when
///   `latency > degraded_after`, else `Healthy`.
///
/// Details:
/// - Pure; does not log the body.
fn classify_health_body(text: &str, latency: Duration, degraded_after: Duration) -> ServiceStatus {
    let is_valid = serde_json::from_str::<serde_json::Value>(text)
        .is_ok_and(|json| json.get("version").is_some() && json.get("type").is_some());
    if !is_valid || latency > degraded_after {
        ServiceStatus::Degraded
    } else {
        ServiceStatus::Healthy
    }
}

/// What: Build a `HealthStatus` with a measured latency.
///
/// Inputs:
/// - `status`: Service classification.
/// - `latency`: Measured latency.
/// - `checked_at`: Start of the check.
///
/// Output:
/// - `HealthStatus` with `latency: Some(latency)`.
///
/// Details:
/// - Removes repeated struct literals.
const fn health_status(
    status: ServiceStatus,
    latency: Duration,
    checked_at: Instant,
) -> HealthStatus {
    HealthStatus {
        aur_api: status,
        latency: Some(latency),
        checked_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread::JoinHandle;
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Minimal valid AUR RPC info reply.
    const VALID_BODY: &str = r#"{"version":5,"type":"multiinfo","resultcount":0,"results":[]}"#;

    /// What: Build a proxy-free client for loopback tests.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `reqwest::Client` ignoring `*_PROXY`.
    ///
    /// Details:
    /// - The per-request timeout comes from `check_health_at`.
    fn client() -> Client {
        Client::builder().no_proxy().build().expect("client")
    }

    /// What: Bind a loopback listener and read one request from its first connection.
    ///
    /// Inputs:
    /// - `listener`: Bound listener.
    ///
    /// Output:
    /// - The accepted stream, after the request has been read.
    ///
    /// Details:
    /// - A single read is enough for the small GET the health check sends.
    fn accept_request(listener: &TcpListener) -> std::net::TcpStream {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut request = [0_u8; 4096];
        let _ = stream.read(&mut request);
        stream
    }

    /// What: Serve one raw HTTP response with configurable delays.
    ///
    /// Inputs:
    /// - `head_delay`: Wait before the status line and headers.
    /// - `body_delay`: Wait between headers and body.
    /// - `head`: Raw status line and headers, ending in a blank line.
    /// - `body`: Raw body bytes (already chunk-encoded when the head says so).
    ///
    /// Output:
    /// - Base URL of the server.
    ///
    /// Details:
    /// - Binds `127.0.0.1:0`, accepts once on a thread and ignores write errors.
    fn one_shot_server(
        head_delay: Duration,
        body_delay: Duration,
        head: String,
        body: Vec<u8>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            let mut stream = accept_request(&listener);
            std::thread::sleep(head_delay);
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.flush();
            std::thread::sleep(body_delay);
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        });
        format!("http://{address}/rpc")
    }

    /// What: Serve headers at once and hold the body until released.
    ///
    /// Inputs: None
    ///
    /// Output:
    /// - `(url, release sender, server thread)`.
    ///
    /// Details:
    /// - The test sends on the channel after the health call returned, then joins.
    fn stalled_body_server() -> (String, mpsc::Sender<()>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let (release, released) = mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            let mut stream = accept_request(&listener);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                VALID_BODY.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.flush();
            let _ = released.recv();
            let _ = stream.write_all(VALID_BODY.as_bytes());
        });
        (format!("http://{address}/rpc"), release, handle)
    }

    /// What: Build a raw `Content-Length` response head for `body`.
    ///
    /// Inputs:
    /// - `body`: Body that will follow the head.
    ///
    /// Output:
    /// - Status line and headers ending in a blank line.
    ///
    /// Details:
    /// - Uses `Connection: close` so the client never waits for keep-alive.
    fn content_length_head(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
    }

    /// What: Run `check_health_at` against `url` with a watchdog.
    ///
    /// Inputs:
    /// - `url`: Endpoint.
    /// - `timeout`: Health timeout.
    /// - `degraded_after`: Degraded latency threshold.
    ///
    /// Output:
    /// - The reported `HealthStatus`.
    ///
    /// Details:
    /// - The 30 s watchdog only prevents hangs; no upper bound is asserted.
    async fn check(url: &str, timeout: Duration, degraded_after: Duration) -> HealthStatus {
        tokio::time::timeout(
            Duration::from_secs(30),
            check_health_at(&client(), url, timeout, degraded_after),
        )
        .await
        .expect("watchdog")
        .expect("health status")
    }

    #[tokio::test]
    /// What: SOL-14: a 128 KiB body is rejected without being accepted.
    ///
    /// Inputs:
    /// - Wiremock 200 with a valid-looking JSON object padded to 128 KiB.
    ///
    /// Output:
    /// - `Degraded`.
    ///
    /// Details:
    /// - 0.3.0 buffered any body size and reported `Healthy`.
    async fn sol14_health_body_is_bounded() {
        let server = MockServer::start().await;
        let big = format!(
            r#"{{"version":5,"type":"x","pad":"{}"}}"#,
            "a".repeat(128 * 1024)
        );
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_string(big))
            .mount(&server)
            .await;
        let status = check(
            &server.uri(),
            Duration::from_secs(5),
            DEGRADED_LATENCY_THRESHOLD,
        )
        .await;
        assert_eq!(status.aur_api, ServiceStatus::Degraded);
    }

    #[tokio::test]
    /// What: SOL-14: a chunked body over the cap without `Content-Length` is rejected.
    ///
    /// Inputs:
    /// - Raw server sending about 70 KiB of valid JSON in 8 KiB chunks.
    ///
    /// Output:
    /// - `Degraded`.
    ///
    /// Details:
    /// - Exercises the streaming cap, not the `Content-Length` pre-check.
    async fn health_streamed_body_over_cap_is_degraded() {
        let payload = format!(
            r#"{{"version":5,"type":"x","pad":"{}"}}"#,
            "a".repeat(70 * 1024)
        );
        let mut body = Vec::new();
        for chunk in payload.as_bytes().chunks(8 * 1024) {
            body.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            body.extend_from_slice(chunk);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"0\r\n\r\n");
        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_string();
        let url = one_shot_server(Duration::ZERO, Duration::ZERO, head, body);
        let status = check(&url, Duration::from_secs(5), DEGRADED_LATENCY_THRESHOLD).await;
        assert_eq!(status.aur_api, ServiceStatus::Degraded);
    }

    #[tokio::test]
    /// What: SOL-15: latency includes the body, so a slow body is `Degraded`.
    ///
    /// Inputs:
    /// - Headers at once, valid body after 400 ms; threshold 200 ms, timeout 5 s.
    ///
    /// Output:
    /// - `Degraded` with latency of at least 400 ms.
    ///
    /// Details:
    /// - 0.3.0 measured latency at the headers and reported `Healthy`.
    async fn sol15_slow_body_is_degraded_with_full_latency() {
        let url = one_shot_server(
            Duration::ZERO,
            Duration::from_millis(400),
            content_length_head(VALID_BODY),
            VALID_BODY.as_bytes().to_vec(),
        );
        let status = check(&url, Duration::from_secs(5), Duration::from_millis(200)).await;
        assert_eq!(status.aur_api, ServiceStatus::Degraded);
        let latency = status.latency.expect("latency");
        assert!(latency >= Duration::from_millis(400), "{latency:?}");
    }

    #[tokio::test]
    /// What: SOL-15: a body that stalls past the timeout is `Timeout`.
    ///
    /// Inputs:
    /// - Headers at once, body held until the test releases it; timeout 300 ms.
    ///
    /// Output:
    /// - `Timeout` with latency of at least 300 ms.
    ///
    /// Details:
    /// - 0.3.0 reported `Degraded`. The body is released only after the call returned.
    async fn sol15_body_timeout_is_timeout() {
        let (url, release, handle) = stalled_body_server();
        let status = check(&url, Duration::from_millis(300), DEGRADED_LATENCY_THRESHOLD).await;
        let _ = release.send(());
        handle.join().expect("server thread");
        assert_eq!(status.aur_api, ServiceStatus::Timeout);
        let latency = status.latency.expect("latency");
        assert!(latency >= Duration::from_millis(300), "{latency:?}");
    }

    #[tokio::test]
    /// What: A fast valid reply is `Healthy` with a latency.
    ///
    /// Inputs:
    /// - Wiremock 200 with a valid AUR RPC body.
    ///
    /// Output:
    /// - `Healthy`, `latency.is_some()`.
    ///
    /// Details:
    /// - Regression.
    async fn health_fast_valid_body_is_healthy() {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_string(VALID_BODY))
            .mount(&server)
            .await;
        let status = check(
            &server.uri(),
            Duration::from_secs(5),
            DEGRADED_LATENCY_THRESHOLD,
        )
        .await;
        assert_eq!(status.aur_api, ServiceStatus::Healthy);
        assert!(status.latency.is_some());
    }

    #[tokio::test]
    /// What: Non-success, invalid and unexpected replies keep their classification.
    ///
    /// Inputs:
    /// - Wiremock 503; 200 `{"foo":1}`; 200 `not json`.
    ///
    /// Output:
    /// - `Unreachable`, `Degraded`, `Degraded`.
    ///
    /// Details:
    /// - Regression.
    async fn health_error_replies_are_classified() {
        let cases = [
            (ResponseTemplate::new(503), ServiceStatus::Unreachable),
            (
                ResponseTemplate::new(200).set_body_string(r#"{"foo":1}"#),
                ServiceStatus::Degraded,
            ),
            (
                ResponseTemplate::new(200).set_body_string("not json"),
                ServiceStatus::Degraded,
            ),
        ];
        for (template, expected) in cases {
            let server = MockServer::start().await;
            Mock::given(any())
                .respond_with(template)
                .mount(&server)
                .await;
            let status = check(
                &server.uri(),
                Duration::from_secs(5),
                DEGRADED_LATENCY_THRESHOLD,
            )
            .await;
            assert_eq!(status.aur_api, expected);
        }
    }

    #[tokio::test]
    /// What: A closed port is `Unreachable`.
    ///
    /// Inputs:
    /// - Address of a dropped loopback listener.
    ///
    /// Output:
    /// - `Unreachable`.
    ///
    /// Details:
    /// - Regression; no fixed port.
    async fn health_closed_port_is_unreachable() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        drop(listener);
        let status = check(
            &format!("http://{address}/rpc"),
            Duration::from_secs(5),
            DEGRADED_LATENCY_THRESHOLD,
        )
        .await;
        assert_eq!(status.aur_api, ServiceStatus::Unreachable);
    }

    #[test]
    /// What: `classify_health_body` covers valid, slow, unexpected and invalid bodies.
    ///
    /// Inputs:
    /// - Valid body fast and slow; `{"foo":1}`; `not json`; threshold 200 ms.
    ///
    /// Output:
    /// - `Healthy`, `Degraded`, `Degraded`, `Degraded`.
    ///
    /// Details:
    /// - Same `>` comparison as 0.3.0: latency equal to the threshold is `Healthy`.
    fn classify_health_body_table() {
        let threshold = Duration::from_millis(200);
        let cases = [
            (
                VALID_BODY,
                Duration::from_millis(10),
                ServiceStatus::Healthy,
            ),
            (VALID_BODY, threshold, ServiceStatus::Healthy),
            (
                VALID_BODY,
                Duration::from_millis(201),
                ServiceStatus::Degraded,
            ),
            (r#"{"foo":1}"#, Duration::ZERO, ServiceStatus::Degraded),
            ("not json", Duration::ZERO, ServiceStatus::Degraded),
        ];
        for (body, latency, expected) in cases {
            assert_eq!(
                classify_health_body(body, latency, threshold),
                expected,
                "{body} {latency:?}"
            );
        }
    }
}
