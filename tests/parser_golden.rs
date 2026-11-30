//! Golden-corpus and makepkg-oracle tests for the PKGBUILD, `.SRCINFO` and `pacman -Si`
//! parsers.
//!
//! Expected values come from `tests/fixtures/parsers` (see `PROVENANCE.txt` there): the
//! legacy parsers' 0.3.0 output with marked corrections, makepkg-generated `.SRCINFO` files
//! and real makepkg build results. Fixtures are embedded with `include_str!`, so the tests
//! have no runtime path dependency and never execute fixture text.

#![cfg(feature = "deps")]

use std::collections::BTreeSet;
use std::fmt::Write as _;

use arch_toolkit::deps::{
    PackageDependencies, parse_pacman_si_conflicts, parse_pacman_si_deps, parse_pkgbuild_conflicts,
    parse_pkgbuild_deps, parse_pkgbuild_deps_for, parse_srcinfo, parse_srcinfo_conflicts,
    parse_srcinfo_deps, parse_srcinfo_deps_for,
};

/// One PKGBUILD/`.SRCINFO` corpus directory.
struct PackageFixture {
    /// Directory name under `tests/fixtures/parsers`.
    name: &'static str,
    /// PKGBUILD text.
    pkgbuild: &'static str,
    /// makepkg-generated `.SRCINFO` text.
    srcinfo: &'static str,
    /// Expected legacy parser output (`expected-0.3.0.txt`).
    expected: &'static str,
}

/// Embed one corpus directory.
macro_rules! package_fixture {
    ($name:literal) => {
        PackageFixture {
            name: $name,
            pkgbuild: include_str!(concat!("fixtures/parsers/", $name, "/PKGBUILD")),
            srcinfo: include_str!(concat!("fixtures/parsers/", $name, "/.SRCINFO")),
            expected: include_str!(concat!("fixtures/parsers/", $name, "/expected-0.3.0.txt")),
        }
    };
}

/// Every PKGBUILD/`.SRCINFO` corpus directory.
const PACKAGES: &[PackageFixture] = &[
    package_fixture!("coolercontrol"),
    package_fixture!("fish-lsp"),
    package_fixture!("google-chrome-dev"),
    package_fixture!("input-remapper-git"),
    package_fixture!("kgamma"),
    package_fixture!("lib32-libtirpc"),
    package_fixture!("lib32-pam"),
    package_fixture!("proton-ge-custom-bin"),
    package_fixture!("suite-split"),
    package_fixture!("webkit2gtk"),
];

/// `(name, pacman -Si text, expected output)` for every `si/*.txt` fixture.
const PACMAN_SI: &[(&str, &str, &str)] = &[
    (
        "base-devel",
        include_str!("fixtures/parsers/si/base-devel.txt"),
        include_str!("fixtures/parsers/si/base-devel.expected-0.3.0.txt"),
    ),
    (
        "posix",
        include_str!("fixtures/parsers/si/posix.txt"),
        include_str!("fixtures/parsers/si/posix.expected-0.3.0.txt"),
    ),
    (
        "rkward",
        include_str!("fixtures/parsers/si/rkward.txt"),
        include_str!("fixtures/parsers/si/rkward.expected-0.3.0.txt"),
    ),
    (
        "vim",
        include_str!("fixtures/parsers/si/vim.txt"),
        include_str!("fixtures/parsers/si/vim.expected-0.3.0.txt"),
    ),
];

