//! Version comparison utilities for dependency resolution.
//!
//! This module provides epoch/pkgver/pkgrel comparison for dependency
//! requirement checking and version analysis. It matches libalpm's conditional
//! pkgrel behavior using a port of libalpm's `rpmvercmp`.

use std::cmp::Ordering;

/// What: Split an Arch package version into epoch and remaining version text.
///
/// Inputs:
/// - `version`: A version that may begin with a numeric `epoch:` prefix.
///
/// Output:
/// - Returns the parsed epoch and the remaining `pkgver-pkgrel` text.
///
/// Details:
/// - Missing or malformed epochs are treated as epoch zero without discarding version text.
fn split_epoch(version: &str) -> (u64, &str) {
    version
        .split_once(':')
        .and_then(|(epoch, rest)| {
            (!rest.is_empty())
                .then(|| epoch.parse::<u64>().ok().map(|epoch| (epoch, rest)))
                .flatten()
        })
        .unwrap_or((0, version))
}

/// What: Split an Arch package version into pkgver and numeric pkgrel.
///
/// Inputs:
/// - `version`: Version text without an epoch prefix.
///
/// Output:
/// - Returns pkgver and an optional numeric pkgrel.
///
/// Details:
/// - Only a final numeric `-pkgrel` suffix is split; textual prerelease suffixes remain pkgver.
/// - A missing pkgrel remains `None` because libalpm compares pkgrel only when both versions
///   declare one.
fn split_pkgrel(version: &str) -> (&str, Option<&str>) {
    version
        .rsplit_once('-')
        .and_then(|(pkgver, pkgrel)| {
            (!pkgver.is_empty()
                && !pkgrel.is_empty()
                && pkgrel.chars().all(|character| character.is_ascii_digit()))
            .then_some((pkgver, Some(pkgrel)))
        })
        .unwrap_or((version, None))
}

/// What: Normalize a version string to its pkgver component.
///
/// Inputs:
/// - `version`: A version that may contain epoch and pkgrel components.
///
/// Output:
/// - Returns pkgver without epoch or numeric pkgrel.
///
/// Details:
/// - This helper is only used for major-version presentation logic; full comparison retains epoch
///   and pkgrel through `compare_versions`.
fn normalize_version(version: &str) -> String {
    let (_, without_epoch) = split_epoch(version);
    split_pkgrel(without_epoch).0.to_string()
}

/// What: Split a version into libalpm's epoch, version and release parts.
///
/// Inputs:
/// - `version`: Full or partial version text (`[epoch:]pkgver[-pkgrel]`).
///
/// Output:
/// - `(epoch, version, release)`; epoch defaults to `"0"`, release is `None` without a `-`.
///
/// Details:
/// - Port of libalpm `parseEVR`: only a colon directly after a (possibly empty) run of ASCII
///   digits separates the epoch, so `a:1.0` has epoch `0` and version `a:1.0`.
/// - The release is the text after the last `-` (`1-2-3` → version `1-2`, release `3`); a
///   trailing `-` yields an empty release.
/// - The epoch stays text and is compared with [`rpmvercmp`], so huge epochs cannot overflow.
pub(super) fn parse_evr(version: &str) -> (&str, &str, Option<&str>) {
    let digits = version.bytes().take_while(u8::is_ascii_digit).count();
    let (epoch, rest) = if version.as_bytes().get(digits) == Some(&b':') {
        let epoch = &version[..digits];
        (
            if epoch.is_empty() { "0" } else { epoch },
            &version[digits + 1..],
        )
    } else {
        ("0", version)
    };
    match rest.rsplit_once('-') {
        Some((pkgver, release)) => (epoch, pkgver, Some(release)),
        None => (epoch, rest, None),
    }
}

