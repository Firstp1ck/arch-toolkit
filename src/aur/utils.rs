//! Utility functions for AUR operations.

use serde_json::Value;
use std::fmt::Write;

use crate::error::{ArchToolkitError, Result};

/// What: Percent-encode a string for use in URLs according to RFC 3986.
///
/// Inputs:
/// - `input`: String to encode.
///
/// Output:
/// - Returns a percent-encoded string where reserved characters are escaped.
///
/// Details:
/// - Unreserved characters as per RFC 3986 (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`) are left as-is.
/// - Space is encoded as `%20` (not `+`).
/// - All other bytes are encoded as two uppercase hexadecimal digits prefixed by `%`.
/// - Operates on raw bytes from the input string; any non-ASCII bytes are hex-escaped.
#[must_use]
pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => {
                out.push('%');
                let _ = write!(out, "{b:02X}");
            }
        }
    }
    out
}

/// What: Extract a string value from a JSON object by key, defaulting to empty string.
///
/// Inputs:
/// - `v`: JSON value to extract from.
/// - `key`: Key to look up in the JSON object.
///
/// Output:
/// - Returns the string value if found, or an empty string if the key is missing or not a string.
///
/// Details:
/// - Returns `""` if the key is missing or the value is not a string type.
#[must_use]
pub fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// What: Extract a string value from a JSON object by key with fallback keys.
///
/// Inputs:
/// - `v`: JSON value to extract from.
/// - `keys`: Array of keys to try in order.
///
/// Output:
/// - Returns the first string value found, or an empty string if none found.
///
/// Details:
/// - Tries each key in order until one returns a string value.
#[must_use]
#[allow(dead_code)] // Utility function that may be used in future modules
pub fn ss(v: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(s) = v.get(key).and_then(Value::as_str) {
            return s.to_string();
        }
    }
    String::new()
}

/// What: Extract an array of strings from a JSON object by trying keys in order.
///
/// Inputs:
/// - `v`: JSON value to extract from.
/// - `keys`: Array of candidate keys to try in order.
///
/// Output:
/// - Returns the first found array as `Vec<String>`, filtering out non-string elements.
/// - Returns an empty vector if no array of strings is found.
///
/// Details:
/// - Tries keys in the order provided and returns the first array found.
/// - Filters out non-string elements from the array.
#[must_use]
pub fn arrs(v: &Value, keys: &[&str]) -> Vec<String> {
    for key in keys {
        if let Some(arr) = v.get(key).and_then(Value::as_array) {
            return arr
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect();
        }
    }
    Vec::new()
}

/// What: Extract an unsigned 64-bit integer by trying multiple keys and representations.
///
/// Inputs:
/// - `v`: JSON value to extract from.
/// - `keys`: Array of candidate keys to try in order.
///
/// Output:
/// - Returns `Some(u64)` if a valid value is found, or `None` if no usable value is found.
///
/// Details:
/// - Accepts any of the following representations for the first matching key:
///   - JSON `u64`
///   - JSON `i64` convertible to `u64` (must be positive)
///   - String that parses as `u64`
/// - Tries keys in the order provided and returns the first match.
#[must_use]
pub fn u64_of(v: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(n) = v.get(key) {
            if let Some(u) = n.as_u64() {
                return Some(u);
            }
            if let Some(i) = n.as_i64()
                && let Ok(u) = u64::try_from(i)
                && u > 0
            {
                return Some(u);
            }
            if let Some(s) = n.as_str()
                && let Ok(p) = s.parse::<u64>()
            {
                return Some(p);
            }
        }
    }
    None
}