/// `suite-split` makepkg build results: `(output, arch, .PKGINFO dependency lines)`.
const SUITE_BUILDS: &[(&str, &str, &str)] = &[
    (
        "suite-cli",
        "x86_64",
        include_str!("fixtures/parsers/suite-split/suite-cli-1.0-1-x86_64.PKGINFO-deps"),
    ),
    (
        "suite-cli",
        "aarch64",
        include_str!("fixtures/parsers/suite-split/suite-cli-1.0-1-aarch64.PKGINFO-deps"),
    ),
    (
        "suite-gui",
        "x86_64",
        include_str!("fixtures/parsers/suite-split/suite-gui-1.0-1-x86_64.PKGINFO-deps"),
    ),
    (
        "suite-gui",
        "aarch64",
        include_str!("fixtures/parsers/suite-split/suite-gui-1.0-1-aarch64.PKGINFO-deps"),
    ),
    (
        "suite-docs",
        "x86_64",
        include_str!("fixtures/parsers/suite-split/suite-docs-1.0-1-x86_64.PKGINFO-deps"),
    ),
    (
        "suite-docs",
        "aarch64",
        include_str!("fixtures/parsers/suite-split/suite-docs-1.0-1-aarch64.PKGINFO-deps"),
    ),
    (
        "suite-extra",
        "x86_64",
        include_str!("fixtures/parsers/suite-split/suite-extra-1.0-1-x86_64.PKGINFO-deps"),
    ),
    (
        "suite-extra",
        "aarch64",
        include_str!("fixtures/parsers/suite-split/suite-extra-1.0-1-aarch64.PKGINFO-deps"),
    ),
];

/// What: Look up a corpus directory by name.
///
/// Inputs:
/// - `name`: Directory name.
///
/// Output:
/// - The fixture.
///
/// Details:
/// - Panics (test failure) for an unknown name.
fn package(name: &str) -> &'static PackageFixture {
    PACKAGES
        .iter()
        .find(|fixture| fixture.name == name)
        .unwrap_or_else(|| panic!("unknown corpus directory {name}"))
}

/// What: Append one `<function>\t<field>\t<value>` line per value.
///
/// Inputs:
/// - `out`: Output buffer.
/// - `function`, `field`: Labels.
/// - `values`: Values in output order.
///
/// Output:
/// - Extends `out`.
///
/// Details:
/// - Same format as the capture tool that wrote the expected files.
fn emit(out: &mut String, function: &str, field: &str, values: &[String]) {
    for value in values {
        let _ = writeln!(out, "{function}\t{field}\t{value}");
    }
}

/// What: Render the legacy parsers' output for one PKGBUILD/`.SRCINFO` pair.
///
/// Inputs:
/// - `fixture`: Corpus directory.
///
/// Output:
/// - Capture-format text.
///
/// Details:
/// - Covers `parse_pkgbuild_deps`, `parse_pkgbuild_conflicts`, `parse_srcinfo_deps`,
///   `parse_srcinfo_conflicts` and `parse_srcinfo`.
fn render_package(fixture: &PackageFixture) -> String {
    let mut out = String::new();
    let (d, m, c, o) = parse_pkgbuild_deps(fixture.pkgbuild);
    for (field, values) in [
        ("depends", d),
        ("makedepends", m),
        ("checkdepends", c),
        ("optdepends", o),
    ] {
        emit(&mut out, "parse_pkgbuild_deps", field, &values);
    }
    let conflicts = parse_pkgbuild_conflicts(fixture.pkgbuild);
    emit(
        &mut out,
        "parse_pkgbuild_conflicts",
        "conflicts",
        &conflicts,
    );
    let (d, m, c, o) = parse_srcinfo_deps(fixture.srcinfo);
    for (field, values) in [
        ("depends", d),
        ("makedepends", m),
        ("checkdepends", c),
        ("optdepends", o),
    ] {
        emit(&mut out, "parse_srcinfo_deps", field, &values);
    }
    let conflicts = parse_srcinfo_conflicts(fixture.srcinfo);
    emit(&mut out, "parse_srcinfo_conflicts", "conflicts", &conflicts);
    let data = parse_srcinfo(fixture.srcinfo);
    for (field, value) in [
        ("pkgbase", data.pkgbase),
        ("pkgname", data.pkgname),
        ("pkgver", data.pkgver),
        ("pkgrel", data.pkgrel),
    ] {
        emit(&mut out, "parse_srcinfo", field, &[value]);
    }
    emit(&mut out, "parse_srcinfo", "provides", &data.provides);
    emit(&mut out, "parse_srcinfo", "replaces", &data.replaces);
    out
}

