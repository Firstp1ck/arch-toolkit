//! Official repository package search functions for the index module.

use crate::types::index::{IndexQueryResult, OfficialIndex, OfficialPackage};

/// What: Search the official index for packages whose names match `query`.
///
/// Inputs:
/// - `index`: Reference to the official package index to search.
/// - `query`: Raw query string to match against package names.
/// - `fuzzy`: When `true`, uses fuzzy matching (fzf-style); when `false`, uses substring matching.
///
/// Output:
/// - Vector of `IndexQueryResult` containing matched packages with optional fuzzy scores.
/// - An empty or whitespace-only query returns an empty list.
/// - When fuzzy mode is enabled, items are returned with scores for sorting.
///
/// Details:
/// - When `fuzzy` is `false`, performs a case-insensitive substring match on package names.
/// - When `fuzzy` is `true`, uses fuzzy matching and returns items with match scores.
/// - Fuzzy matching requires the `fuzzy-search` feature flag; if not available, falls back to substring matching.
/// - Fuzzy results are sorted by score (best first), ties broken by name;
///   substring results keep the index order.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::{search_official, OfficialIndex};
///
/// let index = OfficialIndex::default();
/// // Substring matching
/// let results = search_official(&index, "vim", false);
/// // Fuzzy matching (requires fuzzy-search feature)
/// let fuzzy_results = search_official(&index, "rg", true);
/// ```
#[must_use]
pub fn search_official(index: &OfficialIndex, query: &str, fuzzy: bool) -> Vec<IndexQueryResult> {
    let ql = query.trim();
    if ql.is_empty() {
        return Vec::new();
    }

    let mut results = Vec::new();

    // If fuzzy-search feature is not available, always use substring matching
    // (fuzzy parameter is part of API but ignored when feature disabled)
    #[cfg(not(feature = "fuzzy-search"))]
    let _ = fuzzy;

    #[cfg(feature = "fuzzy-search")]
    if fuzzy {
        use fuzzy_matcher::FuzzyMatcher;
        let fuzzy_matcher = fuzzy_matcher::skim::SkimMatcherV2::default();
        let query_ascii = ql.is_ascii();
        let query_lower_ascii = if query_ascii {
            ql.to_ascii_lowercase()
        } else {
            String::new()
        };
        let query_bytes = query_lower_ascii.as_bytes();
        for pkg in &index.pkgs {
            if query_ascii
                && pkg.name.is_ascii()
                && !is_ascii_subsequence_ci(pkg.name.as_bytes(), query_bytes)
            {
                continue;
            }
            if let Some(score) = fuzzy_matcher.fuzzy_match(&pkg.name, ql) {
                results.push(IndexQueryResult {
                    package: pkg.clone(),
                    fuzzy_score: Some(score),
                });
            }
        }
        results.sort_by(|a, b| {
            b.fuzzy_score
                .cmp(&a.fuzzy_score)
                .then_with(|| a.package.name.cmp(&b.package.name))
        });
        return results;
    }

    // why: lowercasing the query once instead of per package; ASCII packages avoid allocation.
    let query_lower = ql.to_lowercase();
    // why: the ASCII scan compares the whole query at each position, so long queries use the
    // linear-time `str::contains`.
    let query_ascii = query_lower.is_ascii() && query_lower.len() <= MAX_SCANNED_QUERY_BYTES;
    let query_bytes = query_lower.as_bytes();
    for pkg in &index.pkgs {
        let matched = if query_ascii && pkg.name.is_ascii() {
            contains_ascii_ci(pkg.name.as_bytes(), query_bytes)
        } else {
            pkg.name.to_lowercase().contains(&query_lower)
        };
        if matched {
            results.push(IndexQueryResult {
                package: pkg.clone(),
                fuzzy_score: None,
            });
        }
    }

    results
}

