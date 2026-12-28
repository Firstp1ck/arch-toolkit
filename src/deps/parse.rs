//! Parsing utilities for dependency specifications.
//!
//! This module provides functions to parse:
//! - Dependency specification strings (e.g., "python>=3.12")
//! - Pacman -Si output for dependencies and conflicts

use std::collections::HashSet;

use crate::types::DependencySpec;

/// English labels that indicate the "Depends On" field in pacman output.
/// Hardcoded to avoid i18n dependencies.
const DEPENDS_LABELS: &[&str] = &["Depends On"];

/// Labels that indicate "None" (no dependencies/conflicts).
const NONE_LABELS: &[&str] = &["None"];

/// Labels that indicate the "Conflicts With" field in pacman output.
const CONFLICTS_LABELS: &[&str] = &["Conflicts With"];

/// Label of the optional dependency field in pacman and helper `-Si`/`-Qi` output.
const OPTDEPENDS_LABEL: &str = "Optional Deps";

/// Suffix pacman appends to an installed optional dependency.
const INSTALLED_SUFFIX: &str = "[installed]";

/// What: Split a dependency specification into name and version requirement.
///
/// Inputs:
/// - `spec`: Dependency string from pacman (e.g., "python>=3.12", "glibc").
///
/// Output:
/// - Returns `DependencySpec` with name and `version_req` fields.
///
/// Details:
/// - Searches for version operators in precedence order: <=, >=, =, <, >
/// - Returns empty `version_req` when no operator is present.
/// - Trims whitespace from both name and version.
///
/// # Examples
///
/// ```
/// use arch_toolkit::deps::parse_dep_spec;
///
/// let spec = parse_dep_spec("python>=3.12");
/// assert_eq!(spec.name, "python");
/// assert_eq!(spec.version_req, ">=3.12");
///
/// let spec = parse_dep_spec("glibc");
/// assert_eq!(spec.name, "glibc");
/// assert!(spec.version_req.is_empty());
/// ```
#[must_use]
pub fn parse_dep_spec(spec: &str) -> DependencySpec {
    let (name, version_req) = parse_dep_spec_parts(spec);
    DependencySpec {
        name: name.to_string(),
        version_req: version_req.to_string(),
    }
}

/// What: Split a dependency specification into borrowed `(name, version_req)` slices.
///
/// Inputs:
/// - `spec`: Dependency string (e.g., `"python>=3.12"`, `"glibc"`).
///
/// Output:
/// - Trimmed `(name, version_req)` pair using operator precedence `<=`, `>=`, `=`, `<`, `>`.
///
/// Details:
/// - Scans the byte slice once instead of five sequential `.find()` passes while keeping
///   the exact precedence order of [`parse_dep_spec`].
pub(super) fn parse_dep_spec_parts(spec: &str) -> (&str, &str) {
    let bytes = spec.as_bytes();
    let mut greater_eq_at: Option<usize> = None;
    let mut equal_at: Option<usize> = None;
    let mut less_at: Option<usize> = None;
    let mut greater_at: Option<usize> = None;
    let len = bytes.len();

    let mut i = 0;
    while i < len {
        match bytes[i] {
            b'<' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    return (spec[..i].trim(), spec[i..].trim());
                }
                if less_at.is_none() {
                    less_at = Some(i);
                }
            }
            b'>' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    if greater_eq_at.is_none() {
                        greater_eq_at = Some(i);
                    }
                    // why: `>=` has higher precedence than `=`, so skipping past `=` is safe.
                    i += 1;
                } else if greater_at.is_none() {
                    greater_at = Some(i);
                }
            }
            b'=' if equal_at.is_none() => {
                equal_at = Some(i);
            }
            _ => {}
        }
        i += 1;
    }

    greater_eq_at
        .or(equal_at)
        .or(less_at)
        .or(greater_at)
        .map_or_else(
            || (spec.trim(), ""),
            |pos| (spec[..pos].trim(), spec[pos..].trim()),
        )
}

