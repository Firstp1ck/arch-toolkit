//! Dependency delta analysis: compare declared dependencies against the host.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

use crate::deps::{
    DepTest, get_installed_full_versions, host_architecture, parse_dep_spec,
    parse_pkgbuild_deps_for, parse_srcinfo_deps, parse_srcinfo_deps_for, run_deptest,
    version_satisfies,
};
use crate::types::dependency::PackageDependencies;
use crate::types::sandbox::{DependencyDelta, SandboxInfo};

/// What: Analyze a package's dependencies from PKGBUILD content.
///
/// Inputs:
/// - `package_name`: Package name for the report.
/// - `pkgbuild_text`: PKGBUILD content.
/// - `installed`: Set of installed package names (see `deps::get_installed_packages`).
/// - `provided`: Set of names provided by installed packages (see `deps::get_provided_packages`).
///
/// Output:
/// - `SandboxInfo` with per-category dependency deltas.
///
/// Details:
/// - Parses dependency arrays via `deps::parse_pkgbuild_deps_for` with
///   `deps::host_architecture()`, so `depends_<host arch>`-style arrays are included, and
///   delegates to [`analyze_dependencies`] per category.
/// - For a split PKGBUILD the arrays of every output are combined; prefer
///   [`analyze_srcinfo`] when a `.SRCINFO` is available.
///
/// # Example
///
/// ```
/// use arch_toolkit::sandbox::analyze_pkgbuild;
/// use std::collections::HashSet;
///
/// let pkgbuild = "depends=('glibc')\nmakedepends=('arch-toolkit-doc-missing>=1.70')";
/// let installed: HashSet<String> = HashSet::from(["glibc".to_string()]);
/// let provided = HashSet::new();
/// let info = analyze_pkgbuild("demo", pkgbuild, &installed, &provided);
/// assert_eq!(info.missing_packages(), ["arch-toolkit-doc-missing>=1.70"]);
/// ```
#[must_use]
pub fn analyze_pkgbuild<S: BuildHasher>(
    package_name: &str,
    pkgbuild_text: &str,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
) -> SandboxInfo {
    let (depends, makedepends, checkdepends, optdepends) =
        parse_pkgbuild_deps_for(pkgbuild_text, host_architecture()).into_parts();
    build_info(
        package_name,
        &depends,
        &makedepends,
        &checkdepends,
        &optdepends,
        installed,
        provided,
    )
}

/// What: Analyze a package's dependencies from .SRCINFO content.
///
/// Inputs:
/// - `package_name`: Package name for the report.
/// - `srcinfo_text`: .SRCINFO content.
/// - `installed`: Set of installed package names.
/// - `provided`: Set of names provided by installed packages.
///
/// Output:
/// - `SandboxInfo` with per-category dependency deltas.
///
/// Details:
/// - Reports the split-package output named `package_name` for the host architecture
///   (`deps::parse_srcinfo_deps_for` with `deps::host_architecture()`), following makepkg's
///   override rules, and delegates to [`analyze_dependencies`] per category.
/// - When the `.SRCINFO` has no `pkgname = <package_name>` section, every output and
///   architecture is aggregated via `deps::parse_srcinfo_deps`, as in 0.3.0.
/// - .SRCINFO is preferred over PKGBUILD when both are available (it is
///   machine-generated and unambiguous); fetch it via `deps::fetch_srcinfo`
///   when the `aur` feature is enabled.
///
/// # Example
///
/// ```
/// use arch_toolkit::sandbox::analyze_srcinfo;
/// use std::collections::HashSet;
///
/// let srcinfo = "pkgbase = demo\n\tdepends = glibc\n\tmakedepends = cmake";
/// let installed: HashSet<String> = HashSet::from(["glibc".to_string(), "cmake".to_string()]);
/// let provided = HashSet::new();
/// let info = analyze_srcinfo("demo", srcinfo, &installed, &provided);
/// assert!(info.is_ready_to_build());
/// ```
#[must_use]
pub fn analyze_srcinfo<S: BuildHasher>(
    package_name: &str,
    srcinfo_text: &str,
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
) -> SandboxInfo {
    let (depends, makedepends, checkdepends, optdepends) =
        parse_srcinfo_deps_for(srcinfo_text, package_name, host_architecture()).map_or_else(
            || parse_srcinfo_deps(srcinfo_text),
            PackageDependencies::into_parts,
        );
    build_info(
        package_name,
        &depends,
        &makedepends,
        &checkdepends,
        &optdepends,
        installed,
        provided,
    )
}

