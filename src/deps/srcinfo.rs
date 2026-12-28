//! Parser for AUR .SRCINFO files.
//!
//! This module provides functions for parsing .SRCINFO files, which are
//! machine-readable metadata files generated from PKGBUILD files for AUR packages.

use std::collections::{HashMap, HashSet};

use crate::deps::parse::parse_dep_spec_parts;
#[cfg(feature = "aur")]
use crate::error::Result;
use crate::types::dependency::{PackageDependencies, SrcinfoData};

#[cfg(feature = "aur")]
use crate::aur::utils::percent_encode;

/// Maximum accepted AUR `.SRCINFO` response body size in bytes.
#[cfg(feature = "aur")]
const MAX_AUR_SRCINFO_RESPONSE_BYTES: usize = 10 * 1024 * 1024;

/// What: Store one split-package output for graph-only `.SRCINFO` resolution.
///
/// Inputs:
/// - Package-output dependency, provider, conflict, and replacement fields.
///
/// Output:
/// - Retains a selected split package's metadata for the injected graph resolver.
///
/// Details:
/// - This internal projection keeps the legacy public `SrcinfoData` struct source-compatible while
///   preserving exact package-output ownership for graph traversal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SrcinfoPackage {
    /// Selected package output name.
    pub(super) name: String,
    /// Runtime dependency specifications.
    pub(super) depends: Vec<String>,
    /// Build dependency specifications.
    pub(super) makedepends: Vec<String>,
    /// Check dependency specifications.
    pub(super) checkdepends: Vec<String>,
    /// Optional dependency specifications.
    pub(super) optdepends: Vec<String>,
    /// Package and virtual conflict specifications.
    pub(super) conflicts: Vec<String>,
    /// Virtual provider specifications.
    pub(super) provides: Vec<String>,
    /// Replacement specifications.
    pub(super) replaces: Vec<String>,
}

/// What: Store graph-specific header and split-package `.SRCINFO` metadata.
///
/// Inputs:
/// - Package-base header fields and selected package-output projections.
///
/// Output:
/// - Supplies epoch/pkgver/pkgrel and split package metadata to graph resolution.
///
/// Details:
/// - This internal representation is separate from the legacy public aggregate parser output to
///   avoid breaking callers that construct `SrcinfoData` with a struct literal.
#[derive(Clone, Debug, Default)]
pub(super) struct GraphSrcinfoData {
    /// Package-base name.
    pub(super) pkgbase: String,
    /// Package epoch, if declared.
    pub(super) epoch: String,
    /// Package version.
    pub(super) pkgver: String,
    /// Package release.
    pub(super) pkgrel: String,
    /// Individual split-package outputs.
    pub(super) packages: Vec<SrcinfoPackage>,
}

/// What: Parse dependencies from .SRCINFO content.
///
/// Inputs:
/// - `srcinfo`: Raw .SRCINFO file content.
///
/// Output:
/// - Returns a tuple of (depends, makedepends, checkdepends, optdepends) vectors.
///
/// Details:
/// - Parses key-value pairs from .SRCINFO format.
/// - Handles array fields that can appear multiple times.
/// - Filters out virtual packages (.so files).
/// - Deduplicates dependencies (returns unique list).
/// - Handles architecture-specific dependencies (e.g., `depends_x86_64`).
/// - Aggregates every output and architecture; use [`parse_srcinfo_deps_for`] for one output.
#[must_use]
pub fn parse_srcinfo_deps(srcinfo: &str) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    let mut depends = Vec::new();
    let mut makedepends = Vec::new();
    let mut checkdepends = Vec::new();
    let mut optdepends = Vec::new();

    // Use HashSet<&str> for deduplication without cloning keys twice.
    let mut seen_depends: HashSet<&str> = HashSet::new();
    let mut seen_makedepends: HashSet<&str> = HashSet::new();
    let mut seen_checkdepends: HashSet<&str> = HashSet::new();
    let mut seen_optdepends: HashSet<&str> = HashSet::new();

    for line in srcinfo.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        // .SRCINFO format: key = value (tab-indented)
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            let base_key = key
                .find('_')
                .map_or(key, |underscore_pos| &key[..underscore_pos]);

            if !matches!(
                base_key,
                "depends" | "makedepends" | "checkdepends" | "optdepends"
            ) {
                continue;
            }
            let value = value.trim();
            if is_virtual_library(value) {
                continue;
            }

            match base_key {
                "depends" if seen_depends.insert(value) => depends.push(value.to_string()),
                "makedepends" if seen_makedepends.insert(value) => {
                    makedepends.push(value.to_string());
                }
                "checkdepends" if seen_checkdepends.insert(value) => {
                    checkdepends.push(value.to_string());
                }
                "optdepends" if seen_optdepends.insert(value) => optdepends.push(value.to_string()),
                _ => {}
            }
        }
    }

    (depends, makedepends, checkdepends, optdepends)
}