/// What: Check if a token is a dependency with valid pacman package-name syntax.
///
/// Inputs:
/// - `token`: A whitespace-separated token from pacman output, such as `python>=3.12`.
///
/// Output:
/// - Returns `true` if the token's name is a valid package name.
///
/// Details:
/// - Filters out .so files (virtual packages).
/// - The name (text before any version operator) must be non-empty, ASCII, use only
///   `A-Z a-z 0-9 @ . _ + -`, and not start with `-` or `.`, as in makepkg's
///   `lint_one_pkgname`. Real short names such as `r`, `at` and `which` are accepted.
/// - When an operator is present, the version after it must be non-empty.
fn is_valid_package_token(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }

    // Filter out .so files (virtual packages) without allocating.
    let bytes = token.as_bytes();
    if bytes.len() >= 3 && bytes[bytes.len() - 3..].eq_ignore_ascii_case(b".so") {
        return false;
    }
    if bytes.windows(4).any(|w| {
        w[0] == b'.'
            && w[1].eq_ignore_ascii_case(&b's')
            && w[2].eq_ignore_ascii_case(&b'o')
            && matches!(w[3], b'.' | b'=')
    }) {
        return false;
    }

    let (name, version_req) = parse_dep_spec_parts(token);
    if !version_req.is_empty() && version_req.trim_start_matches(['<', '>', '=']).is_empty() {
        return false;
    }
    is_valid_package_name(name)
}

/// What: Check pacman package-name syntax.
///
/// Inputs:
/// - `name`: Package name without a version requirement.
///
/// Output:
/// - `true` when the name is non-empty, uses only `A-Z a-z 0-9 @ . _ + -` and does not start
///   with `-` or `.`.
///
/// Details:
/// - Reference: makepkg `lint_pkgbuild/pkgname.sh` (`lint_one_pkgname`).
fn is_valid_package_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '.'])
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"@._+-".contains(&byte))
}

/// What: Value of a pacman info field when the line is that field.
///
/// Inputs:
/// - `line`: One line of `pacman -Si`/`-Qi` output.
/// - `label`: Field label such as `Depends On`.
///
/// Output:
/// - The trimmed text after `:`, or `None` when the line is not the field.
///
/// Details:
/// - The line must start with `label`, followed by optional spaces or tabs and `:`. A label
///   mentioned elsewhere, such as in a `Description`, does not match.
fn field_value<'a>(line: &'a str, label: &str) -> Option<&'a str> {
    line.strip_prefix(label)?
        .trim_start_matches([' ', '\t'])
        .strip_prefix(':')
        .map(str::trim)
}

/// What: Collect continuation lines for a pacman -Si field.
///
/// Inputs:
/// - `lines`: All lines from the pacman output
/// - `start_index`: Index of the field line (e.g., "Depends On")
/// - `field_value`: Initial value after the colon on the field line
///
/// Output:
/// - Returns concatenated string with all continuation lines appended
///
/// Details:
/// - Continuation lines are indented and don't have field names
/// - Stops when hitting a new field, empty line, or non-continuation line
fn collect_continuation_lines(lines: &[&str], start_index: usize, field_value: &str) -> String {
    let mut result = field_value.to_string();

    for continuation_line in lines.iter().skip(start_index + 1) {
        // Stop if we hit an empty line
        if continuation_line.trim().is_empty() {
            break;
        }

        // Check if this is a continuation line (starts with whitespace, no field name)
        let trimmed = continuation_line.trim_start();
        if continuation_line.starts_with(char::is_whitespace) {
            // This is a continuation line - append it
            result.push(' ');
            result.push_str(trimmed);
        } else if trimmed.contains(':') && !trimmed.starts_with(char::is_whitespace) {
            // This is a new field, stop collecting
            break;
        } else {
            // Not a continuation, stop
            break;
        }
    }

    result
}