/// What: Assemble a `SandboxInfo` from parsed dependency arrays.
///
/// Inputs:
/// - `package_name`: Package name for the report.
/// - Parsed dependency arrays per category.
/// - `installed` / `provided`: Host package sets.
///
/// Output:
/// - `SandboxInfo` with all categories analyzed.
///
/// Details:
/// - Shared tail of the PKGBUILD and .SRCINFO entry points.
fn build_info<S: BuildHasher>(
    package_name: &str,
    depends: &[String],
    makedepends: &[String],
    checkdepends: &[String],
    optdepends: &[String],
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
) -> SandboxInfo {
    // One `pacman -Q` plus at most one batched `pacman -T` for all four categories.
    let host = HostState::query(
        &[depends, makedepends, checkdepends, optdepends],
        installed,
        provided,
    );
    SandboxInfo {
        package_name: package_name.to_string(),
        depends: analyze_with_host(depends, installed, provided, &host),
        makedepends: analyze_with_host(makedepends, installed, provided, &host),
        checkdepends: analyze_with_host(checkdepends, installed, provided, &host),
        optdepends: analyze_with_host(optdepends, installed, provided, &host),
    }
}

/// What: Batched host package state shared across dependency categories.
///
/// Inputs:
/// - Built by [`HostState::query`] from `pacman -Q` and one batched `pacman -T`.
///
/// Output:
/// - Installed full versions and `pacman -T` answers for the unresolved specs.
///
/// Details:
/// - Replaces per-dependency `pacman -Q <name>` / `pacman -Qi <name>` calls,
///   which multiplied into a subprocess storm on long dependency lists.
struct HostState {
    /// Installed package versions (`[epoch:]pkgver-pkgrel`, full version).
    versions: HashMap<String, String>,
    /// `pacman -T` answers for names and constraints local data could not decide.
    deptest: DepTest,
}

/// What: Split a declared dependency into its spec and parsed name/requirement.
///
/// Inputs:
/// - `dep_spec`: Declared spec, possibly with an optdepends `: description`.
///
/// Output:
/// - `(pkg_name, spec_name, version_req)`: the name from [`extract_package_name`], and the
///   name and requirement parsed from the text before `": "`.
///
/// Details:
/// - The `-T` query uses `spec_name + version_req`, the same spec [`analyze_with_host`]
///   looks up.
fn split_declared(dep_spec: &str) -> (String, String, String) {
    let spec_only = dep_spec
        .split_once(": ")
        .map_or(dep_spec, |(spec, _desc)| spec);
    let parsed = parse_dep_spec(spec_only);
    (
        extract_package_name(dep_spec),
        parsed.name,
        parsed.version_req,
    )
}

impl HostState {
    /// What: Query installed versions, then ask `pacman -T` about what remains unresolved.
    ///
    /// Inputs:
    /// - `categories`: Declared dependency lists that will be analyzed with this state.
    /// - `installed` / `provided`: Caller-supplied host sets.
    ///
    /// Output:
    /// - Populated state; empty versions and unanswered `-T` when pacman is unavailable.
    ///
    /// Details:
    /// - Queues (a) names that are neither in the caller sets nor in the `pacman -Q` snapshot
    ///   and (b) versioned specs the local full version does not satisfy (another package may
    ///   provide them). Zero `-T` subprocesses when nothing is queued, otherwise one per
    ///   bounded chunk shared across categories.
    fn query<S: BuildHasher>(
        categories: &[&[String]],
        installed: &HashSet<String, S>,
        provided: &HashSet<String, S>,
    ) -> Self {
        let versions = get_installed_full_versions();
        let mut queue = Vec::new();
        for dep_spec in categories.iter().flat_map(|category| category.iter()) {
            let (pkg_name, spec_name, version_req) = split_declared(dep_spec);
            let known = installed.contains(&pkg_name)
                || provided.contains(&pkg_name)
                || versions.contains_key(&pkg_name);
            if !known {
                queue.push(pkg_name.clone());
            }
            let locally_satisfied = version_req.is_empty()
                || versions
                    .get(&pkg_name)
                    .is_some_and(|version| version_satisfies(version, &version_req));
            if !locally_satisfied {
                queue.push(format!("{spec_name}{version_req}"));
            }
        }
        Self {
            versions,
            deptest: run_deptest(&queue),
        }
    }
}