/// What: Return all packages from the official index.
///
/// Inputs:
/// - `index`: Reference to the official package index.
///
/// Output:
/// - Vector of all `OfficialPackage` entries from the index.
///
/// Details:
/// - Clones all packages from the index.
/// - Order is preserved from the index.
///
/// # Example
///
/// ```no_run
/// use arch_toolkit::index::{all_official, OfficialIndex};
///
/// let index = OfficialIndex::default();
/// let all_packages = all_official(&index);
/// println!("Found {} official packages", all_packages.len());
/// ```
#[must_use]
pub fn all_official(index: &OfficialIndex) -> Vec<OfficialPackage> {
    index.pkgs.clone()
}

/// Longest query compared byte by byte; package names are shorter in practice.
const MAX_SCANNED_QUERY_BYTES: usize = 64;

/// What: Check whether ASCII `haystack` contains lowercase ASCII `needle` ignoring case.
///
/// Inputs:
/// - `haystack`: ASCII bytes to search.
/// - `needle`: Non-empty lowercase ASCII bytes.
///
/// Output:
/// - `true` when `needle` occurs contiguously in `haystack` ignoring ASCII case.
///
/// Details:
/// - Zero-allocation fast path for `search_official` substring matching.
fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    let first = needle[0];
    let rest = &needle[1..];
    let Some(last_start) = haystack.len().checked_sub(needle.len()) else {
        return false;
    };
    let mut i = 0;
    while i <= last_start {
        if haystack[i].to_ascii_lowercase() == first
            && haystack[i + 1..i + needle.len()].eq_ignore_ascii_case(rest)
        {
            return true;
        }
        i += 1;
    }
    false
}