/// What: Extract dependency specifications from pacman -Si "Depends On" field.
///
/// Inputs:
/// - `text`: Raw stdout from `pacman -Si` for a package.
///
/// Output:
/// - Returns vector of dependency specification strings (without .so virtual packages).
///
/// Details:
/// - Scans for the line starting with "Depends On", optional spaces and `:`
/// - Handles multi-line dependencies (continuation lines are indented)
/// - Splits dependencies on whitespace
/// - Filters out .so virtual packages
/// - Filters out tokens without valid pacman package-name syntax
/// - Deduplicates dependencies (returns unique list)
/// - Returns empty vector if no dependencies or "None"
///
/// # Examples
///
/// ```
/// use arch_toolkit::deps::parse_pacman_si_deps;
///
/// let output = "Name            : firefox\nDepends On      : glibc gtk3 python>=3.10\n";
/// let deps = parse_pacman_si_deps(output);
/// assert_eq!(deps, vec!["glibc", "gtk3", "python>=3.10"]);
///
/// let output = "Name            : base\nDepends On      : None\n";
/// let deps = parse_pacman_si_deps(output);
/// assert!(deps.is_empty());
/// ```
#[must_use]
pub fn parse_pacman_si_deps(text: &str) -> Vec<String> {
    whitespace_field_deps(text, DEPENDS_LABELS)
}

/// What: Dependency tokens of a whitespace-separated pacman info field.
///
/// Inputs:
/// - `text`: Raw `-Si`/`-Qi` output.
/// - `labels`: Accepted field labels.
///
/// Output:
/// - Valid, deduplicated tokens of the first matching field; empty for `None` or no field.
///
/// Details:
/// - Shared by `Depends On`, `Make Deps` and `Check Deps`.
fn whitespace_field_deps(text: &str, labels: &[&str]) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();

    for (i, line) in lines.iter().enumerate() {
        if let Some(initial_value) = labels.iter().find_map(|label| field_value(line, label)) {
            // Collect continuation lines (indented lines without field names)
            let deps_str = collect_continuation_lines(&lines, i, initial_value);

            // Check for "None" equivalent
            let deps_str_trimmed = deps_str.trim();
            if deps_str_trimmed.is_empty()
                || NONE_LABELS
                    .iter()
                    .any(|label| deps_str_trimmed.eq_ignore_ascii_case(label))
            {
                return Vec::new();
            }

            // Split, filter, deduplicate, and collect
            let mut seen = HashSet::new();
            return deps_str_trimmed
                .split_whitespace()
                .map(str::trim)
                .filter(|s| is_valid_package_token(s))
                .filter_map(|s| {
                    // Deduplicate: only add if not seen before
                    if seen.insert(s) {
                        Some(s.to_string())
                    } else {
                        None
                    }
                })
                .collect();
        }
    }
    Vec::new()
}

/// What: Extract the dependency tokens of a whitespace-separated info field.
///
/// Inputs:
/// - `text`: Raw `-Si` output.
/// - `label`: Field label such as `Make Deps` or `Check Deps`.
///
/// Output:
/// - Valid, deduplicated dependency specs; empty when the field is absent or `None`.
///
/// Details:
/// - paru and yay print `Make Deps` and `Check Deps` for AUR packages; pacman's own `-Si` does
///   not. Same token rules as [`parse_pacman_si_deps`].
pub fn parse_pacman_si_field_deps(text: &str, label: &str) -> Vec<String> {
    whitespace_field_deps(text, &[label])
}

/// What: Extract optional dependency specs from the `Optional Deps` field.
///
/// Inputs:
/// - `text`: Raw `-Si`/`-Qi` output.
///
/// Output:
/// - Deduplicated dependency specs such as `gd` or `perl`, in field order.
///
/// Details:
/// - Each line (field line and indented continuation lines) is one entry
///   `name: description`, optionally ending in ` [installed]`. The spec is the text before the
///   first `:` followed by whitespace ([`optdepend_spec`]). `None` and invalid names are dropped.
pub fn parse_pacman_si_optdeps(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let Some(index) = lines
        .iter()
        .position(|line| field_value(line, OPTDEPENDS_LABEL).is_some())
    else {
        return Vec::new();
    };
    let first = field_value(lines[index], OPTDEPENDS_LABEL).unwrap_or_default();
    let continuation = lines[index + 1..]
        .iter()
        .take_while(|line| line.starts_with(char::is_whitespace) && !line.trim().is_empty())
        .map(|line| line.trim());
    let mut seen = HashSet::new();
    std::iter::once(first)
        .chain(continuation)
        .map(|entry| {
            let entry = entry.trim();
            optdepend_spec(entry.strip_suffix(INSTALLED_SUFFIX).unwrap_or(entry))
        })
        .filter(|spec| {
            !NONE_LABELS
                .iter()
                .any(|none| spec.eq_ignore_ascii_case(none))
        })
        .filter(|spec| is_valid_package_token(spec))
        .filter(|spec| seen.insert(*spec))
        .map(ToString::to_string)
        .collect()
}