/// What: Dependencies of one split-package output of a `.SRCINFO` for one architecture.
///
/// Inputs:
/// - `srcinfo`: Raw `.SRCINFO` content, as written by `makepkg --printsrcinfo`.
/// - `pkgname`: The package output (`pkgname = …` section) to select.
/// - `arch`: pacman architecture name such as `"x86_64"` (see
///   [`host_architecture`](crate::deps::host_architecture)).
///
/// Output:
/// - The output's dependencies, or `None` when `pkgname` is empty or no `pkgname` section
///   has that name (the first matching section wins).
///
/// Details:
/// - Follows makepkg's packaging rule. For `depends` and `optdepends`, a field declared in the
///   output section (an empty `depends = ` line counts and clears it) replaces the pkgbase
///   value and the pkgbase `<field>_<arch>` value; the output's own `<field>_<arch>` is
///   appended. `makedepends` and `checkdepends` always come from pkgbase (`<field>` then
///   `<field>_<arch>`); lines for them in an output section are ignored.
/// - `arch` `""` or `"any"` uses no `<field>_<arch>` keys.
/// - Values keep first-seen order, are deduplicated, and empty values and shared-library
///   entries (`libfoo.so`, `libfoo.so=1-64`) are dropped, as in [`parse_srcinfo_deps`].
/// - Added in 0.4.0.
#[must_use]
pub fn parse_srcinfo_deps_for(
    srcinfo: &str,
    pkgname: &str,
    arch: &str,
) -> Option<PackageDependencies> {
    if pkgname.is_empty() {
        return None;
    }
    let (base, package) = split_target_section(srcinfo, pkgname)?;
    let family = |name: &str, overridable: bool| {
        effective_values_filtered(&base, &package, name, arch, overridable, true)
    };
    Some(PackageDependencies::new(
        family("depends", true),
        family("makedepends", false),
        family("checkdepends", false),
        family("optdepends", true),
    ))
}

/// What: Detect a shared-library dependency entry without allocating.
///
/// Inputs:
/// - `value`: Trimmed `.SRCINFO` value.
///
/// Output:
/// - `true` for values ending in `.so` or containing `.so.` or `.so=` (case-insensitive).
///
/// Details:
/// - The filter of the aggregate parsers since 0.3.0; the graph keeps such entries.
/// - No non-ASCII character lowercases to `.`, `s`, `o`, or `=`, so scanning ASCII bytes
///   matches `to_lowercase()` identically without allocating a `String`.
fn is_virtual_library(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() >= 3 && bytes[bytes.len() - 3..].eq_ignore_ascii_case(b".so") {
        return true;
    }
    bytes.windows(4).any(|w| {
        w[0] == b'.'
            && w[1].eq_ignore_ascii_case(&b's')
            && w[2].eq_ignore_ascii_case(&b'o')
            && matches!(w[3], b'.' | b'=')
    })
}

/// What: One `.SRCINFO` section: the pkgbase header or one `pkgname` output.
///
/// Inputs:
/// - Built by [`split_sections`].
///
/// Output:
/// - The section name and its values per exact key.
///
/// Details:
/// - Keys are stored unchanged (`depends_x86_64` stays separate from `depends`), and empty
///   values are kept, so "declares a field" is `fields.contains_key(key)`.
#[derive(Default)]
struct SrcinfoSection<'a> {
    /// `pkgname` value; empty for the pkgbase section.
    name: &'a str,
    /// Values per key in source order.
    fields: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> SrcinfoSection<'a> {
    /// What: Values of one key.
    ///
    /// Inputs:
    /// - `key`: Exact key such as `depends` or `depends_x86_64`.
    ///
    /// Output:
    /// - The values, or an empty slice when the key is not declared.
    ///
    /// Details:
    /// - Use `fields.contains_key` to tell "declared empty" from "not declared".
    fn values(&self, key: &str) -> &[&'a str] {
        self.fields.get(key).map_or(&[], Vec::as_slice)
    }

    /// What: Values of an optional key.
    ///
    /// Inputs:
    /// - `key`: Exact key, or `None`.
    ///
    /// Output:
    /// - The values, or an empty slice for `None` or an undeclared key.
    ///
    /// Details:
    /// - Used for the `<field>_<arch>` key, which is `None` for `""` and `"any"`.
    fn optional_values(&self, key: Option<&str>) -> &[&'a str] {
        key.map_or(&[], |key| self.values(key))
    }
}

/// What: Split `.SRCINFO` text into the pkgbase section and the output sections.
///
/// Inputs:
/// - `text`: Raw `.SRCINFO` content.
///
/// Output:
/// - The pkgbase section and one section per `pkgname = …` line, in source order.
///
/// Details:
/// - Lines are trimmed; empty, `#` and `=`-less lines are skipped; key and value are trimmed.
/// - Lines before the first `pkgname` belong to pkgbase; `pkgbase` lines start no section.
fn split_sections(text: &str) -> (SrcinfoSection<'_>, Vec<SrcinfoSection<'_>>) {
    let mut base = SrcinfoSection::default();
    let mut packages: Vec<SrcinfoSection<'_>> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (raw_key.trim(), raw_value.trim());
        if key == "pkgname" {
            packages.push(SrcinfoSection {
                name: value,
                fields: HashMap::new(),
            });
            continue;
        }
        let section = packages.last_mut().unwrap_or(&mut base);
        section.fields.entry(key).or_default().push(value);
    }
    (base, packages)
}

/// What: Extract only the pkgbase header and the first matching `pkgname` section.
///
/// Inputs:
/// - `text`: Raw `.SRCINFO` content.
/// - `target_pkgname`: The `pkgname` section to collect.
///
/// Output:
/// - `Some((base, target))` when `target_pkgname` appears, `None` otherwise.
///
/// Details:
/// - Avoids allocating `HashMap`s and `Vec`s for unrelated split-package sections and stops
///   scanning as soon as the first matching section ends.
fn split_target_section<'a>(
    text: &'a str,
    target_pkgname: &str,
) -> Option<(SrcinfoSection<'a>, SrcinfoSection<'a>)> {
    let mut base = SrcinfoSection::default();
    let mut target = SrcinfoSection::default();
    let mut in_pkgbase = true;
    let mut collecting_target = false;
    let mut found_target = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        if key == "pkgname" {
            if collecting_target {
                break;
            }
            in_pkgbase = false;
            let value = raw_value.trim();
            if value == target_pkgname {
                target.name = value;
                collecting_target = true;
                found_target = true;
            }
            continue;
        }
        if !in_pkgbase && !collecting_target {
            continue;
        }
        let base_key = srcinfo_base_key(key);
        let relevant = if in_pkgbase {
            matches!(
                base_key,
                "depends" | "makedepends" | "checkdepends" | "optdepends"
            )
        } else {
            matches!(base_key, "depends" | "optdepends")
        };
        if !relevant {
            continue;
        }
        let section = if in_pkgbase { &mut base } else { &mut target };
        section
            .fields
            .entry(key)
            .or_default()
            .push(raw_value.trim());
    }

    found_target.then_some((base, target))
}