/// What: Check whether ASCII `haystack` contains lowercase ASCII `needle` as a subsequence.
///
/// Inputs:
/// - `haystack`: ASCII bytes to scan.
/// - `needle`: Lowercase ASCII bytes to find in order.
///
/// Output:
/// - `true` when every byte of `needle` appears in order in `haystack` ignoring ASCII case.
///
/// Details:
/// - Strict necessary condition for `SkimMatcherV2::fuzzy_match`: rejecting non-subsequences
///   before calling the scorer produces identical scores while skipping most non-matches.
#[cfg(feature = "fuzzy-search")]
fn is_ascii_subsequence_ci(haystack: &[u8], needle: &[u8]) -> bool {
    let mut ni = 0;
    for &b in haystack {
        if b.to_ascii_lowercase() == needle[ni] {
            ni += 1;
            if ni == needle.len() {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::index::OfficialIndex;

    fn create_test_index() -> OfficialIndex {
        let mut index = OfficialIndex {
            pkgs: vec![
                OfficialPackage {
                    name: "ripgrep".to_string(),
                    repo: "extra".to_string(),
                    arch: "x86_64".to_string(),
                    version: "14.0.0".to_string(),
                    description: "Fast grep tool".to_string(),
                },
                OfficialPackage {
                    name: "vim".to_string(),
                    repo: "extra".to_string(),
                    arch: "x86_64".to_string(),
                    version: "9.0".to_string(),
                    description: "Text editor".to_string(),
                },
                OfficialPackage {
                    name: "pacman".to_string(),
                    repo: "core".to_string(),
                    arch: "x86_64".to_string(),
                    version: "6.1.0".to_string(),
                    description: "Package manager".to_string(),
                },
            ],
            name_to_idx: std::collections::HashMap::new(),
        };
        index.rebuild_name_index();
        index
    }

    #[test]
    /// What: Verify `search_official` returns empty vector for empty query.
    ///
    /// Inputs:
    /// - Empty query string and whitespace-only query.
    ///
    /// Output:
    /// - Empty result set for both cases.
    ///
    /// Details:
    /// - Tests that whitespace trimming logic works correctly.
    fn search_official_empty_query_returns_empty() {
        let index = create_test_index();
        assert!(search_official(&index, "", false).is_empty());
        assert!(search_official(&index, "   ", false).is_empty());
        assert!(search_official(&index, "\t\n", false).is_empty());
    }

    #[test]
    /// What: Verify `search_official` performs case-insensitive substring matching.
    ///
    /// Inputs:
    /// - Query with different case variations.
    ///
    /// Output:
    /// - Results match regardless of case.
    ///
    /// Details:
    /// - Tests that substring matching is case-insensitive.
    fn search_official_case_insensitive_substring() {
        let index = create_test_index();
        let results_lower = search_official(&index, "vim", false);
        let results_upper = search_official(&index, "VIM", false);
        let results_mixed = search_official(&index, "ViM", false);

        assert_eq!(results_lower.len(), 1);
        assert_eq!(results_upper.len(), 1);
        assert_eq!(results_mixed.len(), 1);
        assert_eq!(results_lower[0].package.name, "vim");
    }

    #[test]
    /// What: Verify `search_official` finds partial matches.
    ///
    /// Inputs:
    /// - Query that matches part of package name.
    ///
    /// Output:
    /// - Results include packages with matching substring.
    ///
    /// Details:
    /// - Tests that substring matching works for partial names.
    fn search_official_partial_match() {
        let index = create_test_index();
        let results = search_official(&index, "rip", false);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].package.name, "ripgrep");
        assert_eq!(results[0].fuzzy_score, None); // Substring match has no fuzzy score
    }

    #[test]
    /// What: Verify `search_official` with fuzzy matching (if feature enabled).
    ///
    /// Inputs:
    /// - Query that doesn't match as substring but should match fuzzy.
    ///
    /// Output:
    /// - Results include fuzzy matches with scores.
    ///
    /// Details:
    /// - Tests that fuzzy matching finds non-substring matches.
    /// - Only runs if fuzzy-search feature is enabled.
    #[cfg(feature = "fuzzy-search")]
    fn search_official_fuzzy_match() {
        let index = create_test_index();
        // "rg" should match "ripgrep" with fuzzy matching but not substring
        let substring_results = search_official(&index, "rg", false);
        let fuzzy_results = search_official(&index, "rg", true);

        assert_eq!(substring_results.len(), 0); // No substring match
        assert_eq!(fuzzy_results.len(), 1); // Fuzzy match found
        assert_eq!(fuzzy_results[0].package.name, "ripgrep");
        assert!(fuzzy_results[0].fuzzy_score.is_some()); // Has fuzzy score
    }

    #[test]
    /// What: Verify `search_official` graceful degradation when fuzzy-search feature is disabled.
    ///
    /// Inputs:
    /// - Query with fuzzy=true but feature not available.
    ///
    /// Output:
    /// - Falls back to substring matching.
    ///
    /// Details:
    /// - Tests graceful degradation when fuzzy-search feature is not enabled.
    #[cfg(not(feature = "fuzzy-search"))]
    fn search_official_fuzzy_fallback() {
        let index = create_test_index();
        // When fuzzy-search is not available, fuzzy=true should fall back to substring
        let results = search_official(&index, "rip", true);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].package.name, "ripgrep");
    }

    #[test]
    /// What: Verify `all_official` returns all packages.
    ///
    /// Inputs:
    /// - Index with multiple packages.
    ///
    /// Output:
    /// - Vector containing all packages from index.
    ///
    /// Details:
    /// - Tests that all packages are returned in correct order.
    fn all_official_returns_all_packages() {
        let index = create_test_index();
        let all = all_official(&index);
        assert_eq!(all.len(), 3);

        let names: Vec<String> = all.iter().map(|p| p.name.clone()).collect();
        assert!(names.contains(&"ripgrep".to_string()));
        assert!(names.contains(&"vim".to_string()));
        assert!(names.contains(&"pacman".to_string()));
    }

    #[test]
    /// What: Verify `all_official` returns empty vector for empty index.
    ///
    /// Inputs:
    /// - Empty index.
    ///
    /// Output:
    /// - Empty vector.
    ///
    /// Details:
    /// - Tests that empty index returns empty results.
    fn all_official_empty_index() {
        let index = OfficialIndex::default();
        let all = all_official(&index);
        assert!(
            all.is_empty(),
            "all_official result should be empty, got {all:?}"
        );
    }
    #[test]
    /// What: Substring search is case-insensitive, including non-ASCII names (SON-10 pin).
    ///
    /// Inputs:
    /// - `RipGrep`, `ripgrep-all`, `Vim`, `pkg-ö`; queries `RIP`, `rip`, `ö`, `Ö`.
    ///
    /// Output:
    /// - The literal name lists below, equal to the output before the query was lowercased once.
    ///
    /// Details:
    /// - Pins behavior across hoisting `query.to_lowercase()` out of the loop.
    fn substring_search_mixed_case_unchanged() {
        let index = OfficialIndex::from_packages(
            ["RipGrep", "ripgrep-all", "Vim", "pkg-ö"]
                .into_iter()
                .map(|name| OfficialPackage {
                    name: name.to_string(),
                    repo: "extra".to_string(),
                    arch: "x86_64".to_string(),
                    version: "1-1".to_string(),
                    description: String::new(),
                })
                .collect(),
        );
        let names = |query: &str| {
            search_official(&index, query, false)
                .into_iter()
                .map(|result| result.package.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("RIP"), ["RipGrep", "ripgrep-all"]);
        assert_eq!(names("rip"), ["RipGrep", "ripgrep-all"]);
        assert_eq!(names("ö"), ["pkg-ö"]);
        assert_eq!(names("Ö"), ["pkg-ö"]);
        assert_eq!(names("vIm"), ["Vim"]);
    }

    #[cfg(feature = "fuzzy-search")]
    #[test]
    /// What: ASCII subsequence pre-filter preserves exact smart-case and Unicode fuzzy scores.
    ///
    /// Inputs:
    /// - Mixed-case ASCII and Unicode package names queried with lowercase, uppercase, and
    ///   Unicode patterns.
    ///
    /// Output:
    /// - Results match direct `SkimMatcherV2` scoring and tie-breaking.
    ///
    /// Details:
    /// - Guards the pre-filter against rejecting valid fuzzy matches.
    fn fuzzy_prefilter_matches_direct_skim_scorer() {
        use fuzzy_matcher::FuzzyMatcher;
        let index = OfficialIndex::from_packages(
            ["RipGrep", "ripgrep-all", "rg", "pkg-ö-tool", "vim"]
                .into_iter()
                .map(|name| OfficialPackage {
                    name: name.to_string(),
                    repo: "extra".to_string(),
                    arch: "x86_64".to_string(),
                    version: "1-1".to_string(),
                    description: String::new(),
                })
                .collect(),
        );
        let matcher = fuzzy_matcher::skim::SkimMatcherV2::default();
        for query in ["rg", "RG", "Rg", "ö", "Ö", "zz"] {
            let actual: Vec<(String, Option<i64>)> = search_official(&index, query, true)
                .into_iter()
                .map(|r| (r.package.name, r.fuzzy_score))
                .collect();
            let mut expected: Vec<(String, Option<i64>)> = index
                .pkgs
                .iter()
                .filter_map(|p| {
                    matcher
                        .fuzzy_match(&p.name, query)
                        .map(|s| (p.name.clone(), Some(s)))
                })
                .collect();
            expected.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            assert_eq!(actual, expected, "query {query:?}");
        }
    }

    #[test]
    /// What: Queries around the scan limit match like `str::contains`.
    ///
    /// Inputs:
    /// - Queries of 64 and 65 bytes, present and absent, in upper case.
    ///
    /// Output:
    /// - Only the package that contains the query.
    ///
    /// Details:
    /// - Longer queries leave the byte scan, whose time grows with the query length.
    fn long_queries_match_like_short_ones() {
        let name = "a".repeat(80) + "b";
        let index = OfficialIndex::from_packages(vec![OfficialPackage {
            name,
            repo: "extra".to_string(),
            arch: "x86_64".to_string(),
            version: "1-1".to_string(),
            description: String::new(),
        }]);
        for length in [MAX_SCANNED_QUERY_BYTES, MAX_SCANNED_QUERY_BYTES + 1] {
            let present = "A".repeat(length - 1) + "B";
            let absent = "A".repeat(length - 1) + "C";
            assert_eq!(search_official(&index, &present, false).len(), 1);
            assert!(search_official(&index, &absent, false).is_empty());
        }
    }
}