/// What: Render the `pacman -Si` parsers' output.
///
/// Inputs:
/// - `text`: `pacman -Si` output.
///
/// Output:
/// - Capture-format text.
///
/// Details:
/// - Covers `parse_pacman_si_deps` and `parse_pacman_si_conflicts`.
fn render_si(text: &str) -> String {
    let mut out = String::new();
    emit(
        &mut out,
        "parse_pacman_si_deps",
        "depends",
        &parse_pacman_si_deps(text),
    );
    emit(
        &mut out,
        "parse_pacman_si_conflicts",
        "conflicts",
        &parse_pacman_si_conflicts(text),
    );
    out
}

/// What: Compare rendered output with an expected file, line by line.
///
/// Inputs:
/// - `label`: Fixture name for the failure message.
/// - `expected`: Expected file text (`#` lines are comments).
/// - `actual`: Rendered text.
///
/// Output:
/// - Panics with the file and the first differing line on mismatch.
///
/// Details:
/// - Empty values are significant, so lines are compared verbatim.
fn assert_golden(label: &str, expected: &str, actual: &str) {
    let expected: Vec<&str> = expected
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect();
    let actual: Vec<&str> = actual.lines().collect();
    let first_difference = expected
        .iter()
        .zip(&actual)
        .position(|(left, right)| left != right)
        .unwrap_or_else(|| expected.len().min(actual.len()));
    assert!(
        expected == actual,
        "{label}: first difference at line {} (comments skipped)\nexpected: {:?}\nactual:   {:?}",
        first_difference + 1,
        expected.get(first_difference),
        actual.get(first_difference),
    );
}

/// What: The legacy parsers reproduce the corrected 0.3.0 golden output.
///
/// Inputs:
/// - Every corpus directory and `si/*.txt`.
///
/// Output:
/// - Byte-identical lines.
///
/// Details:
/// - Any difference other than the marked corrections is a regression.
#[test]
fn legacy_parsers_match_0_3_0_golden() {
    for fixture in PACKAGES {
        assert_golden(fixture.name, fixture.expected, &render_package(fixture));
    }
    for (name, text, expected) in PACMAN_SI {
        assert_golden(&format!("si/{name}"), expected, &render_si(text));
    }
}

/// What: Ordered set of a list, for comparisons that ignore order.
///
/// Inputs:
/// - `values`: Values.
///
/// Output:
/// - The values as a `BTreeSet`, with `""` removed.
///
/// Details:
/// - The legacy `.SRCINFO` aggregate emits `""` for empty overrides.
fn set(values: &[String]) -> BTreeSet<String> {
    values
        .iter()
        .filter(|value| !value.is_empty())
        .cloned()
        .collect()
}

/// What: PKGBUILD parsing agrees with makepkg's `.SRCINFO` on literal arrays.
///
/// Inputs:
/// - Corpus packages whose dependency arrays contain no `$`.
///
/// Output:
/// - Equal per-field sets for dependencies and equal conflict lists.
///
/// Details:
/// - Reference: the makepkg-generated `.SRCINFO`. 0.3.0 fails for `proton-ge-custom-bin`
///   optdepends.
#[test]
fn pkgbuild_matches_srcinfo_for_literal_corpus() {
    for name in [
        "webkit2gtk",
        "kgamma",
        "lib32-pam",
        "proton-ge-custom-bin",
        "google-chrome-dev",
    ] {
        let fixture = package(name);
        let (pd, pm, pc, po) = parse_pkgbuild_deps(fixture.pkgbuild);
        let (sd, sm, sc, so) = parse_srcinfo_deps(fixture.srcinfo);
        assert_eq!(set(&pd), set(&sd), "{name} depends");
        assert_eq!(set(&pm), set(&sm), "{name} makedepends");
        assert_eq!(set(&pc), set(&sc), "{name} checkdepends");
        assert_eq!(set(&po), set(&so), "{name} optdepends");
        assert_eq!(
            parse_pkgbuild_conflicts(fixture.pkgbuild),
            parse_srcinfo_conflicts(fixture.srcinfo),
            "{name} conflicts"
        );
    }
}