/// What: The package specification of an optional dependency entry.
///
/// Inputs:
/// - `entry`: Optional dependency entry such as `cups: printing support`.
///
/// Output:
/// - The trimmed text before the first `:` that is followed by whitespace, or the whole
///   trimmed entry.
///
/// Details:
/// - Same delimiter as makepkg (`${optdepend%%:[[:space:]]*}`), so an epoch in
///   `foo>=1:2.0` stays part of the requirement. Shared by the graph resolver, PKGBUILD
///   fallback and `Optional Deps` parsing.
pub fn optdepend_spec(entry: &str) -> &str {
    entry
        .char_indices()
        .find(|&(index, character)| {
            character == ':'
                && entry[index + 1..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace)
        })
        .map_or(entry, |(index, _)| &entry[..index])
        .trim()
}

/// What: Extract conflict specifications from pacman -Si "Conflicts With" field.
///
/// Inputs:
/// - `text`: Raw stdout from `pacman -Si` for a package.
///
/// Output:
/// - Returns vector of package names that conflict (without version constraints).
///
/// Details:
/// - Scans for the line starting with "Conflicts With", optional spaces and `:`
/// - Handles multi-line conflicts (continuation lines are indented)
/// - Splits conflicts on whitespace
/// - Removes version constraints from package names
/// - Filters out .so virtual packages and invalid tokens
/// - Deduplicates conflicts (returns unique list)
/// - Returns empty vector if no conflicts or "None"
///
/// # Examples
///
/// ```
/// use arch_toolkit::deps::parse_pacman_si_conflicts;
///
/// let output = "Name            : vim\nConflicts With : gvim vi\n";
/// let conflicts = parse_pacman_si_conflicts(output);
/// assert_eq!(conflicts, vec!["gvim", "vi"]);
///
/// let output = "Name            : base\nConflicts With : None\n";
/// let conflicts = parse_pacman_si_conflicts(output);
/// assert!(conflicts.is_empty());
/// ```
#[must_use]
pub fn parse_pacman_si_conflicts(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    parse_pacman_si_conflict_specs(text)
        .into_iter()
        .map(|spec| parse_dep_spec(&spec).name)
        .filter(|name| seen.insert(name.clone()))
        .collect()
}

/// What: Locate the value of the "Conflicts With" field in `pacman -Si`/`-Qi` output.
///
/// Inputs:
/// - `text`: Raw pacman info output.
///
/// Output:
/// - `Some(value)` with continuation lines joined; `None` when the field is absent, empty or
///   a "None" equivalent.
///
/// Details:
/// - Shared by the name-only and full-spec conflict parsers.
fn conflicts_field_value(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if let Some(initial_value) = CONFLICTS_LABELS
            .iter()
            .find_map(|label| field_value(line, label))
        {
            // Collect continuation lines (indented lines without field names)
            let conflicts_str = collect_continuation_lines(&lines, i, initial_value);

            // Check for "None" equivalent
            let conflicts_str_trimmed = conflicts_str.trim();
            if conflicts_str_trimmed.is_empty()
                || NONE_LABELS
                    .iter()
                    .any(|label| conflicts_str_trimmed.eq_ignore_ascii_case(label))
            {
                return None;
            }
            return Some(conflicts_str_trimmed.to_string());
        }
    }
    None
}