/// What: Validate an aurweb RPC v5 envelope and return its `results` array.
///
/// Inputs:
/// - `json`: Parsed response body.
/// - `operation`: Operation label, for example `AUR search` or `AUR info`.
/// - `subject`: What was requested, for example `query 'python'` or `packages [yay]`.
///
/// Output:
/// - `Ok(&[Value])` with the result rows.
///
/// Details:
/// - Checked in order: `type == "error"` or a non-empty (trimmed) string `error` is a
///   rejection; then `results` must be an array. `error: null` is ignored.
/// - The `results` check alone is not enough: aurweb's error envelope carries `"results": []`.
///
/// # Errors
///
/// - `ArchToolkitError::Parse` naming the operation, subject and server message when the
///   RPC rejected the request, or noting the missing/non-array `results`.
pub(crate) fn rpc_results<'a>(
    json: &'a Value,
    operation: &str,
    subject: &str,
) -> Result<&'a [Value]> {
    let error_text = json
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let is_error_type = json.get("type").and_then(Value::as_str) == Some("error");
    if is_error_type || error_text.is_some() {
        let message = error_text.unwrap_or("no error message provided");
        return Err(ArchToolkitError::Parse(format!(
            "{operation} for {subject} was rejected by the AUR RPC: {message}"
        )));
    }
    json.get("results")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| {
            ArchToolkitError::Parse(format!(
                "{operation} for {subject} returned an invalid AUR RPC response: missing or non-array \"results\""
            ))
        })
}

/// What: Manufacture a `reqwest::Error` for error-context tests.
///
/// Output:
/// - A builder error produced from an invalid proxy URL.
///
/// Details:
/// - Test-only helper; an unparseable proxy URL reliably yields a
///   `reqwest::Error` across reqwest versions (unlike invalid certificates,
///   whose validation became lazy in reqwest 0.13).
#[cfg(test)]
#[must_use]
pub fn mock_reqwest_error() -> reqwest::Error {
    match reqwest::Proxy::all("not a valid proxy url") {
        Err(e) => e,
        Ok(_) => unreachable!("invalid proxy URL must not parse"),
    }
}

#[cfg(test)]
mod rpc_results_tests {
    use super::rpc_results;
    use crate::error::ArchToolkitError;
    use serde_json::json;

    #[test]
    /// What: `error: null` next to a results array is accepted.
    ///
    /// Inputs:
    /// - `{"type":"search","error":null,"results":[{}]}`.
    ///
    /// Output:
    /// - `Ok` with one row.
    ///
    /// Details:
    /// - None.
    fn null_error_with_results_is_ok() {
        let body = json!({"type": "search", "error": null, "results": [{}]});
        let rows = rpc_results(&body, "AUR search", "query 'x'").expect("valid envelope");
        assert_eq!(rows.len(), 1);
    }

    #[test]
    /// What: `type: "error"` without a message still fails with a placeholder.
    ///
    /// Inputs:
    /// - `{"type":"error","results":[]}`.
    ///
    /// Output:
    /// - `Parse` ending with `no error message provided`.
    ///
    /// Details:
    /// - None.
    fn error_type_without_message_uses_placeholder() {
        let body = json!({"type": "error", "results": []});
        let error = rpc_results(&body, "AUR search", "query 'x'").expect_err("error envelope");
        assert!(
            matches!(&error, ArchToolkitError::Parse(m) if m == "AUR search for query 'x' was rejected by the AUR RPC: no error message provided"),
            "{error:?}"
        );
    }

    #[test]
    /// What: A whitespace-only `error` on a normal result is ignored.
    ///
    /// Inputs:
    /// - `{"type":"search","error":"  ","results":[]}`.
    ///
    /// Output:
    /// - `Ok` with no rows.
    ///
    /// Details:
    /// - None.
    fn whitespace_error_with_search_type_is_ok() {
        let body = json!({"type": "search", "error": "  ", "results": []});
        let rows = rpc_results(&body, "AUR search", "query 'x'").expect("valid envelope");
        assert_eq!(rows.len(), 0);
    }

    #[test]
    /// What: A non-empty `error` without `type` is a rejection.
    ///
    /// Inputs:
    /// - `{"error":"Rate limited","results":[]}`.
    ///
    /// Output:
    /// - `Parse` containing the trimmed server message.
    ///
    /// Details:
    /// - None.
    fn error_text_without_type_is_rejected() {
        let body = json!({"error": " Rate limited ", "results": []});
        let error = rpc_results(&body, "AUR info", "packages [yay]").expect_err("error text");
        assert!(
            matches!(&error, ArchToolkitError::Parse(m) if m.ends_with("packages [yay] was rejected by the AUR RPC: Rate limited")),
            "{error:?}"
        );
    }
}