/// What: Whether a `.SRCINFO` has one output and no `<field>_<arch>` dependency keys.
///
/// Inputs:
/// - `srcinfo`: `.SRCINFO` text.
///
/// Output:
/// - `true` for single-output, architecture-independent files.
///
/// Details:
/// - Only dependency families are checked; `source_x86_64` and similar keys are irrelevant.
fn is_single_output_without_arch_keys(srcinfo: &str) -> bool {
    let mut outputs = 0;
    for line in srcinfo.lines() {
        let Some((key, _)) = line.trim().split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key == "pkgname" {
            outputs += 1;
        }
        let family = key.split('_').next().unwrap_or(key);
        let is_dependency_family = matches!(
            family,
            "depends" | "makedepends" | "checkdepends" | "optdepends"
        );
        if is_dependency_family && key.contains('_') {
            return false;
        }
    }
    outputs == 1
}

/// What: For single-output files the selected output equals the aggregate.
///
/// Inputs:
/// - Every corpus `.SRCINFO` with one output and no architecture keys.
///
/// Output:
/// - `parse_srcinfo_deps_for(s, pkgname, "x86_64").into_parts() == parse_srcinfo_deps(s)`.
///
/// Details:
/// - Proves `sandbox::analyze_srcinfo` output is unchanged for these files.
#[test]
fn srcinfo_for_single_output_equals_aggregate() {
    let mut checked = 0;
    for fixture in PACKAGES {
        if !is_single_output_without_arch_keys(fixture.srcinfo) {
            continue;
        }
        let pkgname = parse_srcinfo(fixture.srcinfo).pkgname;
        assert_eq!(
            parse_srcinfo_deps_for(fixture.srcinfo, &pkgname, "x86_64")
                .map(PackageDependencies::into_parts),
            Some(parse_srcinfo_deps(fixture.srcinfo)),
            "{}",
            fixture.name
        );
        checked += 1;
    }
    assert!(
        checked >= 6,
        "only {checked} single-output fixtures checked"
    );
}

/// What: Owned vector from literals.
///
/// Inputs:
/// - `values`: Values.
///
/// Output:
/// - `Vec<String>`.
///
/// Details:
/// - Test helper only.
fn owned(values: &[&str]) -> Vec<String> {
    values.iter().map(ToString::to_string).collect()
}

/// What: Real split packages select the right output.
///
/// Inputs:
/// - `coolercontrol` and `webkit2gtk` makepkg-generated `.SRCINFO`.
///
/// Output:
/// - Values read off the `.SRCINFO` by makepkg's override rule.
///
/// Details:
/// - An output that sets `depends` replaces pkgbase `depends`; `makedepends` always come
///   from pkgbase; `depends = ` clears.
#[test]
fn srcinfo_for_split_corpus() {
    let cooler = package("coolercontrol").srcinfo;
    let base_make = owned(&[
        "cmake",
        "bubblewrap",
        "rust",
        "cargo",
        "libdrm",
        "qt6-webengine",
        "hicolor-icon-theme",
    ]);
    let gui = parse_srcinfo_deps_for(cooler, "coolercontrol", "x86_64").unwrap_or_default();
    assert_eq!(
        gui.depends,
        owned(&[
            "qt6-webengine",
            "hicolor-icon-theme",
            "coolercontrold=5.1.1-1"
        ])
    );
    assert_eq!(gui.makedepends, base_make);
    let daemon = parse_srcinfo_deps_for(cooler, "coolercontrold", "x86_64").unwrap_or_default();
    assert_eq!(daemon.depends, owned(&["libdrm"]));
    assert_eq!(
        daemon.optdepends,
        owned(&[
            "liquidctl: liquidctl driver support",
            "lm_sensors: kernel hwmon driver support"
        ])
    );
    assert_eq!(daemon.makedepends, base_make);

    let webkit = package("webkit2gtk").srcinfo;
    let base_depends: Vec<String> = webkit
        .split("\npkgname = ")
        .next()
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().strip_prefix("depends = "))
        .map(ToString::to_string)
        .collect();
    assert_eq!(base_depends.len(), 52);
    let docs = parse_srcinfo_deps_for(webkit, "webkit2gtk-docs", "x86_64").unwrap_or_default();
    assert_eq!(docs.depends, Vec::<String>::new());
    let main = parse_srcinfo_deps_for(webkit, "webkit2gtk", "x86_64").unwrap_or_default();
    assert_eq!(main.depends, base_depends);
}