/// What: Effective values of one field family for one output, per makepkg.
///
/// Inputs:
/// - `base`: pkgbase section.
/// - `package`: Selected output section.
/// - `family`: Field name such as `depends`.
/// - `arch`: Architecture; `""` or `"any"` uses no `<family>_<arch>` keys.
/// - `overridable`: Whether an output may override the family (false for `makedepends` and
///   `checkdepends`).
/// - `filter_virtual`: When `true`, omits `.so` shared-library entries.
///
/// Output:
/// - Deduplicated values in first-seen order, without empty values.
///
/// Details:
/// - Overridable: `(P declares F ? P.F : base.F ++ base.F_A) ++ P.F_A`. Otherwise
///   `base.F ++ base.F_A`.
/// - Deduplicates directly into the output `Vec<String>` without an intermediate slice list.
fn effective_values_filtered(
    base: &SrcinfoSection<'_>,
    package: &SrcinfoSection<'_>,
    family: &str,
    arch: &str,
    overridable: bool,
    filter_virtual: bool,
) -> Vec<String> {
    let arch_key = (!arch.is_empty() && arch != "any").then(|| format!("{family}_{arch}"));
    let arch_key = arch_key.as_deref();

    let (first, second, third): (&[&str], &[&str], &[&str]) =
        if overridable && package.fields.contains_key(family) {
            (
                package.values(family),
                package.optional_values(arch_key),
                &[],
            )
        } else if overridable {
            (
                base.values(family),
                base.optional_values(arch_key),
                package.optional_values(arch_key),
            )
        } else {
            (base.values(family), base.optional_values(arch_key), &[])
        };

    let cap = first.len() + second.len() + third.len();
    if cap == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(cap);
    let mut seen: HashSet<&str> = HashSet::with_capacity(cap);
    for &value in first.iter().chain(second).chain(third) {
        if value.is_empty() || (filter_virtual && is_virtual_library(value)) {
            continue;
        }
        if seen.insert(value) {
            out.push(value.to_string());
        }
    }
    out
}

/// What: Effective values of one field family for one output without `.so` filtering.
///
/// Inputs:
/// - `base`: pkgbase section.
/// - `package`: Selected output section.
/// - `family`: Field name such as `depends`.
/// - `arch`: Architecture; `""` or `"any"` uses no `<family>_<arch>` keys.
/// - `overridable`: Whether an output may override the family.
///
/// Output:
/// - Deduplicated values in first-seen order, without empty values.
///
/// Details:
/// - Delegates to [`effective_values_filtered`] with `filter_virtual = false`.
fn effective_values(
    base: &SrcinfoSection<'_>,
    package: &SrcinfoSection<'_>,
    family: &str,
    arch: &str,
    overridable: bool,
) -> Vec<String> {
    effective_values_filtered(base, package, family, arch, overridable, false)
}

/// What: Parse conflicts from .SRCINFO content.
///
/// Inputs:
/// - `srcinfo`: Raw .SRCINFO file content.
///
/// Output:
/// - Returns a vector of conflicting package names (without version constraints).
///
/// Details:
/// - Parses "conflicts" key-value pairs from .SRCINFO format.
/// - Handles array fields that can appear multiple times.
/// - Filters out virtual packages (.so files) and extracts package names from version constraints.
/// - Deduplicates conflicts (returns unique list).
#[must_use]
pub fn parse_srcinfo_conflicts(srcinfo: &str) -> Vec<String> {
    let mut conflicts = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();

    for line in srcinfo.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        // .SRCINFO format: key = value
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            let base_key = key
                .find('_')
                .map_or(key, |underscore_pos| &key[..underscore_pos]);

            if base_key == "conflicts" {
                let value = value.trim();
                if is_virtual_library(value) {
                    continue;
                }
                let (name, _) = parse_dep_spec_parts(value);
                if !name.is_empty() && seen.insert(name) {
                    conflicts.push(name.to_string());
                }
            }
        }
    }

    conflicts
}

/// What: Normalize a `.SRCINFO` key by removing an architecture suffix.
///
/// Inputs:
/// - `key`: A raw `.SRCINFO` key such as `depends_x86_64`.
///
/// Output:
/// - Returns the key family such as `depends`.
///
/// Details:
/// - The graph header loop keeps its 0.3.0 key handling with it; the section and document
///   parsers use it to find dependency keys.
fn srcinfo_base_key(key: &str) -> &str {
    key.find('_').map_or(key, |position| &key[..position])
}

/// What: Parse package-output dependency metadata from a `.SRCINFO` document.
///
/// Inputs:
/// - `content`: Raw `.SRCINFO` text.
/// - `arch`: Architecture whose `<field>_<arch>` keys apply.
///
/// Output:
/// - Returns one package projection for every `pkgname` section.
///
/// Details:
/// - Every family follows makepkg's rule (see [`effective_values`]): `depends`, `optdepends`,
///   `conflicts`, `provides` and `replaces` may be overridden by the output; `makedepends`
///   and `checkdepends` come from pkgbase. Unlike the aggregate helpers, shared-library entries
///   are retained so a graph provider can verify provider identity and conflicts.
fn parse_srcinfo_packages(content: &str, arch: &str) -> Vec<SrcinfoPackage> {
    let (base, sections) = split_sections(content);
    sections
        .iter()
        .map(|package| {
            let family =
                |name: &str, overridable| effective_values(&base, package, name, arch, overridable);
            SrcinfoPackage {
                name: package.name.to_string(),
                depends: family("depends", true),
                makedepends: family("makedepends", false),
                checkdepends: family("checkdepends", false),
                optdepends: family("optdepends", true),
                conflicts: family("conflicts", true),
                provides: family("provides", true),
                replaces: family("replaces", true),
            }
        })
        .collect()
}