/// What: Analyze dependency specs against the host environment.
///
/// Inputs:
/// - `deps`: Dependency specs as declared (may include version requirements
///   or optdepends `pkg: description` annotations).
/// - `installed`: Set of installed package names.
/// - `provided`: Set of names provided by installed packages.
///
/// Output:
/// - One `DependencyDelta` per spec.
///
/// Details:
/// - Membership comes from the caller sets, the `pacman -Q` snapshot, or `pacman -T`
///   (installed names and provides, alpm dependency semantics).
/// - Version constraints are parsed with `deps::parse_dep_spec` and checked
///   with `deps::version_satisfies` against the full `pacman -Q` version, or
///   confirmed by `pacman -T` when another package provides the dependency.
/// - Installed dependencies without a constraint have `version_satisfied = true`.
/// - Foreign (AUR/local) installed packages are evaluated like any other dependency.
/// - Host state is queried with `pacman -Q` for versions and one batched `pacman -T` for
///   provides and versioned constraints, and degrades gracefully when pacman is unavailable.
#[must_use]
pub fn analyze_dependencies<S: BuildHasher>(
    deps: &[String],
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
) -> Vec<DependencyDelta> {
    let host = HostState::query(&[deps], installed, provided);
    analyze_with_host(deps, installed, provided, &host)
}

/// What: Analyze dependency specs against pre-queried host state.
///
/// Inputs:
/// - `deps` / `installed` / `provided`: As in [`analyze_dependencies`].
/// - `host`: Batched installed-version and `pacman -T` state built for these specs.
///
/// Output:
/// - One `DependencyDelta` per spec.
///
/// Details:
/// - Shared core of [`analyze_dependencies`] and [`build_info`]; performs no
///   subprocess calls (everything comes from `host`).
fn analyze_with_host<S: BuildHasher>(
    deps: &[String],
    installed: &HashSet<String, S>,
    provided: &HashSet<String, S>,
    host: &HostState,
) -> Vec<DependencyDelta> {
    deps.iter()
        .map(|dep_spec| {
            let (pkg_name, spec_name, version_req) = split_declared(dep_spec);
            let is_installed = installed.contains(&pkg_name)
                || provided.contains(&pkg_name)
                || host.versions.contains_key(&pkg_name)
                || host.deptest.satisfied(&pkg_name) == Some(true);
            let installed_version = is_installed
                .then(|| host.versions.get(&pkg_name).cloned())
                .flatten();
            let version_satisfied = is_installed
                && (version_req.is_empty()
                    || installed_version
                        .as_deref()
                        .is_some_and(|version| version_satisfies(version, &version_req))
                    || host.deptest.satisfied(&format!("{spec_name}{version_req}")) == Some(true));
            DependencyDelta {
                name: dep_spec.clone(),
                is_installed,
                installed_version,
                version_satisfied,
            }
        })
        .collect()
}