/// What: Values of one `.PKGINFO` key, in file order.
///
/// Inputs:
/// - `pkginfo`: Saved `.PKGINFO` dependency lines.
/// - `key`: `depend`, `optdepend`, `makedepend`, `checkdepend` or `conflict`.
///
/// Output:
/// - The values.
///
/// Details:
/// - `.PKGINFO` lines have the form `key = value`.
fn pkginfo_values(pkginfo: &str, key: &str) -> Vec<String> {
    pkginfo
        .lines()
        .filter_map(|line| line.split_once(" = "))
        .filter(|(line_key, _)| *line_key == key)
        .map(|(_, value)| value.to_string())
        .collect()
}

/// What: The selected output matches what makepkg actually built.
///
/// Inputs:
/// - `suite-split/.SRCINFO` and the 8 `(output, arch)` build results.
///
/// Output:
/// - Equal ordered lists for all four dependency families.
///
/// Details:
/// - The makepkg builds are the independent oracle for the override rule.
#[test]
fn srcinfo_for_matches_makepkg_builds() {
    let srcinfo = package("suite-split").srcinfo;
    for (output, arch, pkginfo) in SUITE_BUILDS {
        let deps = parse_srcinfo_deps_for(srcinfo, output, arch).unwrap_or_default();
        let label = format!("{output} {arch}");
        assert_eq!(deps.depends, pkginfo_values(pkginfo, "depend"), "{label}");
        assert_eq!(
            deps.optdepends,
            pkginfo_values(pkginfo, "optdepend"),
            "{label}"
        );
        assert_eq!(
            deps.makedepends,
            pkginfo_values(pkginfo, "makedepend"),
            "{label}"
        );
        assert_eq!(
            deps.checkdepends,
            pkginfo_values(pkginfo, "checkdepend"),
            "{label}"
        );
    }
}

/// What: PKGBUILD parsing for one arch covers exactly the union of that arch's builds.
///
/// Inputs:
/// - `suite-split/PKGBUILD` and the build results per architecture.
///
/// Output:
/// - Equal per-field sets.
///
/// Details:
/// - `parse_pkgbuild_deps_for` aggregates over every `package_*()` function.
#[test]
fn pkgbuild_for_matches_union_of_builds() {
    let pkgbuild = package("suite-split").pkgbuild;
    for arch in ["x86_64", "aarch64"] {
        let deps = parse_pkgbuild_deps_for(pkgbuild, arch);
        let union = |key: &str| -> BTreeSet<String> {
            SUITE_BUILDS
                .iter()
                .filter(|(_, build_arch, _)| *build_arch == arch)
                .flat_map(|(_, _, pkginfo)| pkginfo_values(pkginfo, key))
                .collect()
        };
        assert_eq!(set(&deps.depends), union("depend"), "{arch} depends");
        assert_eq!(set(&deps.optdepends), union("optdepend"), "{arch}");
        assert_eq!(set(&deps.makedepends), union("makedepend"), "{arch}");
        assert_eq!(set(&deps.checkdepends), union("checkdepend"), "{arch}");
    }
}