/// What: Parse graph-specific package-base and split-package `.SRCINFO` metadata.
///
/// Inputs:
/// - `content`: Raw `.SRCINFO` text.
/// - `arch`: Architecture whose `<field>_<arch>` keys apply.
///
/// Output:
/// - Returns package base, epoch/pkgver/pkgrel, and split-package projections.
///
/// Details:
/// - The graph resolver uses this internal parser while legacy callers retain the existing
///   aggregate `parse_srcinfo` contract and its public `SrcinfoData` shape.
pub(super) fn parse_srcinfo_graph(content: &str, arch: &str) -> GraphSrcinfoData {
    let mut data = GraphSrcinfoData {
        packages: parse_srcinfo_packages(content, arch),
        ..GraphSrcinfoData::default()
    };
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let value = raw_value.trim();
        match srcinfo_base_key(raw_key.trim()) {
            "pkgbase" if data.pkgbase.is_empty() => data.pkgbase = value.to_string(),
            "epoch" if data.epoch.is_empty() => data.epoch = value.to_string(),
            "pkgver" if data.pkgver.is_empty() => data.pkgver = value.to_string(),
            "pkgrel" if data.pkgrel.is_empty() => data.pkgrel = value.to_string(),
            _ => {}
        }
    }
    data
}

/// What: Parse full .SRCINFO content into structured data.
///
/// Inputs:
/// - `content`: Raw .SRCINFO file content.
///
/// Output:
/// - Returns `SrcinfoData` with aggregate fields populated.
///
/// Details:
/// - Parses all fields including pkgbase, pkgname, pkgver, pkgrel and package arrays.
/// - Existing aggregate fields retain their historical first-name/merged-array behavior.
/// - Graph-only split-package selection is kept internal to preserve public struct-literal compatibility.
/// - Returns default `SrcinfoData` with empty fields if content is malformed.
#[must_use]
pub fn parse_srcinfo(content: &str) -> SrcinfoData {
    let mut data = SrcinfoData::default();
    let mut pkgname_found = false;

    let mut seen_depends: HashSet<&str> = HashSet::new();
    let mut seen_makedepends: HashSet<&str> = HashSet::new();
    let mut seen_checkdepends: HashSet<&str> = HashSet::new();
    let mut seen_optdepends: HashSet<&str> = HashSet::new();
    let mut seen_conflicts: HashSet<&str> = HashSet::new();
    let mut seen_provides: HashSet<&str> = HashSet::new();
    let mut seen_replaces: HashSet<&str> = HashSet::new();

    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        let base_key = srcinfo_base_key(key);

        let (list, seen) = match base_key {
            "depends" => (&mut data.depends, &mut seen_depends),
            "makedepends" => (&mut data.makedepends, &mut seen_makedepends),
            "checkdepends" => (&mut data.checkdepends, &mut seen_checkdepends),
            "optdepends" => (&mut data.optdepends, &mut seen_optdepends),
            "conflicts" => (&mut data.conflicts, &mut seen_conflicts),
            "provides" => (&mut data.provides, &mut seen_provides),
            "replaces" => (&mut data.replaces, &mut seen_replaces),
            "pkgname" if !pkgname_found => {
                data.pkgname = value.to_string();
                pkgname_found = true;
                continue;
            }
            _ => {
                set_first_header(&mut data, base_key, value);
                continue;
            }
        };
        let value = match base_key {
            "provides" | "replaces" => value,
            _ if is_virtual_library(value) => continue,
            "conflicts" => match parse_dep_spec_parts(value).0 {
                "" => continue,
                name => name,
            },
            _ => value,
        };
        if seen.insert(value) {
            list.push(value.to_string());
        }
    }

    data
}

/// What: Store a `pkgbase`, `pkgver` or `pkgrel` value unless one is already set.
///
/// Inputs:
/// - `data`: Parsed document so far.
/// - `base_key`: Key without its architecture suffix.
/// - `value`: Trimmed value.
///
/// Output:
/// - Updates `data`; other keys are ignored.
///
/// Details:
/// - An empty first value is replaced by a later one.
fn set_first_header(data: &mut SrcinfoData, base_key: &str, value: &str) {
    let field = match base_key {
        "pkgbase" => &mut data.pkgbase,
        "pkgver" => &mut data.pkgver,
        "pkgrel" => &mut data.pkgrel,
        _ => return,
    };
    if field.is_empty() {
        *field = value.to_string();
    }
}

/// What: Fetch .SRCINFO content for an AUR package using async HTTP.
///
/// Inputs:
/// - `client`: Reqwest HTTP client.
/// - `name`: AUR package name.
///
/// Output:
/// - Returns .SRCINFO content as a string, or an error if fetch fails.
///
/// # Errors
/// - Returns `Err` when HTTP request fails (network error or client error)
/// - Returns `Err` when HTTP response status is not successful
/// - Returns `Err` when response body cannot be read
/// - Returns `Err` when response is empty or contains HTML error page
/// - Returns `Err` when response does not appear to be valid .SRCINFO format
///
/// Details:
/// - Uses reqwest for async fetching with built-in timeout handling.
/// - Validates that the response is not empty, not HTML, and contains .SRCINFO format markers.
/// - Requires the `aur` feature to be enabled.
#[cfg(feature = "aur")]
pub async fn fetch_srcinfo(client: &reqwest::Client, name: &str) -> Result<String> {
    let url = format!(
        "https://aur.archlinux.org/cgit/aur.git/plain/.SRCINFO?h={}",
        percent_encode(name)
    );
    fetch_srcinfo_from_url(client, name, &url).await
}