/// What: Compare two equally typed version segments.
///
/// Inputs:
/// - `left`: Left segment bytes (all digits or all letters).
/// - `right`: Right segment bytes of the same class.
/// - `numeric`: Whether both segments are digit runs.
///
/// Output:
/// - Ordering of the two segments.
///
/// Details:
/// - Numeric runs ignore leading zeros, then the longer run wins, then bytes compare; no integer
///   parsing, so arbitrarily long numbers cannot overflow. Alpha runs compare bytewise.
fn compare_segment(left: &[u8], right: &[u8], numeric: bool) -> Ordering {
    if !numeric {
        return left.cmp(right);
    }
    let strip =
        |segment: &[u8]| -> usize { segment.iter().take_while(|byte| **byte == b'0').count() };
    let left = &left[strip(left)..];
    let right = &right[strip(right)..];
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

/// What: Decide the order once one side ran out of segments (`rpmvercmp`'s final showdown).
///
/// Inputs:
/// - `rest_left`: Unconsumed bytes of the left version.
/// - `rest_right`: Unconsumed bytes of the right version.
///
/// Output:
/// - Ordering between the two versions.
///
/// Details:
/// - Both empty → equal. A remaining alpha segment sorts lower (`1.0rc < 1.0`), any other
///   remainder sorts higher (`1.0.1 > 1.0`, `1.0+ > 1.0`).
fn final_showdown(rest_left: &[u8], rest_right: &[u8]) -> Ordering {
    let left_next = rest_left.first();
    let right_next = rest_right.first();
    if left_next.is_none() && right_next.is_none() {
        return Ordering::Equal;
    }
    let left_less = (left_next.is_none() && !right_next.is_some_and(u8::is_ascii_alphabetic))
        || left_next.is_some_and(u8::is_ascii_alphabetic);
    if left_less {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

/// What: Length of the leading run of bytes matching `class`.
///
/// Inputs:
/// - `bytes`: Bytes to scan.
/// - `class`: Byte predicate.
///
/// Output:
/// - Number of leading bytes for which `class` holds.
///
/// Details:
/// - Helper for [`rpmvercmp`].
fn run_length(bytes: &[u8], class: fn(&u8) -> bool) -> usize {
    bytes.iter().take_while(|byte| class(byte)).count()
}

/// What: Compare two version fragments like libalpm `rpmvercmp`.
///
/// Inputs:
/// - `a`: Left fragment (epoch, pkgver or pkgrel) as bytes.
/// - `b`: Right fragment as bytes.
///
/// Output:
/// - Ordering of the two fragments.
///
/// Details:
/// - Splits both sides into alternating digit and letter runs separated by non-alphanumeric
///   bytes (ASCII classes; bytes `>= 0x80` are separators, as in pacman's C locale).
/// - A longer separator wins (`1..0 > 1.0`); a numeric run beats an alpha run; see
///   [`compare_segment`] and [`final_showdown`] for the remaining rules.
pub(super) fn rpmvercmp(a: &[u8], b: &[u8]) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let (mut left, mut right) = (a, b);
    // Like the C loop, re-check exhaustion before skipping separators: `1.0` vs `1.0.a` must
    // reach the final showdown with `.a` still unconsumed.
    while !left.is_empty() && !right.is_empty() {
        let left_sep = run_length(left, |byte| !byte.is_ascii_alphanumeric());
        let right_sep = run_length(right, |byte| !byte.is_ascii_alphanumeric());
        left = &left[left_sep..];
        right = &right[right_sep..];
        if left.is_empty() || right.is_empty() {
            break;
        }
        if left_sep != right_sep {
            return left_sep.cmp(&right_sep);
        }
        let numeric = left[0].is_ascii_digit();
        let class: fn(&u8) -> bool = if numeric {
            u8::is_ascii_digit
        } else {
            u8::is_ascii_alphabetic
        };
        let left_run = run_length(left, class);
        let right_run = run_length(right, class);
        if right_run == 0 {
            return if numeric {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        let ordering = compare_segment(&left[..left_run], &right[..right_run], numeric);
        if ordering != Ordering::Equal {
            return ordering;
        }
        left = &left[left_run..];
        right = &right[right_run..];
    }
    final_showdown(left, right)
}

/// What: Compare two Arch package versions including epoch, pkgver, and pkgrel.
///
/// Inputs:
/// - `a`: Left-hand package version.
/// - `b`: Right-hand package version.
///
/// Output:
/// - Returns `Ordering::Less`, `Ordering::Equal`, or `Ordering::Greater`.
///
/// Details:
/// - Port of libalpm `alpm_pkg_vercmp`: epoch, then version, then pkgrel only when both have
///   one; segments compared like `rpmvercmp`, separators collapse but their length counts;
///   numeric beats alpha; leading zeros ignored.
///
/// # Example
///
/// ```
/// use arch_toolkit::deps::compare_versions;
/// use std::cmp::Ordering;
///
/// assert_eq!(compare_versions("1:1.2.3-2", "1:1.2.3-1"), Ordering::Greater);
/// assert_eq!(compare_versions("2:1.0-1", "1:99.0-9"), Ordering::Greater);
/// ```
#[must_use]
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let (a_epoch, a_version, a_release) = parse_evr(a);
    let (b_epoch, b_version, b_release) = parse_evr(b);
    rpmvercmp(a_epoch.as_bytes(), b_epoch.as_bytes())
        .then_with(|| rpmvercmp(a_version.as_bytes(), b_version.as_bytes()))
        .then_with(|| match (a_release, b_release) {
            (Some(a_release), Some(b_release)) => {
                rpmvercmp(a_release.as_bytes(), b_release.as_bytes())
            }
            _ => Ordering::Equal,
        })
}

/// What: Check if a version satisfies a version requirement.
///
/// Inputs:
/// - `version`: Version string to check (e.g., "1.2.3").
/// - `requirement`: Version requirement with operator (e.g., ">=1.2.0", "=2.0", "<3.0").
///
/// Output:
/// - Returns `true` if the version satisfies the requirement.
/// - Returns `false` if the version does not satisfy the requirement.
/// - Returns `true` if requirement is empty or has no operator (no constraint).
///
/// Details:
/// - Supports operators: `>=`, `<=`, `=`, `>`, `<`.
/// - Uses the libalpm comparator [`compare_versions`] (not string comparison).
/// - Matches libalpm by comparing pkgrel only when both operands declare one.
/// - An empty version after the operator compares against `""` like alpm, so `>=` holds for
///   every version and `<` holds for none.
/// - Empty or invalid requirement strings default to `true` (no constraint).
///
/// # Example
///
/// ```
/// use arch_toolkit::deps::version_satisfies;
///
/// assert!(version_satisfies("2.0", ">=1.5"));
/// assert!(!version_satisfies("1.0", ">=1.5"));
/// assert!(version_satisfies("1.5", "<=1.5"));
/// assert!(version_satisfies("1.6", ">1.5"));
/// assert!(!version_satisfies("1.4", ">1.5"));
/// assert!(version_satisfies("1.5", "=1.5"));
/// assert!(!version_satisfies("1.6", "<1.5"));
/// assert!(version_satisfies("2.0", "")); // Empty requirement = satisfied
/// ```
#[must_use]
pub fn version_satisfies(version: &str, requirement: &str) -> bool {
    // Empty requirement means no constraint
    if requirement.is_empty() {
        return true;
    }

    // Try to extract operator and version
    let (op, req_version) = if let Some(rest) = requirement.strip_prefix(">=") {
        (">=", rest)
    } else if let Some(rest) = requirement.strip_prefix("<=") {
        ("<=", rest)
    } else if let Some(rest) = requirement.strip_prefix("=") {
        ("=", rest)
    } else if let Some(rest) = requirement.strip_prefix(">") {
        (">", rest)
    } else if let Some(rest) = requirement.strip_prefix("<") {
        ("<", rest)
    } else {
        // No operator found, assume satisfied (no constraint)
        return true;
    };

    // Use proper version comparison
    let comparison = compare_versions(version, req_version);

    match op {
        ">=" => matches!(comparison, Ordering::Equal | Ordering::Greater),
        "<=" => matches!(comparison, Ordering::Equal | Ordering::Less),
        "=" => comparison == Ordering::Equal,
        ">" => comparison == Ordering::Greater,
        "<" => comparison == Ordering::Less,
        _ => true, // Unknown operator, assume satisfied
    }
}

/// What: Extract the leading numeric component from a version string.
///
/// Inputs:
/// - `version`: Version string to parse (e.g., "1.2.3", "2.0.0-alpha").
///
/// Output:
/// - Returns `Some(u64)` for the first numeric segment.
/// - Returns `None` when the first segment cannot be parsed as a number.
///
/// Details:
/// - Splits version on `.` and `-`, treating the first token as the major component.
/// - Used by `is_major_version_bump()` to extract major version numbers.
///
/// # Example
///
/// ```
/// use arch_toolkit::deps::extract_major_component;
///
/// assert_eq!(extract_major_component("1.2.3"), Some(1));
/// assert_eq!(extract_major_component("2.0.0-alpha"), Some(2));
/// assert_eq!(extract_major_component("10.5.2"), Some(10));
/// assert_eq!(extract_major_component("alpha"), None);
/// ```
#[must_use]
pub fn extract_major_component(version: &str) -> Option<u64> {
    let normalized = normalize_version(version);
    let token = normalized.split(['.', '-']).next()?;
    token.parse::<u64>().ok()
}

/// What: Determine whether a new version constitutes a major version bump.
///
/// Inputs:
/// - `old`: Currently installed version (e.g., "1.2.3").
/// - `new`: Target version to check (e.g., "2.0.0").
///
/// Output:
/// - Returns `true` when the major component increased.
/// - Returns `false` otherwise (same major, minor/patch bump, or parsing failure).
///
/// Details:
/// - Extracts the first numeric segment from both versions.
/// - Compares major version numbers only.
/// - Returns `false` if either version cannot be parsed.
///
/// # Example
///
/// ```
/// use arch_toolkit::deps::is_major_version_bump;
///
/// assert!(is_major_version_bump("1.2.3", "2.0.0"));
/// assert!(!is_major_version_bump("1.2.3", "1.3.0"));
/// assert!(!is_major_version_bump("1.2.3", "1.2.4"));
/// assert!(!is_major_version_bump("2.0.0", "1.9.9"));
/// ```
#[must_use]
pub fn is_major_version_bump(old: &str, new: &str) -> bool {
    match (extract_major_component(old), extract_major_component(new)) {
        (Some(old_major), Some(new_major)) => new_major > old_major,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_version() {
        // Pkgrel stripping
        assert_eq!(normalize_version("1.2.3-1"), "1.2.3");
        assert_eq!(normalize_version("1.2.3-42"), "1.2.3");
        assert_eq!(normalize_version("2.0.0-1"), "2.0.0");

        // Text suffixes preserved
        assert_eq!(normalize_version("1.2.3-alpha"), "1.2.3-alpha");
        assert_eq!(normalize_version("1.2.3-beta1"), "1.2.3-beta1");

        // No dash, unchanged
        assert_eq!(normalize_version("1.2.3"), "1.2.3");
        assert_eq!(normalize_version("2.0"), "2.0");
    }

    #[test]
    fn test_compare_versions_basic() {
        // Basic numeric comparisons
        assert_eq!(compare_versions("1.0.0", "1.0.1"), Ordering::Less);
        assert_eq!(compare_versions("1.0.1", "1.0.0"), Ordering::Greater);
        assert_eq!(compare_versions("1.0.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("2.0.0", "1.9.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.9.9", "2.0.0"), Ordering::Less);
    }

    #[test]
    fn test_compare_versions_missing_segments() {
        // vercmp: a missing segment sorts lower (`vercmp 1.0 1.0.0` = -1, table in plan 7.1).
        assert_eq!(compare_versions("1.0", "1.0.0"), Ordering::Less);
        assert_eq!(compare_versions("1.2", "1.2.0"), Ordering::Less);
        assert_eq!(compare_versions("1", "1.0.0"), Ordering::Less);
        assert_eq!(compare_versions("1.2", "1.2.1"), Ordering::Less);
    }

    /// What: Verify pkgrel participates in full Arch package version ordering.
    ///
    /// Inputs:
    /// - Fixed versions with equal pkgver and different numeric pkgrel values.
    ///
    /// Output:
    /// - Confirms pkgrel breaks pkgver ties without overriding pkgver ordering.
    ///
    /// Details:
    /// - Libalpm compares pkgrel only when both operands declare one.
    #[test]
    fn test_compare_versions_pkgrel() {
        assert_eq!(compare_versions("1.2.3-1", "1.2.3-2"), Ordering::Less);
        assert_eq!(compare_versions("1.2.3-1", "1.2.3"), Ordering::Equal);
        assert_eq!(compare_versions("1.2.3", "1.2.3-1"), Ordering::Equal);
        assert_eq!(compare_versions("1.2.3-10", "1.2.4-1"), Ordering::Less);
    }

    /// What: Verify epoch precedes pkgver and pkgrel ordering.
    ///
    /// Inputs:
    /// - Fixed versions with different epochs and release values.
    ///
    /// Output:
    /// - Confirms epoch-aware comparisons and requirements are deterministic.
    ///
    /// Details:
    /// - A higher epoch wins even when its pkgver is lexically lower.
    #[test]
    fn test_compare_versions_epoch() {
        assert_eq!(compare_versions("2:1.0-1", "1:99.0-9"), Ordering::Greater);
        assert_eq!(compare_versions("1:1.0-1", "1.0-99"), Ordering::Greater);
        assert!(version_satisfies("1:2.0-3", ">=1:2.0-3"));
        assert!(!version_satisfies("1:2.0-2", ">=1:2.0-3"));
    }

    #[test]
    fn test_compare_versions_text_segments() {
        // Numeric < text (pacman behavior)
        assert_eq!(compare_versions("1.2.3", "1.2.3alpha"), Ordering::Greater);
        assert_eq!(compare_versions("1.2.3alpha", "1.2.3"), Ordering::Less);
        assert_eq!(compare_versions("1.2.3alpha", "1.2.3beta"), Ordering::Less);
        assert_eq!(
            compare_versions("1.2.3beta", "1.2.3alpha"),
            Ordering::Greater
        );
    }

    #[test]
    fn test_compare_versions_mixed() {
        // Mixed numeric and text
        assert_eq!(compare_versions("1.2.3", "1.2.4"), Ordering::Less);
        assert_eq!(compare_versions("1.2.3alpha", "1.2.3beta"), Ordering::Less);
        assert_eq!(compare_versions("1.2.3", "1.2.3alpha"), Ordering::Greater);
        assert_eq!(compare_versions("1.2.3alpha", "1.2.4"), Ordering::Less);
    }

    #[test]
    fn test_compare_versions_edge_cases() {
        // Edge cases
        assert_eq!(compare_versions("", ""), Ordering::Equal);
        // vercmp `0 0.0.0` = -1 (table in plan 7.1).
        assert_eq!(compare_versions("0", "0.0.0"), Ordering::Less);
        assert_eq!(compare_versions("10.0.0", "9.9.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.10.0", "1.9.9"), Ordering::Greater);
    }

    #[test]
    fn test_version_satisfies_greater_equal() {
        assert!(version_satisfies("2.0", ">=1.5"));
        assert!(version_satisfies("1.5", ">=1.5"));
        assert!(!version_satisfies("1.0", ">=1.5"));
        assert!(version_satisfies("1.5.1", ">=1.5"));
        assert!(version_satisfies("2.0.0", ">=1.5.0"));
    }

    #[test]
    fn test_version_satisfies_less_equal() {
        assert!(version_satisfies("1.0", "<=1.5"));
        assert!(version_satisfies("1.5", "<=1.5"));
        assert!(!version_satisfies("2.0", "<=1.5"));
        assert!(version_satisfies("1.4.9", "<=1.5"));
    }

    #[test]
    fn test_version_satisfies_equal() {
        assert!(version_satisfies("1.5", "=1.5"));
        assert!(!version_satisfies("1.6", "=1.5"));
        assert!(!version_satisfies("1.4", "=1.5"));
        // vercmp `1.5.0 1.5` = 1, so `1.5.0` does not satisfy `=1.5`.
        assert!(!version_satisfies("1.5.0", "=1.5"));
    }

    #[test]
    fn test_version_satisfies_greater() {
        assert!(version_satisfies("1.6", ">1.5"));
        assert!(!version_satisfies("1.5", ">1.5"));
        assert!(!version_satisfies("1.4", ">1.5"));
        assert!(version_satisfies("2.0", ">1.5"));
    }

    #[test]
    fn test_version_satisfies_less() {
        assert!(version_satisfies("1.4", "<1.5"));
        assert!(!version_satisfies("1.5", "<1.5"));
        assert!(!version_satisfies("1.6", "<1.5"));
        assert!(version_satisfies("1.0", "<1.5"));
    }

    #[test]
    fn test_version_satisfies_empty() {
        // Empty requirement = no constraint = satisfied
        assert!(version_satisfies("2.0", ""));
        assert!(version_satisfies("1.0", ""));
        assert!(version_satisfies("any-version", ""));
    }

    #[test]
    fn test_version_satisfies_no_operator() {
        // No operator = no constraint = satisfied
        assert!(version_satisfies("2.0", "n/a"));
        assert!(version_satisfies("1.0", "some-text"));
    }

    /// What: Verify pkgrel-aware dependency requirement checks.
    ///
    /// Inputs:
    /// - Fixed package versions and requirements containing numeric release suffixes.
    ///
    /// Output:
    /// - Confirms requirements retain release precision.
    ///
    /// Details:
    /// - An absent pkgrel compares equal to a matching pkgver, while two explicit releases retain
    ///   their ordering.
    #[test]
    fn test_version_satisfies_pkgrel() {
        assert!(version_satisfies("1.2.3-1", "=1.2.3"));
        assert!(version_satisfies("1.2.3", "<=1.2.3-1"));
        assert!(version_satisfies("1.2.3-10", ">=1.2.3"));
        assert!(!version_satisfies("1.2.3-5", "=1.2.3-1"));
    }

    /// Reference answers recorded 2026-11-30 with `vercmp` from pacman 7.1.0.r9.g54d9411-4
    /// (plan wave 2, section 7.1). Expected values come from the host tool, not this port.
    const VERCMP_TABLE: &[(&str, &str, Ordering)] = &[
        ("1.0", "1.0.0", Ordering::Less),
        ("1.0rc2", "1.0rc10", Ordering::Less),
        ("1_a", "1.a", Ordering::Equal),
        ("1.0-1.1", "1.0", Ordering::Equal),
        ("1.a", "1.1", Ordering::Less),
        ("1.0a", "1.0", Ordering::Less),
        ("2.0rc1", "2.0", Ordering::Less),
        ("1.2-1", "1.2-2", Ordering::Less),
        ("1.2", "1.2-2", Ordering::Equal),
        ("1:1.0", "2.0", Ordering::Greater),
        ("1:1.0-1", "1.0-99", Ordering::Greater),
        ("2:1.0-1", "1:99.0-9", Ordering::Greater),
        ("0:1.0", "1.0", Ordering::Equal),
        ("1.2.3", "1.2.3alpha", Ordering::Greater),
        ("1.2.3alpha", "1.2.3beta", Ordering::Less),
        ("1.2.3-10", "1.2.4-1", Ordering::Less),
        ("10.0.0", "9.9.9", Ordering::Greater),
        ("1.10.0", "1.9.9", Ordering::Greater),
        ("0", "0.0.0", Ordering::Less),
        ("1", "1.0.0", Ordering::Less),
        ("1.2", "1.2.0", Ordering::Less),
        ("1.0~rc1", "1.0", Ordering::Greater),
        ("1.001", "1.1", Ordering::Equal),
        ("1.0.0001", "1.0.1", Ordering::Equal),
        ("00001", "1", Ordering::Equal),
        ("1.0+git", "1.0", Ordering::Greater),
        ("1..0", "1.0", Ordering::Greater),
        ("1.0.", "1.0", Ordering::Greater),
        ("1.0alpha", "1.0.a", Ordering::Less),
        ("1.0-1", "1.0-1.1", Ordering::Less),
        ("1.0", "1.0-1", Ordering::Equal),
        ("r100.abc", "r99.def", Ordering::Greater),
        ("1:1.0", "1:1.0-1", Ordering::Equal),
        (":1.0", "1.0", Ordering::Equal),
        ("a:1.0", "1.0", Ordering::Less),
        ("1.0-rc1", "1.0", Ordering::Equal),
        ("x.1", "1.1", Ordering::Less),
        ("1.0_1", "1.0.1", Ordering::Equal),
        ("2.0", "1:1.0", Ordering::Less),
        ("", "", Ordering::Equal),
        ("", "1", Ordering::Less),
        ("1", "", Ordering::Greater),
        ("1.0.a", "1.0", Ordering::Greater),
        ("1.0rc", "1.0", Ordering::Less),
        ("1.0.rc", "1.0", Ordering::Greater),
        ("1.0", "1.0rc1", Ordering::Greater),
        ("1.0+", "1.0", Ordering::Greater),
        ("1:", "1", Ordering::Greater),
        ("1:1.0-", "1:1.0", Ordering::Equal),
        ("1.0-", "1.0-1", Ordering::Less),
        ("-1", "1", Ordering::Less),
        ("1-2-3", "1-2-4", Ordering::Less),
        ("1-2-3", "1-3-3", Ordering::Less),
        ("1.2-2", "1.2", Ordering::Equal),
        ("1:2", "1:10", Ordering::Less),
        ("01:1", "1:1", Ordering::Equal),
        ("1.0-1", "1.0-01", Ordering::Equal),
        ("1.0-1.5", "1.0-1.10", Ordering::Less),
        ("1ä0", "1.0", Ordering::Greater),
        ("1.0ä", "1.0", Ordering::Greater),
        ("99999999999999999999:1", "1:1", Ordering::Greater),
        (
            "123456789012345678901234567890",
            "123456789012345678901234567891",
            Ordering::Less,
        ),
        ("1.2.3-1", "1.2.3-2", Ordering::Less),
        ("1.2.3-10", "1.2.3-2", Ordering::Greater),
        ("1", "1.0", Ordering::Less),
        ("1.0", "1.0.0.0", Ordering::Less),
        ("0.1.0", "0.0.9", Ordering::Greater),
        ("10.0.0", "9.99.99", Ordering::Greater),
    ];

    /// What: Verify `compare_versions` matches the recorded `vercmp` table in both directions.
    ///
    /// Inputs:
    /// - `VERCMP_TABLE` pairs recorded from host `vercmp`.
    ///
    /// Output:
    /// - Each pair and its reverse give the `vercmp` answer.
    ///
    /// Details:
    /// - Pure port of the review repro `ast03_compare_versions_vs_host_vercmp`.
    #[test]
    fn ast03_compare_versions_matches_vercmp_table() {
        for (left, right, expected) in VERCMP_TABLE {
            assert_eq!(
                compare_versions(left, right),
                *expected,
                "compare_versions({left:?}, {right:?})"
            );
            assert_eq!(
                compare_versions(right, left),
                expected.reverse(),
                "compare_versions({right:?}, {left:?})"
            );
        }
    }

    /// What: Verify requirement operators use the alpm comparator.
    ///
    /// Inputs:
    /// - Fixed versions and requirements whose answers come from `vercmp` and `pacman -T`.
    ///
    /// Output:
    /// - Each operator returns the alpm answer.
    ///
    /// Details:
    /// - An empty version after the operator compares against `""` (`pacman -T 'pacman>='` exits 0).
    #[test]
    fn ast03_version_satisfies_operators() {
        assert!(!version_satisfies("1.0rc2", ">=1.0rc10"));
        assert!(!version_satisfies("1.0rc2", ">1.0rc10"));
        assert!(version_satisfies("1.0rc2", "<1.0rc10"));
        assert!(version_satisfies("1.0rc2", "<=1.0rc10"));
        assert!(!version_satisfies("1.0rc2", "=1.0rc10"));
        assert!(version_satisfies("1.2-1", "=1.2"));
        assert!(version_satisfies("1.2-1", ">=1.2"));
        assert!(!version_satisfies("1.2-1", "<1.2"));
        assert!(!version_satisfies("1.2-1", ">=1.2-2"));
        assert!(version_satisfies("1.0", ">="));
        assert!(!version_satisfies("1.0", "<"));
    }

    /// What: Verify very long numeric segments and epochs do not overflow.
    ///
    /// Inputs:
    /// - A 30-digit pkgver pair and a 20-digit epoch from the `vercmp` table.
    ///
    /// Output:
    /// - Orderings match `vercmp`.
    ///
    /// Details:
    /// - 0.3.0 parsed segments as `u64`, so the 20-digit epoch silently became 0.
    #[test]
    fn ast03_no_overflow_on_long_numbers() {
        assert_eq!(
            compare_versions(
                "123456789012345678901234567890",
                "123456789012345678901234567891"
            ),
            Ordering::Less
        );
        assert_eq!(
            compare_versions("99999999999999999999:1", "1:1"),
            Ordering::Greater
        );
    }

    /// What: Differential check of `compare_versions` against the host `vercmp`.
    ///
    /// Inputs:
    /// - `ATK_VERCMP_PAIRS`: optional path to a tab-separated `a<TAB>b<TAB>vercmp` file
    ///   (the planning corpus `pairs_exp.txt`); otherwise a seeded random corpus checked
    ///   against `/usr/bin/vercmp`.
    ///
    /// Output:
    /// - Panics listing the first mismatches; prints the number of checked pairs.
    ///
    /// Details:
    /// - `#[ignore]`d because it depends on host tools or files; run with
    ///   `cargo test --lib deps::version -- --ignored`.
    #[test]
    #[ignore = "needs host vercmp or ATK_VERCMP_PAIRS"]
    fn ast03_matches_host_vercmp_random() {
        let pairs: Vec<(String, String, i32)> = std::env::var("ATK_VERCMP_PAIRS").map_or_else(
            |_| {
                let alphabet = [
                    "0", "1", "2", "3", "9", "a", "b", "z", ".", "_", "-", ":", "+", "~", "ä",
                    "rc", "alpha", "beta", "00", "10",
                ];
                let mut state: u64 = 0x5eed_2026_1130;
                let mut next = move || {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1);
                    usize::try_from(state >> 33).unwrap_or(0)
                };
                let word = |next: &mut dyn FnMut() -> usize| {
                    (0..next() % 6)
                        .map(|_| alphabet[next() % alphabet.len()])
                        .collect::<String>()
                };
                (0..2000)
                    .map(|_| {
                        let left = word(&mut next);
                        let right = word(&mut next);
                        let output = std::process::Command::new("/usr/bin/vercmp")
                            .args([&left, &right])
                            .output()
                            .expect("run /usr/bin/vercmp");
                        let expected = String::from_utf8_lossy(&output.stdout)
                            .trim()
                            .parse()
                            .expect("vercmp prints an integer");
                        (left, right, expected)
                    })
                    .collect()
            },
            |path| {
                std::fs::read_to_string(path)
                    .expect("read ATK_VERCMP_PAIRS")
                    .lines()
                    .filter_map(|line| {
                        let mut fields = line.split('\t');
                        let left = fields.next()?.to_string();
                        let right = fields.next()?.to_string();
                        let expected = fields.next()?.trim().parse().ok()?;
                        Some((left, right, expected))
                    })
                    .collect()
            },
        );
        let mismatches: Vec<_> = pairs
            .iter()
            .filter(|(left, right, expected)| {
                let actual = match compare_versions(left, right) {
                    Ordering::Less => -1,
                    Ordering::Equal => 0,
                    Ordering::Greater => 1,
                };
                actual != expected.signum()
            })
            .take(20)
            .collect();
        println!("checked={} mismatches={}", pairs.len(), mismatches.len());
        assert!(mismatches.is_empty(), "mismatches: {mismatches:?}");
    }

    #[test]
    fn test_extract_major_component() {
        assert_eq!(extract_major_component("1.2.3"), Some(1));
        assert_eq!(extract_major_component("2.0.0"), Some(2));
        assert_eq!(extract_major_component("10.5.2"), Some(10));
        assert_eq!(extract_major_component("2.0.0-alpha"), Some(2));
        assert_eq!(extract_major_component("1.2.3-1"), Some(1));
        assert_eq!(extract_major_component("alpha"), None);
        assert_eq!(extract_major_component(""), None);
    }

    #[test]
    fn test_is_major_version_bump() {
        // Major version increases
        assert!(is_major_version_bump("1.2.3", "2.0.0"));
        assert!(is_major_version_bump("1.0.0", "2.0.0"));
        assert!(is_major_version_bump("0.9.9", "1.0.0"));

        // Same major version
        assert!(!is_major_version_bump("1.2.3", "1.3.0"));
        assert!(!is_major_version_bump("1.2.3", "1.2.4"));
        assert!(!is_major_version_bump("1.0.0", "1.9.9"));

        // Downgrade
        assert!(!is_major_version_bump("2.0.0", "1.9.9"));
        assert!(!is_major_version_bump("2.0.0", "1.0.0"));

        // Parsing failures
        assert!(!is_major_version_bump("alpha", "1.0.0"));
        assert!(!is_major_version_bump("1.0.0", "beta"));
        assert!(!is_major_version_bump("", "1.0.0"));
    }

    #[test]
    fn test_is_major_version_bump_pkgrel() {
        // Pkgrel should not affect major version detection
        assert!(is_major_version_bump("1.2.3-1", "2.0.0-1"));
        assert!(!is_major_version_bump("1.2.3-1", "1.3.0-1"));
    }
}