/// What: No matching output yields `None`.
///
/// Inputs:
/// - Unknown output, empty name, `.SRCINFO` without any `pkgname`.
///
/// Output:
/// - `None` each time.
///
/// Details:
/// - `sandbox::analyze_srcinfo` falls back to the aggregate for these.
#[test]
fn srcinfo_for_none_cases() {
    let srcinfo = package("suite-split").srcinfo;
    assert_eq!(
        parse_srcinfo_deps_for(srcinfo, "suite-missing", "x86_64"),
        None
    );
    assert_eq!(parse_srcinfo_deps_for(srcinfo, "", "x86_64"), None);
    assert_eq!(
        parse_srcinfo_deps_for("pkgbase = demo\n\tdepends = glibc\n", "demo", "x86_64"),
        None
    );
}

/// What: `parse_pkgbuild_deps_for(t, "")` equals the aggregate for every corpus PKGBUILD.
///
/// Inputs:
/// - Every corpus PKGBUILD.
///
/// Output:
/// - Identical tuples.
///
/// Details:
/// - `""` selects no `<field>_<arch>` arrays.
#[test]
fn pkgbuild_for_empty_arch_equals_legacy() {
    for fixture in PACKAGES {
        assert_eq!(
            parse_pkgbuild_deps_for(fixture.pkgbuild, "").into_parts(),
            parse_pkgbuild_deps(fixture.pkgbuild),
            "{}",
            fixture.name
        );
    }
}

/// What: Time graph resolution of a `.SRCINFO` with many `depends` lines.
///
/// Inputs:
/// - One root with 100 000 distinct `depends` lines; `max_depth = 0`.
///
/// Output:
/// - Prints the elapsed time; asserts only that resolution succeeds.
///
/// Details:
/// - AST-19 timing aid (`--ignored --nocapture`); no wall-clock assertion.
#[test]
#[ignore = "timing only; run with --ignored --nocapture"]
fn ast19_graph_srcinfo_dedup_scales() {
    use arch_toolkit::deps::{
        DependencyGraphConfig, DependencyMetadata, DependencyMetadataProvider,
        DependencyMetadataResponse, DependencyResolver,
    };
    use arch_toolkit::{DependencySource, PackageRef};
    use std::time::{Duration, Instant};

    /// Provider returning one large `.SRCINFO` for `root` and nothing else.
    struct LargeProvider {
        /// Root `.SRCINFO`.
        srcinfo: String,
    }

    impl DependencyMetadataProvider for LargeProvider {
        fn fetch_metadata(
            &self,
            requested_names: &[String],
            _timeout: Duration,
        ) -> Vec<DependencyMetadataResponse> {
            requested_names
                .iter()
                .map(|name| {
                    if name == "root" {
                        DependencyMetadataResponse::Found(DependencyMetadata::new(
                            name,
                            "root",
                            DependencySource::Aur,
                            &self.srcinfo,
                        ))
                    } else {
                        DependencyMetadataResponse::Missing {
                            requested_name: name.clone(),
                            reason: "timing fixture".to_string(),
                        }
                    }
                })
                .collect()
        }
    }

    let lines = 100_000;
    let mut srcinfo = String::from("pkgbase = root\npkgname = root\npkgver = 1\npkgrel = 1\n");
    for index in 0..lines {
        let _ = writeln!(srcinfo, "depends = dep{index}");
    }
    let provider = LargeProvider { srcinfo };
    let started = Instant::now();
    let graph = DependencyResolver::new().resolve_graph(
        &[PackageRef::aur("root", "1")],
        &provider,
        DependencyGraphConfig {
            max_depth: 0,
            max_nodes: 8,
            metadata_timeout: Duration::from_secs(600),
            max_concurrency: 1,
        },
    );
    let elapsed = started.elapsed();
    println!("ast19: {lines} depends lines resolved in {elapsed:?}");
    assert!(graph.is_ok(), "{graph:?}");
}