/// What: Fetch and validate one bounded `.SRCINFO` document from a selected URL.
///
/// Inputs:
/// - `client`: Reqwest HTTP client retaining caller timeout and transport policy.
/// - `name`: AUR package name retained in every status, body, and parse error.
/// - `url`: Request URL selected by the public AUR endpoint wrapper or a local test.
///
/// Output:
/// - Validated `.SRCINFO` text within [`MAX_AUR_SRCINFO_RESPONSE_BYTES`].
///
/// Details:
/// - Streams without executing, sourcing, expanding, or logging response content.
/// - The URL remains private to avoid logging a full untrusted value.
#[cfg(feature = "aur")]
async fn fetch_srcinfo_from_url(client: &reqwest::Client, name: &str, url: &str) -> Result<String> {
    use crate::error::ArchToolkitError;

    tracing::debug!(package = %name, "fetching AUR .SRCINFO");
    let response = client
        .get(url)
        .send()
        .await
        .map_err(ArchToolkitError::Network)?;
    let status = response.status();
    if !status.is_success() {
        return Err(ArchToolkitError::InvalidInput(format!(
            "AUR .SRCINFO fetch failed for package '{name}' with status {status}"
        )));
    }

    let resource_label = format!("AUR .SRCINFO for package '{name}'");
    let text = crate::http::read_bounded_response_text(
        response,
        MAX_AUR_SRCINFO_RESPONSE_BYTES,
        &resource_label,
        |error| {
            ArchToolkitError::Parse(format!(
                "{resource_label} response body read failed: {error}"
            ))
        },
    )
    .await?;

    if text.trim().is_empty() {
        return Err(ArchToolkitError::EmptyInput {
            field: format!("AUR .SRCINFO response for package '{name}'"),
            message: "response body was empty".to_string(),
        });
    }
    if text.trim_start().starts_with("<html") || text.trim_start().starts_with("<!DOCTYPE") {
        return Err(ArchToolkitError::Parse(format!(
            "AUR .SRCINFO fetch for package '{name}' received an HTML error page"
        )));
    }
    if !text.contains("pkgbase =") && !text.contains("pkgname =") {
        return Err(ArchToolkitError::Parse(format!(
            "AUR .SRCINFO response for package '{name}' is not valid .SRCINFO format"
        )));
    }

    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "aur")]
    use crate::error::ArchToolkitError;
    #[cfg(feature = "aur")]
    use wiremock::matchers::{method, path};
    #[cfg(feature = "aur")]
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn test_parse_srcinfo_deps() {
        let srcinfo = r"
pkgbase = test-package
pkgname = test-package
pkgver = 1.0.0
pkgrel = 1
depends = foo
depends = bar>=1.2.3
makedepends = make
makedepends = gcc
checkdepends = check
optdepends = optional: optional-package
depends = libfoo.so=1-64
";

        let (depends, makedepends, checkdepends, optdepends) = parse_srcinfo_deps(srcinfo);

        // Should have 2 depends (foo and bar>=1.2.3), libfoo.so should be filtered
        assert_eq!(depends.len(), 2);
        assert!(depends.contains(&"foo".to_string()));
        assert!(depends.contains(&"bar>=1.2.3".to_string()));

        // Should have 2 makedepends
        assert_eq!(makedepends.len(), 2);
        assert!(makedepends.contains(&"make".to_string()));
        assert!(makedepends.contains(&"gcc".to_string()));

        // Should have 1 checkdepends
        assert_eq!(checkdepends.len(), 1);
        assert!(checkdepends.contains(&"check".to_string()));

        // Should have 1 optdepends (with "optional:" prefix)
        assert_eq!(optdepends.len(), 1);
        assert!(optdepends.contains(&"optional: optional-package".to_string()));
    }

    #[test]
    fn test_parse_srcinfo_deps_deduplicates() {
        let srcinfo = r"
depends = glibc
depends = gtk3
depends = glibc
depends = nss
";

        let (depends, _, _, _) = parse_srcinfo_deps(srcinfo);
        assert_eq!(depends.len(), 3, "Should deduplicate dependencies");
        assert!(depends.contains(&"glibc".to_string()));
        assert!(depends.contains(&"gtk3".to_string()));
        assert!(depends.contains(&"nss".to_string()));
    }

    #[test]
    fn test_parse_srcinfo_deps_arch_specific() {
        let srcinfo = r"
depends = common-dep
depends_x86_64 = arch-specific-dep
depends_aarch64 = arm-dep
";

        let (depends, _, _, _) = parse_srcinfo_deps(srcinfo);
        // All architecture-specific deps should be merged
        assert!(depends.contains(&"common-dep".to_string()));
        assert!(depends.contains(&"arch-specific-dep".to_string()));
        assert!(depends.contains(&"arm-dep".to_string()));
    }

    #[test]
    fn test_parse_srcinfo_conflicts() {
        let srcinfo = r"
pkgbase = test-package
pkgname = test-package
pkgver = 1.0.0
pkgrel = 1
conflicts = conflicting-pkg1
conflicts = conflicting-pkg2>=2.0
conflicts = libfoo.so=1-64
";

        let conflicts = parse_srcinfo_conflicts(srcinfo);

        // Should have 2 conflicts (conflicting-pkg1 and conflicting-pkg2), libfoo.so should be filtered
        assert_eq!(conflicts.len(), 2);
        assert!(conflicts.contains(&"conflicting-pkg1".to_string()));
        assert!(conflicts.contains(&"conflicting-pkg2".to_string()));
    }

    #[test]
    fn test_parse_srcinfo_conflicts_empty() {
        let srcinfo = r"
pkgbase = test-package
pkgname = test-package
pkgver = 1.0.0
";

        let conflicts = parse_srcinfo_conflicts(srcinfo);
        assert!(
            conflicts.is_empty(),
            "conflicts should be empty, got {conflicts:?}"
        );
    }

    #[test]
    fn test_parse_srcinfo_conflicts_deduplicates() {
        let srcinfo = r"
conflicts = pkg1
conflicts = pkg2
conflicts = pkg1
conflicts = pkg3
";

        let conflicts = parse_srcinfo_conflicts(srcinfo);
        assert_eq!(conflicts.len(), 3, "Should deduplicate conflicts");
        assert!(conflicts.contains(&"pkg1".to_string()));
        assert!(conflicts.contains(&"pkg2".to_string()));
        assert!(conflicts.contains(&"pkg3".to_string()));
    }

    #[test]
    fn test_parse_srcinfo_full() {
        let srcinfo = r"
pkgbase = test-package
pkgname = test-package
pkgver = 1.0.0
pkgrel = 1
depends = glibc
depends = python>=3.12
makedepends = make
checkdepends = check
optdepends = optional: optional-package
conflicts = conflicting-pkg
provides = provided-pkg
replaces = replaced-pkg
";

        let data = parse_srcinfo(srcinfo);

        assert_eq!(data.pkgbase, "test-package");
        assert_eq!(data.pkgname, "test-package");
        assert_eq!(data.pkgver, "1.0.0");
        assert_eq!(data.pkgrel, "1");
        assert_eq!(data.depends.len(), 2);
        assert!(data.depends.contains(&"glibc".to_string()));
        assert!(data.depends.contains(&"python>=3.12".to_string()));
        assert_eq!(data.makedepends.len(), 1);
        assert!(data.makedepends.contains(&"make".to_string()));
        assert_eq!(data.checkdepends.len(), 1);
        assert!(data.checkdepends.contains(&"check".to_string()));
        assert_eq!(data.optdepends.len(), 1);
        assert!(
            data.optdepends
                .contains(&"optional: optional-package".to_string())
        );
        assert_eq!(data.conflicts.len(), 1);
        assert!(data.conflicts.contains(&"conflicting-pkg".to_string()));
        assert_eq!(data.provides.len(), 1);
        assert!(data.provides.contains(&"provided-pkg".to_string()));
        assert_eq!(data.replaces.len(), 1);
        assert!(data.replaces.contains(&"replaced-pkg".to_string()));
    }

    /// What: Verify split package outputs retain selected and inherited metadata.
    ///
    /// Inputs:
    /// - A fixture with package-base dependencies and two split package outputs.
    ///
    /// Output:
    /// - Confirms legacy first-package fields remain while `packages` preserves both outputs.
    ///
    /// Details:
    /// - Shared base dependencies must be inherited without leaking one output's dependencies into
    ///   another selected split package.
    #[test]
    fn test_parse_srcinfo_split_packages() {
        let srcinfo = r"
pkgbase = split-package
depends = shared-base
pkgname = split-package-base
depends = base-only
pkgname = split-package-gui
depends = gui-only
provides = virtual-gui=1
pkgname = split-package-plain
pkgver = 1.0.0
pkgrel = 1
";

        let data = parse_srcinfo(srcinfo);
        assert_eq!(data.pkgname, "split-package-base");
        assert_eq!(data.pkgbase, "split-package");
        let graph_data = parse_srcinfo_graph(srcinfo, "x86_64");
        assert_eq!(graph_data.packages.len(), 3);
        let base = graph_data
            .packages
            .iter()
            .find(|package| package.name == "split-package-base");
        let gui = graph_data
            .packages
            .iter()
            .find(|package| package.name == "split-package-gui");
        let plain = graph_data
            .packages
            .iter()
            .find(|package| package.name == "split-package-plain");
        // makepkg rule: an output that declares `depends` replaces the pkgbase value
        // (`suite-gui` builds); an output that does not inherits it (`suite-cli` builds).
        assert!(base.is_some_and(|package| package.depends == vec!["base-only".to_string()]));
        assert!(gui.is_some_and(|package| {
            package.depends == vec!["gui-only".to_string()]
                && package.provides == vec!["virtual-gui=1".to_string()]
        }));
        assert!(plain.is_some_and(|package| package.depends == vec!["shared-base".to_string()]));
    }

    /// What: Convert string literals into owned vectors for assertions.
    ///
    /// Inputs:
    /// - `values`: Expected values.
    ///
    /// Output:
    /// - Owned `Vec<String>`.
    ///
    /// Details:
    /// - Test helper only.
    fn owned(values: &[&str]) -> Vec<String> {
        values.iter().map(ToString::to_string).collect()
    }

    /// What: `parse_srcinfo_deps_for` selects one output and one architecture.
    ///
    /// Inputs:
    /// - pkgbase `depends = glibc`, `depends_aarch64 = armonly`; outputs `cli`
    ///   (`depends = glibc`) and `gui` (`depends = qt6-base`).
    ///
    /// Output:
    /// - `cli` depends `[glibc]` on `x86_64` and on `aarch64`.
    ///
    /// Details:
    /// - AST-10 reproduction. `cli` overrides `depends`, so base `depends_aarch64` is not
    ///   inherited (makepkg rule, `suite-gui` aarch64 build).
    #[test]
    fn ast10_srcinfo_selected_output() {
        let srcinfo = "pkgbase = suite\n\tdepends = glibc\n\tdepends_aarch64 = armonly\n\npkgname = cli\n\tdepends = glibc\n\npkgname = gui\n\tdepends = qt6-base\n";
        let x86 = parse_srcinfo_deps_for(srcinfo, "cli", "x86_64");
        assert_eq!(x86.map(|deps| deps.depends), Some(owned(&["glibc"])));
        let arm = parse_srcinfo_deps_for(srcinfo, "cli", "aarch64");
        assert_eq!(arm.map(|deps| deps.depends), Some(owned(&["glibc"])));
        let gui = parse_srcinfo_deps_for(srcinfo, "gui", "aarch64");
        assert_eq!(gui.map(|deps| deps.depends), Some(owned(&["qt6-base"])));
    }

    /// What: Values repeated across pkgbase and output keep their first position.
    ///
    /// Inputs:
    /// - base `depends = a, b, a`, `depends_x86_64 = c, b`; output `p` with
    ///   `depends_x86_64 = d, c`.
    ///
    /// Output:
    /// - `x86_64` depends `[a, b, c, d]`.
    ///
    /// Details:
    /// - AST-19: deduplication through a set beside the ordered list.
    #[test]
    fn srcinfo_dedup_keeps_first_seen_order() {
        let srcinfo = "pkgbase = b\n\tdepends = a\n\tdepends = b\n\tdepends = a\n\tdepends_x86_64 = c\n\tdepends_x86_64 = b\n\npkgname = p\n\tdepends_x86_64 = d\n\tdepends_x86_64 = c\n";
        let deps = parse_srcinfo_deps_for(srcinfo, "p", "x86_64");
        assert_eq!(
            deps.map(|deps| deps.depends),
            Some(owned(&["a", "b", "c", "d"]))
        );
    }

    #[test]
    fn test_parse_srcinfo_comments_and_blank_lines() {
        let srcinfo = r"
# This is a comment
pkgbase = test-package

pkgname = test-package
# Another comment
pkgver = 1.0.0
";

        let data = parse_srcinfo(srcinfo);
        assert_eq!(data.pkgbase, "test-package");
        assert_eq!(data.pkgname, "test-package");
        assert_eq!(data.pkgver, "1.0.0");
    }

    #[test]
    fn test_parse_srcinfo_empty() {
        let data = parse_srcinfo("");
        assert_eq!(data.pkgbase, "");
        assert_eq!(data.pkgname, "");
        assert_eq!(data.pkgver, "");
        assert_eq!(data.pkgrel, "");
        assert!(
            data.depends.is_empty(),
            "depends should be empty, got {:?}",
            data.depends
        );
        assert!(
            data.makedepends.is_empty(),
            "makedepends should be empty, got {:?}",
            data.makedepends
        );
        assert!(
            data.checkdepends.is_empty(),
            "checkdepends should be empty, got {:?}",
            data.checkdepends
        );
        assert!(
            data.optdepends.is_empty(),
            "optdepends should be empty, got {:?}",
            data.optdepends
        );
        assert!(
            data.conflicts.is_empty(),
            "conflicts should be empty, got {:?}",
            data.conflicts
        );
        assert!(
            data.provides.is_empty(),
            "provides should be empty, got {:?}",
            data.provides
        );
        assert!(
            data.replaces.is_empty(),
            "replaces should be empty, got {:?}",
            data.replaces
        );
    }

    #[test]
    fn test_parse_srcinfo_malformed() {
        // Missing equals signs, invalid format
        let srcinfo = r"
pkgbase test-package
invalid line
";

        let data = parse_srcinfo(srcinfo);
        // Should handle gracefully, pkgbase won't be set
        assert_eq!(data.pkgbase, "");
    }

    #[cfg(feature = "aur")]
    #[tokio::test]
    /// What: Reject an oversized AUR `.SRCINFO` response.
    ///
    /// Inputs:
    /// - A local body one byte above the named 10 MiB ceiling.
    ///
    /// Output:
    /// - Contextual `InputTooLong` identifying `.SRCINFO` and package `yay`.
    ///
    /// Details:
    /// - The inert bytes are bounded before metadata format validation.
    async fn oversized_aur_srcinfo_response_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/.SRCINFO"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![
                b'x';
                MAX_AUR_SRCINFO_RESPONSE_BYTES
                    + 1
            ]))
            .mount(&server)
            .await;

        let error = fetch_srcinfo_from_url(
            &reqwest::Client::new(),
            "yay",
            &format!("{}/.SRCINFO", server.uri()),
        )
        .await
        .expect_err("oversized .SRCINFO response must fail");
        let message = error.to_string();

        assert!(matches!(
            error,
            ArchToolkitError::InputTooLong {
                max_length: MAX_AUR_SRCINFO_RESPONSE_BYTES,
                ..
            }
        ));
        assert!(message.contains(".SRCINFO"));
        assert!(message.contains("yay"));
    }

    #[cfg(feature = "aur")]
    #[tokio::test]
    /// What: Preserve `.SRCINFO` package context for status and invalid bodies.
    ///
    /// Inputs:
    /// - Local 404, empty, malformed text, and HTML responses.
    ///
    /// Output:
    /// - An actionable error naming `.SRCINFO` and package `yay` for each response.
    ///
    /// Details:
    /// - Empty and format checks remain after the bounded strict UTF-8 read.
    async fn aur_srcinfo_status_empty_and_malformed_errors_are_contextual() {
        for (path_value, template) in [
            ("/status", ResponseTemplate::new(404)),
            ("/empty", ResponseTemplate::new(200)),
            (
                "/malformed",
                ResponseTemplate::new(200).set_body_string("not metadata"),
            ),
            (
                "/html",
                ResponseTemplate::new(200).set_body_string("<!DOCTYPE html>error"),
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path(path_value))
                .respond_with(template)
                .mount(&server)
                .await;

            let error = fetch_srcinfo_from_url(
                &reqwest::Client::new(),
                "yay",
                &format!("{}{path_value}", server.uri()),
            )
            .await
            .expect_err("invalid .SRCINFO response must fail");
            let message = error.to_string();

            assert!(message.contains(".SRCINFO"));
            assert!(message.contains("yay"));
        }
    }

    #[cfg(feature = "aur")]
    #[tokio::test]
    /// What: Return a normal bounded `.SRCINFO` fixture unchanged.
    ///
    /// Inputs:
    /// - A local valid metadata document for package `yay`.
    ///
    /// Output:
    /// - Exact source text ready for caller-controlled parsing.
    ///
    /// Details:
    /// - The fetch path validates markers but never executes metadata content.
    async fn normal_aur_srcinfo_fixture_is_read() {
        let server = MockServer::start().await;
        let srcinfo = "pkgbase = yay\npkgname = yay\npkgver = 1\n";
        Mock::given(method("GET"))
            .and(path("/.SRCINFO"))
            .respond_with(ResponseTemplate::new(200).set_body_string(srcinfo))
            .mount(&server)
            .await;

        let body = fetch_srcinfo_from_url(
            &reqwest::Client::new(),
            "yay",
            &format!("{}/.SRCINFO", server.uri()),
        )
        .await
        .expect("normal .SRCINFO fixture");

        assert_eq!(body, srcinfo);
    }

    /// What: One `pkginfo` key's values from a saved makepkg build.
    ///
    /// Inputs:
    /// - `pkginfo`: `.PKGINFO` dependency lines.
    /// - `key`: Key such as `depend`.
    ///
    /// Output:
    /// - The values in file order.
    ///
    /// Details:
    /// - Lines have the form `key = value`.
    fn pkginfo_values(pkginfo: &str, key: &str) -> Vec<String> {
        pkginfo
            .lines()
            .filter_map(|line| line.split_once(" = "))
            .filter(|(name, _)| *name == key)
            .map(|(_, value)| value.to_string())
            .collect()
    }

    /// What: The graph projection equals real makepkg builds of the split fixture.
    ///
    /// Inputs:
    /// - `tests/fixtures/parsers/suite-split/.SRCINFO` and the eight saved `.PKGINFO`
    ///   dependency files (four outputs, `x86_64` and `aarch64`).
    ///
    /// Output:
    /// - depends, optdepends, makedepends, checkdepends, conflicts and provides equal the build.
    ///
    /// Details:
    /// - Reference: `makepkg -d` (pacman 7.1.0). `suite-gui` clears `conflicts`, so its builds
    ///   have none; `suite-docs` inherits `[suite-legacy]`.
    #[test]
    fn graph_projection_matches_makepkg_builds() {
        let srcinfo = include_str!("../../tests/fixtures/parsers/suite-split/.SRCINFO");
        let builds = [
            (
                "suite-cli",
                "x86_64",
                include_str!(
                    "../../tests/fixtures/parsers/suite-split/suite-cli-1.0-1-x86_64.PKGINFO-deps"
                ),
            ),
            (
                "suite-cli",
                "aarch64",
                include_str!(
                    "../../tests/fixtures/parsers/suite-split/suite-cli-1.0-1-aarch64.PKGINFO-deps"
                ),
            ),
            (
                "suite-gui",
                "x86_64",
                include_str!(
                    "../../tests/fixtures/parsers/suite-split/suite-gui-1.0-1-x86_64.PKGINFO-deps"
                ),
            ),
            (
                "suite-gui",
                "aarch64",
                include_str!(
                    "../../tests/fixtures/parsers/suite-split/suite-gui-1.0-1-aarch64.PKGINFO-deps"
                ),
            ),
            (
                "suite-docs",
                "x86_64",
                include_str!(
                    "../../tests/fixtures/parsers/suite-split/suite-docs-1.0-1-x86_64.PKGINFO-deps"
                ),
            ),
            (
                "suite-docs",
                "aarch64",
                include_str!(
                    "../../tests/fixtures/parsers/suite-split/suite-docs-1.0-1-aarch64.PKGINFO-deps"
                ),
            ),
            (
                "suite-extra",
                "x86_64",
                include_str!(
                    "../../tests/fixtures/parsers/suite-split/suite-extra-1.0-1-x86_64.PKGINFO-deps"
                ),
            ),
            (
                "suite-extra",
                "aarch64",
                include_str!(
                    "../../tests/fixtures/parsers/suite-split/suite-extra-1.0-1-aarch64.PKGINFO-deps"
                ),
            ),
        ];
        for (output, arch, pkginfo) in builds {
            let graph = parse_srcinfo_graph(srcinfo, arch);
            let package = graph
                .packages
                .iter()
                .find(|package| package.name == output)
                .unwrap_or_else(|| panic!("missing output {output}"));
            let label = format!("{output} {arch}");
            assert_eq!(
                package.depends,
                pkginfo_values(pkginfo, "depend"),
                "{label}"
            );
            assert_eq!(
                package.optdepends,
                pkginfo_values(pkginfo, "optdepend"),
                "{label}"
            );
            assert_eq!(
                package.makedepends,
                pkginfo_values(pkginfo, "makedepend"),
                "{label}"
            );
            assert_eq!(
                package.checkdepends,
                pkginfo_values(pkginfo, "checkdepend"),
                "{label}"
            );
            assert_eq!(
                package.conflicts,
                pkginfo_values(pkginfo, "conflict"),
                "{label}"
            );
            assert_eq!(
                package.provides,
                pkginfo_values(pkginfo, "provides"),
                "{label}"
            );
        }
        let gui = parse_srcinfo_graph(srcinfo, "x86_64");
        let conflicts = |name: &str| {
            gui.packages
                .iter()
                .find(|package| package.name == name)
                .map(|package| package.conflicts.clone())
        };
        assert_eq!(conflicts("suite-gui"), Some(Vec::new()));
        assert_eq!(conflicts("suite-docs"), Some(owned(&["suite-legacy"])));
    }
}