/// What: Extract the bare package name from a dependency specification.
///
/// Inputs:
/// - `dep_spec`: Spec like `foo>=1.2`, `bar`, or `baz: enables feature X`.
///
/// Output:
/// - Package name without version requirements or optdepends description.
///
/// Details:
/// - Handles the optdepends `package: description` form first, then strips
///   version operators via `deps::parse_dep_spec`.
///
/// # Example
///
/// ```
/// use arch_toolkit::sandbox::extract_package_name;
///
/// assert_eq!(extract_package_name("python>=3.12"), "python");
/// assert_eq!(extract_package_name("cups: printing support"), "cups");
/// assert_eq!(extract_package_name("glibc"), "glibc");
/// ```
#[must_use]
pub fn extract_package_name(dep_spec: &str) -> String {
    let spec_only = dep_spec
        .split_once(':')
        .map_or(dep_spec, |(before, _)| before);
    parse_dep_spec(spec_only.trim()).name
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::test_support::{FakeReply, FakeTools, ToolPathGuard};

    /// What: Fake host with no installed packages and nothing satisfied by `pacman -T`.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - The fake-tool directory and the `PATH` guard (keep both alive for the test).
    ///
    /// Details:
    /// - Keeps host packages from changing results; caller sets decide membership.
    #[cfg(unix)]
    fn empty_host() -> (FakeTools, ToolPathGuard) {
        let tools = FakeTools::new();
        tools.pacman_host("", &[]);
        let guard = tools.isolate_path();
        (tools, guard)
    }

    /// What: Owned spec list.
    ///
    /// Inputs:
    /// - `specs`: Spec strings.
    ///
    /// Output:
    /// - `Vec<String>`.
    ///
    /// Details:
    /// - None.
    #[cfg(unix)]
    fn specs(specs: &[&str]) -> Vec<String> {
        specs.iter().map(ToString::to_string).collect()
    }

    /// What: Number of pacman calls whose first argument is `operation`.
    ///
    /// Inputs:
    /// - `tools`: Fake-tool directory.
    /// - `operation`: First argument, e.g. `-T`.
    ///
    /// Output:
    /// - Matching call count.
    ///
    /// Details:
    /// - None.
    #[cfg(unix)]
    fn calls_of(tools: &FakeTools, operation: &str) -> usize {
        tools
            .invocations("pacman")
            .iter()
            .filter(|args| args.first().map(String::as_str) == Some(operation))
            .count()
    }

    /// What: Expected delta.
    ///
    /// Inputs:
    /// - Field values.
    ///
    /// Output:
    /// - `DependencyDelta`.
    ///
    /// Details:
    /// - None.
    #[cfg(unix)]
    fn delta(
        name: &str,
        installed: bool,
        version: Option<&str>,
        satisfied: bool,
    ) -> DependencyDelta {
        DependencyDelta {
            name: name.to_string(),
            is_installed: installed,
            installed_version: version.map(ToString::to_string),
            version_satisfied: satisfied,
        }
    }

    /// What: Fake pacman listing `libfoo` as installed and foreign.
    ///
    /// Inputs:
    /// - `tools`: Fake-tool directory.
    ///
    /// Output:
    /// - None.
    ///
    /// Details:
    /// - `-Qqm` lists `libfoo` (0.3.0 skipped such entries); `-T libfoo>=2.0` → 127.
    #[cfg(unix)]
    fn foreign_libfoo(tools: &FakeTools) {
        tools.canned(
            "pacman",
            &[
                ("-Q", FakeReply::ok("libfoo 1.0-1\n")),
                ("-Qqm", FakeReply::ok("libfoo\n")),
                ("-T libfoo>=2.0", FakeReply::new(127, "libfoo>=2.0\n", "")),
            ],
            &FakeReply::fail(1, "error: unexpected\n"),
        );
    }

    #[cfg(unix)]
    #[test]
    /// What: AST-11: a foreign package with an unmet constraint is reported (D9).
    ///
    /// Inputs:
    /// - Installed `{libfoo}`, `-Q` → `libfoo 1.0-1`, `-Qqm` → `libfoo`.
    ///
    /// Output:
    /// - One delta: installed, `Some("1.0-1")`, not satisfied.
    ///
    /// Details:
    /// - 0.3.0 dropped the entry because the package is foreign.
    fn ast11_foreign_unmet_constraint_reported() {
        let tools = FakeTools::new();
        foreign_libfoo(&tools);
        let _path_guard = tools.isolate_path();
        let installed: HashSet<String> = HashSet::from(["libfoo".to_string()]);

        let deltas = analyze_dependencies(&specs(&["libfoo>=2.0"]), &installed, &HashSet::new());
        assert_eq!(
            deltas,
            vec![delta("libfoo>=2.0", true, Some("1.0-1"), false)]
        );
    }

    #[cfg(unix)]
    #[test]
    /// What: AST-11: a foreign package with a satisfied constraint is reported (D9).
    ///
    /// Inputs:
    /// - Same fake as the unmet case; spec `libfoo>=0.5`.
    ///
    /// Output:
    /// - Satisfied delta; no `-T` call (the local version decides).
    ///
    /// Details:
    /// - D9 deliberately reports satisfied foreign entries too.
    fn ast11_foreign_satisfied_constraint_reported() {
        let tools = FakeTools::new();
        foreign_libfoo(&tools);
        let _path_guard = tools.isolate_path();
        let installed: HashSet<String> = HashSet::from(["libfoo".to_string()]);

        let deltas = analyze_dependencies(&specs(&["libfoo>=0.5"]), &installed, &HashSet::new());
        assert_eq!(
            deltas,
            vec![delta("libfoo>=0.5", true, Some("1.0-1"), true)]
        );
        assert_eq!(calls_of(&tools, "-T"), 0);
    }

    #[cfg(unix)]
    #[test]
    /// What: AST-02: an unversioned provided dependency is satisfied.
    ///
    /// Inputs:
    /// - Provided set `{rust}`, empty fake host.
    ///
    /// Output:
    /// - `{ is_installed: true, installed_version: None, version_satisfied: true }`.
    ///
    /// Details:
    /// - `DependencyDelta` documents `true` for installed deps without a constraint; 0.3.0
    ///   returned `false`.
    fn ast02_sandbox_provided_unversioned_satisfied() {
        let (_tools, _path_guard) = empty_host();
        let provided: HashSet<String> = HashSet::from(["rust".to_string()]);

        let deltas = analyze_dependencies(&specs(&["rust"]), &HashSet::new(), &provided);
        assert_eq!(deltas, vec![delta("rust", true, None, true)]);
    }

    #[cfg(unix)]
    #[test]
    /// What: AST-02: a versioned dependency satisfied only by a provider is checked by `-T`.
    ///
    /// Inputs:
    /// - Empty sets; fake `-T` satisfies `rust` and `rust>=1.80`; then only `rust`.
    ///
    /// Output:
    /// - Satisfied; then installed but not satisfied.
    ///
    /// Details:
    /// - 0.3.0 asked pacman for the owner of a file named `rust` and reported it missing.
    fn ast02_sandbox_provided_versioned_uses_deptest() {
        let empty: HashSet<String> = HashSet::new();
        {
            let tools = FakeTools::new();
            tools.pacman_host("", &["rust", "rust>=1.80"]);
            let _path_guard = tools.isolate_path();
            let deltas = analyze_dependencies(&specs(&["rust>=1.80"]), &empty, &empty);
            assert_eq!(deltas, vec![delta("rust>=1.80", true, None, true)]);
        }
        let tools = FakeTools::new();
        tools.pacman_host("", &["rust"]);
        let _path_guard = tools.isolate_path();
        let deltas = analyze_dependencies(&specs(&["rust>=1.80"]), &empty, &empty);
        assert_eq!(deltas, vec![delta("rust>=1.80", true, None, false)]);
    }

    #[cfg(unix)]
    #[test]
    /// What: The `pacman -Q` snapshot alone proves presence (W02-R2-2).
    ///
    /// Inputs:
    /// - Empty caller sets; `-Q` → `foo 1.2-1`; specs `foo` and `foo>=1.2`.
    ///
    /// Output:
    /// - Both installed with `Some("1.2-1")` and satisfied; zero `-T` calls.
    ///
    /// Details:
    /// - Stale caller sets must not hide a package the snapshot lists.
    fn sandbox_snapshot_proves_presence() {
        let tools = FakeTools::new();
        tools.pacman_host("foo 1.2-1\n", &[]);
        let _path_guard = tools.isolate_path();
        let empty: HashSet<String> = HashSet::new();

        let deltas = analyze_dependencies(&specs(&["foo", "foo>=1.2"]), &empty, &empty);
        assert_eq!(
            deltas,
            vec![
                delta("foo", true, Some("1.2-1"), true),
                delta("foo>=1.2", true, Some("1.2-1"), true),
            ]
        );
        assert_eq!(calls_of(&tools, "-T"), 0);
    }

    #[cfg(unix)]
    #[test]
    /// What: AST-04: sandbox versions keep the pkgrel.
    ///
    /// Inputs:
    /// - Installed `{glibc}`, `-Q` → `glibc 2.40-1`; spec `glibc>=2.40-2`.
    ///
    /// Output:
    /// - `Some("2.40-1")`, not satisfied (vercmp `2.40-1 2.40-2` = -1).
    ///
    /// Details:
    /// - 0.3.0 stripped the pkgrel and reported the requirement satisfied.
    fn ast04_sandbox_full_version() {
        let tools = FakeTools::new();
        tools.pacman_host("glibc 2.40-1\n", &[]);
        let _path_guard = tools.isolate_path();
        let installed: HashSet<String> = HashSet::from(["glibc".to_string()]);

        let deltas = analyze_dependencies(&specs(&["glibc>=2.40-2"]), &installed, &HashSet::new());
        assert_eq!(
            deltas,
            vec![delta("glibc>=2.40-2", true, Some("2.40-1"), false)]
        );
    }

    #[cfg(unix)]
    #[test]
    /// What: One report makes one `-Q` and at most one `-T`, and no other pacman call.
    ///
    /// Inputs:
    /// - PKGBUILD with six deps across three categories; first none installed, then all
    ///   listed by `-Q` with satisfying versions.
    ///
    /// Output:
    /// - One `-Q` and one `-T`; then one `-Q` and zero `-T`.
    ///
    /// Details:
    /// - The `-T` set is shared across categories.
    fn sandbox_one_deptest_per_report() {
        let pkgbuild =
            "depends=('a1' 'a2>=1')\nmakedepends=('b1' 'b2<3')\noptdepends=('c1: x' 'c2=1.0: y')";
        let empty: HashSet<String> = HashSet::new();
        {
            let tools = FakeTools::new();
            tools.pacman_host("", &[]);
            let _path_guard = tools.isolate_path();
            let info = analyze_pkgbuild("demo", pkgbuild, &empty, &empty);
            assert_eq!(info.missing_packages().len(), 4);
            assert_eq!(calls_of(&tools, "-Q"), 1);
            assert_eq!(calls_of(&tools, "-T"), 1);
            assert_eq!(tools.invocations("pacman").len(), 2);
        }
        let tools = FakeTools::new();
        tools.pacman_host(
            "a1 1-1\na2 1.5-1\nb1 2-1\nb2 2.9-1\nc1 1-1\nc2 1.0-3\n",
            &[],
        );
        let _path_guard = tools.isolate_path();
        let info = analyze_pkgbuild("demo", pkgbuild, &empty, &empty);
        assert!(info.is_ready_to_build());
        assert!(info.optdepends.iter().all(|delta| delta.version_satisfied));
        assert_eq!(calls_of(&tools, "-Q"), 1);
        assert_eq!(calls_of(&tools, "-T"), 0);
    }

    fn sets(installed: &[&str]) -> (HashSet<String>, HashSet<String>) {
        (
            installed.iter().map(ToString::to_string).collect(),
            HashSet::new(),
        )
    }

    #[test]
    /// What: Verify deltas report installed and missing dependencies.
    ///
    /// Inputs:
    /// - Specs with one installed and one missing package.
    ///
    /// Output:
    /// - Correct `is_installed` flags; missing entries have no version.
    ///
    /// Details:
    /// - Membership comes from the caller-provided installed set.
    fn membership() {
        #[cfg(unix)]
        let (_tools, _path_guard) = empty_host();
        let (installed, provided) = sets(&["glibc"]);
        let deps = vec![
            "glibc".to_string(),
            "definitely-not-installed-xyz".to_string(),
        ];
        let deltas = analyze_dependencies(&deps, &installed, &provided);
        assert_eq!(deltas.len(), 2);
        assert!(deltas[0].is_installed);
        assert!(!deltas[1].is_installed);
        assert!(deltas[1].installed_version.is_none());
        assert!(!deltas[1].version_satisfied);
    }

    #[test]
    /// What: Verify provided packages count as installed.
    ///
    /// Inputs:
    /// - Package present only in the provided set.
    ///
    /// Output:
    /// - Delta marked installed.
    ///
    /// Details:
    /// - Uses a fixture-only virtual name so host pacman state cannot make the test pass accidentally.
    fn provided_counts_as_installed() {
        #[cfg(unix)]
        let (_tools, _path_guard) = empty_host();
        let installed: HashSet<String> = HashSet::new();
        let provided: HashSet<String> = HashSet::from(["arch-toolkit-virtual-fixture".to_string()]);
        let deltas = analyze_dependencies(
            &["arch-toolkit-virtual-fixture".to_string()],
            &installed,
            &provided,
        );
        assert!(deltas[0].is_installed);
    }

    #[test]
    /// What: Verify name extraction across spec forms.
    ///
    /// Inputs:
    /// - Version-constrained, plain, and optdepends-annotated specs.
    ///
    /// Output:
    /// - Bare package names.
    ///
    /// Details:
    /// - Mirrors Pacsea's `extract_package_name` behavior.
    fn name_extraction() {
        assert_eq!(extract_package_name("python>=3.12"), "python");
        assert_eq!(extract_package_name("qt6-base<7"), "qt6-base");
        assert_eq!(extract_package_name("libfoo=1.0"), "libfoo");
        assert_eq!(extract_package_name("cups: printing support"), "cups");
        assert_eq!(extract_package_name("  glibc  "), "glibc");
    }

    #[test]
    /// What: Verify full analysis from PKGBUILD text.
    ///
    /// Inputs:
    /// - PKGBUILD with depends/makedepends/optdepends and a partial installed set.
    ///
    /// Output:
    /// - Correct categories, missing list, and readiness flag.
    ///
    /// Details:
    /// - Exercises the Phase 2 parser integration end to end.
    fn pkgbuild_analysis() {
        #[cfg(unix)]
        let (_tools, _path_guard) = empty_host();
        let pkgbuild = r"
depends=('glibc' 'missing-dep-xyz')
makedepends=('cmake')
optdepends=('cups: printing support')
";
        let (installed, provided) = sets(&["glibc", "cmake"]);
        let info = analyze_pkgbuild("demo", pkgbuild, &installed, &provided);
        assert_eq!(info.package_name, "demo");
        assert_eq!(info.depends.len(), 2);
        assert_eq!(info.makedepends.len(), 1);
        assert_eq!(info.optdepends.len(), 1);
        assert_eq!(info.missing_packages(), ["missing-dep-xyz"]);
        assert!(!info.is_ready_to_build());
    }

    #[test]
    /// What: Verify full analysis from .SRCINFO text.
    ///
    /// Inputs:
    /// - .SRCINFO with all build deps present in the installed set.
    ///
    /// Output:
    /// - Ready-to-build report with no missing packages.
    ///
    /// Details:
    /// - Missing optdepends must not affect readiness.
    fn srcinfo_analysis() {
        #[cfg(unix)]
        let (_tools, _path_guard) = empty_host();
        let srcinfo = "pkgbase = demo\n\tdepends = glibc\n\tmakedepends = rust\n\toptdepends = cups: printing";
        let (installed, provided) = sets(&["glibc", "rust"]);
        let info = analyze_srcinfo("demo", srcinfo, &installed, &provided);
        assert!(info.is_ready_to_build());
        assert!(
            info.missing_packages().is_empty(),
            "ready package must have no missing packages"
        );
        assert_eq!(info.optdepends.len(), 1);
    }

    #[test]
    /// What: Verify empty input produces an empty, ready report.
    ///
    /// Inputs:
    /// - Empty PKGBUILD text.
    ///
    /// Output:
    /// - No deltas in any category; ready to build.
    ///
    /// Details:
    /// - Degenerate inputs must not panic.
    fn empty_input() {
        #[cfg(unix)]
        let (_tools, _path_guard) = empty_host();
        let (installed, provided) = sets(&[]);
        let info = analyze_pkgbuild("empty", "", &installed, &provided);
        assert!(
            info.depends.is_empty(),
            "depends should be empty, got {:?}",
            info.depends
        );
        assert!(info.is_ready_to_build());
    }
}