/// What: Extract full conflict specs (with version constraints) from pacman info output.
///
/// Inputs:
/// - `text`: Raw stdout from `pacman -Si`/`-Qi` (or a helper's `-Si`).
///
/// Output:
/// - Specs such as `foo<1` or `bar`, deduplicated by full spec, in field order.
///
/// Details:
/// - Applies the same token filter as [`parse_pacman_si_conflicts`], which maps these specs
///   to names; versioned conflicts are evaluated by `DependencyResolver::resolve`.
pub fn parse_pacman_si_conflict_specs(text: &str) -> Vec<String> {
    let Some(value) = conflicts_field_value(text) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    value
        .split_whitespace()
        .filter(|token| is_valid_package_token(token))
        .map(ToString::to_string)
        .filter(|spec| seen.insert(spec.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What: `Optional Deps` parsing on the host `pacman -Si glibc` format.
    ///
    /// Inputs:
    /// - Two optional deps, one marked `[installed]`; a `None` field; no field.
    ///
    /// Output:
    /// - `["gd", "perl"]`, then empty lists.
    ///
    /// Details:
    /// - Reference: `Optional Deps   : gd: for memusagestat` / `perl: for mtrace`.
    #[test]
    fn optdeps_parse_glibc_record() {
        let text = "Name            : glibc\nOptional Deps   : gd: for memusagestat\n                  perl: for mtrace [installed]\nRequired By     : None\n";
        assert_eq!(parse_pacman_si_optdeps(text), ["gd", "perl"]);
        assert_eq!(
            parse_pacman_si_optdeps("Optional Deps   : None\n"),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_pacman_si_optdeps("Depends On      : glibc\n"),
            Vec::<String>::new()
        );
    }

    /// What: Optional dependency specs keep versions, drop descriptions and duplicates.
    ///
    /// Inputs:
    /// - Entries with an epoch requirement, no description and a repeat.
    ///
    /// Output:
    /// - `["foo>=1:2.0", "bar"]`.
    ///
    /// Details:
    /// - The epoch colon is not followed by whitespace, so it is not a description delimiter.
    #[test]
    fn optdeps_keep_epoch_requirement() {
        let text = "Optional Deps   : foo>=1:2.0: newer foo\n                  bar\n                  bar: again\n";
        assert_eq!(parse_pacman_si_optdeps(text), ["foo>=1:2.0", "bar"]);
    }

    /// What: Helper `Make Deps` / `Check Deps` fields parse like `Depends On`.
    ///
    /// Inputs:
    /// - paru-style record.
    ///
    /// Output:
    /// - Field tokens; absent field gives an empty list.
    ///
    /// Details:
    /// - None.
    #[test]
    fn field_deps_parse_helper_fields() {
        let text =
            "Name            : aurx\nMake Deps       : cmake ninja\nCheck Deps      : None\n";
        assert_eq!(
            parse_pacman_si_field_deps(text, "Make Deps"),
            ["cmake", "ninja"]
        );
        assert_eq!(
            parse_pacman_si_field_deps(text, "Check Deps"),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_pacman_si_field_deps("Name : x\n", "Make Deps"),
            Vec::<String>::new()
        );
    }

    /// What: Full conflict specs keep version constraints; the name parser is unchanged.
    ///
    /// Inputs:
    /// - `Conflicts With : foo<1 bar baz>=2 foo<1`.
    ///
    /// Output:
    /// - Specs `["foo<1", "bar", "baz>=2"]`; names `["foo", "bar", "baz"]`.
    ///
    /// Details:
    /// - AST-13 regression for the shared field locator.
    #[test]
    fn ast13_conflict_specs_keep_constraints() {
        let text = "Conflicts With : foo<1 bar baz>=2 foo<1\n";
        assert_eq!(
            parse_pacman_si_conflict_specs(text),
            vec!["foo<1", "bar", "baz>=2"]
        );
        assert_eq!(parse_pacman_si_conflicts(text), vec!["foo", "bar", "baz"]);
        assert_eq!(
            parse_pacman_si_conflict_specs("Conflicts With : foo<1 foo>2\n"),
            vec!["foo<1", "foo>2"]
        );
        assert_eq!(
            parse_pacman_si_conflicts("Conflicts With : foo<1 foo>2\n"),
            vec!["foo"]
        );
        assert_eq!(
            parse_pacman_si_conflict_specs("Conflicts With : None\n"),
            Vec::<String>::new()
        );
    }

    // === parse_dep_spec tests ===

    #[test]
    fn parse_dep_spec_no_version() {
        let spec = parse_dep_spec("glibc");
        assert_eq!(spec.name, "glibc");
        assert_eq!(spec.version_req, "");
        assert!(!spec.has_version_req());
    }

    #[test]
    fn parse_dep_spec_greater_equal() {
        let spec = parse_dep_spec("python>=3.12");
        assert_eq!(spec.name, "python");
        assert_eq!(spec.version_req, ">=3.12");
    }

    #[test]
    fn parse_dep_spec_less_equal() {
        let spec = parse_dep_spec("openssl<=1.1.1");
        assert_eq!(spec.name, "openssl");
        assert_eq!(spec.version_req, "<=1.1.1");
    }

    #[test]
    fn parse_dep_spec_equal() {
        let spec = parse_dep_spec("firefox=121.0");
        assert_eq!(spec.name, "firefox");
        assert_eq!(spec.version_req, "=121.0");
    }

    #[test]
    fn parse_dep_spec_greater() {
        let spec = parse_dep_spec("rust>1.70");
        assert_eq!(spec.name, "rust");
        assert_eq!(spec.version_req, ">1.70");
    }

    #[test]
    fn parse_dep_spec_less() {
        let spec = parse_dep_spec("cmake<4.0");
        assert_eq!(spec.name, "cmake");
        assert_eq!(spec.version_req, "<4.0");
    }

    #[test]
    fn parse_dep_spec_with_whitespace() {
        let spec = parse_dep_spec("  python >= 3.12  ");
        assert_eq!(spec.name, "python");
        assert_eq!(spec.version_req, ">= 3.12");
    }

    #[test]
    fn parse_dep_spec_complex_version() {
        let spec = parse_dep_spec("qt5-base>=5.15.10-1");
        assert_eq!(spec.name, "qt5-base");
        assert_eq!(spec.version_req, ">=5.15.10-1");
    }

    // === is_valid_package_token tests ===

    #[test]
    fn is_valid_package_token_valid() {
        assert!(is_valid_package_token("glibc"));
        assert!(is_valid_package_token("qt5-base"));
        assert!(is_valid_package_token("python3"));
        assert!(is_valid_package_token("lib32-glibc"));
    }

    #[test]
    fn is_valid_package_token_so_files() {
        assert!(!is_valid_package_token("libedit.so"));
        assert!(!is_valid_package_token("libgit2.so.1"));
        assert!(!is_valid_package_token("libfoo.so=0-64"));
    }

    /// What: Real package names that are also English words or one letter are kept.
    ///
    /// Inputs:
    /// - `which`, `at`, `r`, `for`.
    ///
    /// Output:
    /// - All valid.
    ///
    /// Details:
    /// - Reference: makepkg `lint_one_pkgname` accepts them; `extra/r`, `extra/at` and
    ///   `core/which` exist.
    #[test]
    fn is_valid_package_token_accepts_real_short_names() {
        assert!(is_valid_package_token("which"));
        assert!(is_valid_package_token("at"));
        assert!(is_valid_package_token("r"));
        assert!(is_valid_package_token("for"));
    }

    /// What: Empty tokens are invalid; a one-letter name is valid.
    ///
    /// Inputs:
    /// - `""`, `"a"`.
    ///
    /// Output:
    /// - `false`, `true`.
    ///
    /// Details:
    /// - makepkg `lint_one_pkgname` has no minimum length beyond non-empty.
    #[test]
    fn is_valid_package_token_short() {
        assert!(is_valid_package_token("a"));
        assert!(!is_valid_package_token(""));
    }

    /// What: Real short names on a `Depends On` line are kept.
    ///
    /// Inputs:
    /// - `Depends On      : which glibc at r`.
    ///
    /// Output:
    /// - `[which, glibc, at, r]`.
    ///
    /// Details:
    /// - AST-20 reproduction; pacman's own field (`pacman -Si r` is `extra/r`).
    #[test]
    fn ast20_real_names_kept() {
        assert_eq!(
            parse_pacman_si_deps("Depends On      : which glibc at r\n"),
            vec!["which", "glibc", "at", "r"]
        );
    }

    /// What: A `Description` line mentioning "Depends On" is not the field.
    ///
    /// Inputs:
    /// - `Description     : Depends On nothing` then `Depends On      : glibc`.
    ///
    /// Output:
    /// - `[glibc]`.
    ///
    /// Details:
    /// - AST-20 control: the label must start the line.
    #[test]
    fn ast20_description_line_is_not_the_field() {
        assert_eq!(
            parse_pacman_si_deps("Description     : Depends On nothing\nDepends On      : glibc\n"),
            vec!["glibc"]
        );
        assert_eq!(
            parse_pacman_si_conflicts(
                "Description     : Conflicts With nothing\nConflicts With  : vi\n"
            ),
            vec!["vi"]
        );
    }

    /// What: Tokens that break pacman's name syntax are dropped.
    ///
    /// Inputs:
    /// - `-x .y café ok>=1 bad>= libfoo.so`.
    ///
    /// Output:
    /// - `[ok>=1]`.
    ///
    /// Details:
    /// - AST-20 reproduction; makepkg `lint_one_pkgname` (no leading `-`/`.`, ASCII
    ///   `[A-Za-z0-9@._+-]`) plus a non-empty version after an operator.
    #[test]
    fn ast20_invalid_syntax_dropped() {
        assert_eq!(
            parse_pacman_si_deps("Depends On      : -x .y caf\u{e9} ok>=1 bad>= libfoo.so\n"),
            vec!["ok>=1"]
        );
    }

    #[test]
    fn is_valid_package_token_invalid_start() {
        assert!(!is_valid_package_token("(test)"));
        assert!(!is_valid_package_token("[optional]"));
    }

    #[test]
    fn is_valid_package_token_colon_ending() {
        assert!(!is_valid_package_token("error:"));
    }

    // === parse_pacman_si_deps tests ===

    #[test]
    fn parse_pacman_si_deps_basic() {
        let text = "Name            : firefox\nDepends On      : glibc gtk3 nss\n";
        let deps = parse_pacman_si_deps(text);
        assert_eq!(deps.len(), 3);
        assert!(deps.contains(&"glibc".to_string()));
        assert!(deps.contains(&"gtk3".to_string()));
        assert!(deps.contains(&"nss".to_string()));
    }

    #[test]
    fn parse_pacman_si_deps_with_versions() {
        let text = "Depends On      : python>=3.10 rust>=1.70\n";
        let deps = parse_pacman_si_deps(text);
        assert_eq!(deps.len(), 2);
        assert!(deps.contains(&"python>=3.10".to_string()));
        assert!(deps.contains(&"rust>=1.70".to_string()));
    }

    #[test]
    fn parse_pacman_si_deps_none() {
        let text = "Depends On      : None\n";
        let deps = parse_pacman_si_deps(text);
        assert!(
            deps.is_empty(),
            "dependencies should be empty, got {deps:?}"
        );
    }

    #[test]
    fn parse_pacman_si_deps_empty() {
        let text = "Depends On      :\n";
        let deps = parse_pacman_si_deps(text);
        assert!(
            deps.is_empty(),
            "dependencies should be empty, got {deps:?}"
        );
    }

    #[test]
    fn parse_pacman_si_deps_filters_so() {
        let text = "Depends On      : glibc libedit.so libgit2.so.1 nss\n";
        let deps = parse_pacman_si_deps(text);
        assert_eq!(deps.len(), 2);
        assert!(deps.contains(&"glibc".to_string()));
        assert!(deps.contains(&"nss".to_string()));
    }

    #[test]
    fn parse_pacman_si_deps_no_depends_line() {
        let text = "Name            : firefox\nVersion         : 121.0\n";
        let deps = parse_pacman_si_deps(text);
        assert!(
            deps.is_empty(),
            "dependencies should be empty, got {deps:?}"
        );
    }

    #[test]
    fn parse_pacman_si_deps_deduplicates() {
        let text = "Depends On      : glibc gtk3 glibc nss gtk3\n";
        let deps = parse_pacman_si_deps(text);
        assert_eq!(deps.len(), 3, "Should deduplicate dependencies");
        assert!(deps.contains(&"glibc".to_string()));
        assert!(deps.contains(&"gtk3".to_string()));
        assert!(deps.contains(&"nss".to_string()));
    }

    #[test]
    fn parse_pacman_si_deps_multiline() {
        let text = "Name            : firefox\nDepends On      : glibc gtk3 libpulse nss\n                  libxt libxss libxcomposite\n                  libx11 libxcb\n";
        let deps = parse_pacman_si_deps(text);
        assert_eq!(deps.len(), 9);
        assert!(deps.contains(&"glibc".to_string()));
        assert!(deps.contains(&"gtk3".to_string()));
        assert!(deps.contains(&"libpulse".to_string()));
        assert!(deps.contains(&"nss".to_string()));
        assert!(deps.contains(&"libxt".to_string()));
        assert!(deps.contains(&"libxss".to_string()));
        assert!(deps.contains(&"libxcomposite".to_string()));
        assert!(deps.contains(&"libx11".to_string()));
        assert!(deps.contains(&"libxcb".to_string()));
    }

    // === parse_pacman_si_conflicts tests ===

    #[test]
    fn parse_pacman_si_conflicts_basic() {
        let text = "Conflicts With  : conflicting-pkg1 conflicting-pkg2\n";
        let conflicts = parse_pacman_si_conflicts(text);
        assert_eq!(conflicts.len(), 2);
        assert!(conflicts.contains(&"conflicting-pkg1".to_string()));
        assert!(conflicts.contains(&"conflicting-pkg2".to_string()));
    }

    #[test]
    fn parse_pacman_si_conflicts_with_versions() {
        let text = "Conflicts With  : old-pkg<2.0 new-pkg>=3.0\n";
        let conflicts = parse_pacman_si_conflicts(text);
        assert_eq!(conflicts.len(), 2);
        assert!(conflicts.contains(&"old-pkg".to_string()));
        assert!(conflicts.contains(&"new-pkg".to_string()));
    }

    #[test]
    fn parse_pacman_si_conflicts_none() {
        let text = "Conflicts With  : None\n";
        let conflicts = parse_pacman_si_conflicts(text);
        assert!(
            conflicts.is_empty(),
            "conflicts should be empty, got {conflicts:?}"
        );
    }

    #[test]
    fn parse_pacman_si_conflicts_empty() {
        let text = "Conflicts With  :\n";
        let conflicts = parse_pacman_si_conflicts(text);
        assert!(
            conflicts.is_empty(),
            "conflicts should be empty, got {conflicts:?}"
        );
    }

    #[test]
    fn parse_pacman_si_conflicts_no_conflicts_line() {
        let text = "Name            : firefox\nVersion         : 121.0\n";
        let conflicts = parse_pacman_si_conflicts(text);
        assert!(
            conflicts.is_empty(),
            "conflicts should be empty, got {conflicts:?}"
        );
    }

    #[test]
    fn parse_pacman_si_conflicts_deduplicates() {
        let text = "Conflicts With  : pkg1 pkg2 pkg1 pkg3\n";
        let conflicts = parse_pacman_si_conflicts(text);
        assert_eq!(conflicts.len(), 3, "Should deduplicate conflicts");
        assert!(conflicts.contains(&"pkg1".to_string()));
        assert!(conflicts.contains(&"pkg2".to_string()));
        assert!(conflicts.contains(&"pkg3".to_string()));
    }
}
