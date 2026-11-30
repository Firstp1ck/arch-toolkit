//! Integration tests for the deps module.
//!
//! These tests verify that dependency resolution, reverse dependency analysis,
//! and package querying work correctly with real pacman commands (when available).
//! Note: Tests requiring pacman or network access are marked with `#[ignore]`.

#![cfg(feature = "deps")]

mod common;

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use arch_toolkit::deps::{
    DependencyGraphConfig, DependencyGraphDiagnosticKind, DependencyMetadata,
    DependencyMetadataProvider, DependencyMetadataResponse, DependencyResolver,
    ReverseDependencyAnalyzer, get_installed_packages, get_upgradable_packages,
};
use arch_toolkit::error::Result;
use arch_toolkit::{DependencySource, PackageRef, PackageSource};

/// Fixture-only metadata outcome returned by `FixtureMetadataProvider`.
#[derive(Clone)]
enum FixtureMetadataOutcome {
    /// Parsed metadata response.
    Found {
        /// Selected package name.
        package_name: String,
        /// Package provenance.
        source: DependencySource,
        /// Raw `.SRCINFO` payload.
        srcinfo: String,
    },
    /// Absent metadata response.
    Missing {
        /// Actionable absence reason.
        reason: String,
    },
    /// Deterministic transport or helper failure.
    Failure {
        /// Actionable failure message.
        message: String,
    },
}

/// Fixture-only batched metadata provider for public graph resolver tests.
struct FixtureMetadataProvider {
    /// Responses indexed by the requested package or virtual name.
    outcomes: BTreeMap<String, FixtureMetadataOutcome>,
    /// Per-run request log used to assert caching behavior.
    requests: Mutex<Vec<String>>,
}

impl FixtureMetadataProvider {
    /// What: Construct a metadata provider from deterministic fixture responses.
    ///
    /// Inputs:
    /// - `outcomes`: Metadata outcomes indexed by requested dependency name.
    ///
    /// Output:
    /// - Returns a provider with an empty request log.
    ///
    /// Details:
    /// - The provider does not execute commands or access the network.
    const fn new(outcomes: BTreeMap<String, FixtureMetadataOutcome>) -> Self {
        Self {
            outcomes,
            requests: Mutex::new(Vec::new()),
        }
    }

    /// What: Return every requested name in request order.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - The request log.
    ///
    /// Details:
    /// - A poisoned test mutex is treated as an empty log because the test must not panic.
    fn requested_names(&self) -> Vec<String> {
        self.requests
            .lock()
            .map_or_else(|_| Vec::new(), |requests| requests.clone())
    }

    /// What: Count metadata fetches for one requested package.
    ///
    /// Inputs:
    /// - `package`: Requested package or virtual dependency name.
    ///
    /// Output:
    /// - Returns the number of requests recorded for the name.
    ///
    /// Details:
    /// - A poisoned test mutex is treated as an empty log because the test must not panic.
    fn request_count(&self, package: &str) -> usize {
        self.requests.lock().map_or(0, |requests| {
            requests
                .iter()
                .filter(|name| name.as_str() == package)
                .count()
        })
    }
}

impl DependencyMetadataProvider for FixtureMetadataProvider {
    fn fetch_metadata(
        &self,
        requested_names: &[String],
        _timeout: Duration,
    ) -> Vec<DependencyMetadataResponse> {
        if let Ok(mut requests) = self.requests.lock() {
            requests.extend(requested_names.iter().cloned());
        }

        requested_names
            .iter()
            .map(|requested_name| match self.outcomes.get(requested_name) {
                Some(FixtureMetadataOutcome::Found {
                    package_name,
                    source,
                    srcinfo,
                }) => DependencyMetadataResponse::Found(DependencyMetadata::new(
                    requested_name,
                    package_name,
                    source.clone(),
                    srcinfo,
                )),
                Some(FixtureMetadataOutcome::Missing { reason }) => {
                    DependencyMetadataResponse::Missing {
                        requested_name: requested_name.clone(),
                        reason: reason.clone(),
                    }
                }
                Some(FixtureMetadataOutcome::Failure { message }) => {
                    DependencyMetadataResponse::Failure {
                        requested_name: requested_name.clone(),
                        message: message.clone(),
                    }
                }
                None => DependencyMetadataResponse::Missing {
                    requested_name: requested_name.clone(),
                    reason: "fixture has no metadata".to_string(),
                },
            })
            .collect()
    }
}

/// What: Outcomes of the transitive/provider/cache fixture.
///
/// Inputs:
/// - None.
///
/// Output:
/// - Outcomes by requested name.
///
/// Details:
/// - Shared by the fixture test and the wave 5 determinism golden.
fn transitive_outcomes() -> BTreeMap<String, FixtureMetadataOutcome> {
    BTreeMap::from([
        (
            "aur-root".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "aur-root".to_string(),
                source: DependencySource::Aur,
                srcinfo: "pkgbase = aur-root\npkgname = aur-root\npkgver = 1\npkgrel = 1\ndepends = shared>=1:2.0-3\ndepends = virtual-lib>=1\n".to_string(),
            },
        ),
        (
            "other-root".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "other-root".to_string(),
                source: DependencySource::Aur,
                srcinfo: "pkgbase = other-root\npkgname = other-root\npkgver = 1\npkgrel = 1\ndepends = shared<=1:3.0-1\n".to_string(),
            },
        ),
        (
            "shared".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "shared".to_string(),
                source: DependencySource::Aur,
                srcinfo: "pkgbase = shared\npkgname = shared\npkgver = 1:2.5\npkgrel = 4\ndepends = leaf\n".to_string(),
            },
        ),
        (
            "virtual-lib".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "real-provider".to_string(),
                source: DependencySource::Official {
                    repo: "extra".to_string(),
                },
                srcinfo: "pkgbase = real-provider\npkgname = real-provider\npkgver = 1\npkgrel = 1\nprovides = virtual-lib=1\n".to_string(),
            },
        ),
        (
            "leaf".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "leaf".to_string(),
                source: DependencySource::Aur,
                srcinfo: "pkgbase = leaf\npkgname = leaf\npkgver = 1\npkgrel = 1\n".to_string(),
            },
        ),
    ])
}

/// What: Outcomes of the diagnostics fixture (cycle, missing, malformed, failure, incompatible).
///
/// Inputs:
/// - None.
///
/// Output:
/// - Outcomes by requested name.
///
/// Details:
/// - Shared by the fixture test and the wave 5 determinism golden.
fn diagnostics_outcomes() -> BTreeMap<String, FixtureMetadataOutcome> {
    BTreeMap::from([
        (
            "cycle-root".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "cycle-root".to_string(),
                source: DependencySource::Aur,
                srcinfo: "pkgbase = cycle-root\npkgname = cycle-root\npkgver = 1\npkgrel = 1\ndepends = cycle-child\ndepends = shared>=1:3\ndepends = missing\ndepends = malformed\ndepends = network-failure\n".to_string(),
            },
        ),
        (
            "cycle-child".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "cycle-child".to_string(),
                source: DependencySource::Aur,
                srcinfo: "pkgbase = cycle-child\npkgname = cycle-child\npkgver = 1\npkgrel = 1\ndepends = cycle-root\ndepends = shared<1:3\n".to_string(),
            },
        ),
        (
            "shared".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "shared".to_string(),
                source: DependencySource::Aur,
                srcinfo: "pkgbase = shared\npkgname = shared\npkgver = 1:3\npkgrel = 1\n".to_string(),
            },
        ),
        (
            "missing".to_string(),
            FixtureMetadataOutcome::Missing {
                reason: "not indexed".to_string(),
            },
        ),
        (
            "malformed".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "malformed".to_string(),
                source: DependencySource::Aur,
                srcinfo: "pkgbase = malformed\npkgver = 1\n".to_string(),
            },
        ),
        (
            "network-failure".to_string(),
            FixtureMetadataOutcome::Failure {
                message: "network helper failed".to_string(),
            },
        ),
    ])
}

/// What: Outcomes of the split-package/conflict fixture.
///
/// Inputs:
/// - None.
///
/// Output:
/// - Outcomes by requested name.
///
/// Details:
/// - Shared by the fixture test and the wave 5 determinism golden.
fn split_outcomes() -> BTreeMap<String, FixtureMetadataOutcome> {
    BTreeMap::from([
        (
            "root".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "root".to_string(),
                source: DependencySource::Aur,
                srcinfo: "pkgbase = root\npkgname = root\npkgver = 1\npkgrel = 1\nconflicts = conflict-target\ndepends = split-output\ndepends = conflict-target\n".to_string(),
            },
        ),
        (
            "split-output".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "split-output".to_string(),
                source: DependencySource::Aur,
                srcinfo: "pkgbase = split-base\ndepends = base-shared\npkgname = split-other\ndepends = other-only\npkgname = split-output\ndepends = output-only\npkgver = 1\npkgrel = 1\n".to_string(),
            },
        ),
        (
            "conflict-target".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "conflict-target".to_string(),
                source: DependencySource::Local,
                srcinfo: "pkgbase = conflict-target\npkgname = conflict-target\npkgver = 1\npkgrel = 1\n".to_string(),
            },
        ),
        (
            "base-shared".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "base-shared".to_string(),
                source: DependencySource::Official {
                    repo: "core".to_string(),
                },
                srcinfo: "pkgbase = base-shared\npkgname = base-shared\npkgver = 1\npkgrel = 1\n".to_string(),
            },
        ),
        (
            "output-only".to_string(),
            FixtureMetadataOutcome::Found {
                package_name: "output-only".to_string(),
                source: DependencySource::Aur,
                srcinfo: "pkgbase = output-only\npkgname = output-only\npkgver = 1\npkgrel = 1\n".to_string(),
            },
        ),
    ])
}

/// Test that dependency resolver handles empty input gracefully.
#[test]
fn test_dependency_resolver_empty() -> Result<()> {
    let resolver = DependencyResolver::new();
    let result = resolver.resolve(&[])?;
    assert_eq!(result.dependencies.len(), 0);
    assert_eq!(result.conflicts.len(), 0);
    assert_eq!(result.missing.len(), 0);
    Ok(())
}

/// Test dependency resolution with a real package (requires pacman).
#[test]
#[ignore = "Requires pacman to be available"]
fn test_dependency_resolver_real_package() -> Result<()> {
    #[cfg(unix)]
    let _host = common::fake_tools::ToolPathGuard::host();
    let resolver = DependencyResolver::new();
    let packages = vec![PackageRef {
        name: "pacman".to_string(),
        version: "6.1.0".to_string(),
        source: PackageSource::Official {
            repo: "core".to_string(),
            arch: "x86_64".to_string(),
        },
    }];

    let result = resolver.resolve(&packages)?;
    // Should find some dependencies for pacman
    println!(
        "Found {} dependencies for pacman",
        result.dependencies.len()
    );
    assert!(!result.dependencies.is_empty());
    Ok(())
}

/// Test dependency resolution with multiple packages (requires pacman).
#[test]
#[ignore = "Requires pacman to be available"]
fn test_dependency_resolver_multiple_packages() -> Result<()> {
    #[cfg(unix)]
    let _host = common::fake_tools::ToolPathGuard::host();
    let resolver = DependencyResolver::new();
    let packages = vec![
        PackageRef {
            name: "pacman".to_string(),
            version: "6.1.0".to_string(),
            source: PackageSource::Official {
                repo: "core".to_string(),
                arch: "x86_64".to_string(),
            },
        },
        PackageRef {
            name: "glibc".to_string(),
            version: "2.38".to_string(),
            source: PackageSource::Official {
                repo: "core".to_string(),
                arch: "x86_64".to_string(),
            },
        },
    ];

    let result = resolver.resolve(&packages)?;
    println!(
        "Found {} dependencies for {} packages",
        result.dependencies.len(),
        packages.len()
    );
    // Should find dependencies
    assert!(!result.dependencies.is_empty());
    Ok(())
}

/// Test dependency resolver with custom configuration.
#[test]
fn test_dependency_resolver_with_config() -> Result<()> {
    use arch_toolkit::ResolverConfig;

    let config = ResolverConfig {
        include_optdepends: true,
        include_makedepends: false,
        include_checkdepends: false,
        max_depth: 0,
        pkgbuild_cache: None,
        check_aur: false,
    };

    let resolver = DependencyResolver::with_config(config);
    let result = resolver.resolve(&[])?;
    assert_eq!(result.dependencies.len(), 0);
    Ok(())
}

/// Test graph resolution with direct, transitive, duplicate, and provided dependencies.
#[test]
fn test_graph_resolver_fixture_transitive_provider_and_cache() -> Result<()> {
    let outcomes = transitive_outcomes();
    let provider = FixtureMetadataProvider::new(outcomes);
    let resolver = DependencyResolver::new();
    let roots = vec![
        PackageRef::aur("other-root", "1"),
        PackageRef::aur("aur-root", "1"),
    ];

    let graph = resolver.resolve_graph(
        &roots,
        &provider,
        DependencyGraphConfig {
            max_depth: 4,
            max_nodes: 16,
            metadata_timeout: Duration::from_secs(1),
            max_concurrency: 2,
        },
    )?;

    assert_eq!(
        graph
            .nodes
            .iter()
            .map(|node| node.name.as_str())
            .collect::<Vec<_>>(),
        vec!["aur-root", "leaf", "other-root", "real-provider", "shared"]
    );
    assert_eq!(provider.request_count("shared"), 1);
    assert!(graph.nodes.iter().any(|node| {
        node.name == "real-provider"
            && node.provenance.provider.as_deref() == Some("real-provider")
            && node.provenance.requested_name == "virtual-lib"
    }));
    assert!(
        graph.diagnostics.is_empty(),
        "diagnostics should be empty, got {:?}",
        graph.diagnostics
    );
    assert_eq!(graph.render_tree(), graph.render_tree());
    assert!(graph.render_tree().contains("real-provider"));
    Ok(())
}

/// Test structured fixture diagnostics for malformed, missing, failed, cyclic, and incompatible metadata.
#[test]
fn test_graph_resolver_fixture_diagnostics_and_bounds() -> Result<()> {
    let outcomes = diagnostics_outcomes();
    let provider = FixtureMetadataProvider::new(outcomes);
    let graph = DependencyResolver::new().resolve_graph(
        &[PackageRef::aur("cycle-root", "1")],
        &provider,
        DependencyGraphConfig {
            max_depth: 4,
            max_nodes: 16,
            metadata_timeout: Duration::from_secs(1),
            max_concurrency: 1,
        },
    )?;

    let kinds = graph
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.kind)
        .collect::<Vec<_>>();
    assert!(kinds.contains(&DependencyGraphDiagnosticKind::Cycle));
    assert!(kinds.contains(&DependencyGraphDiagnosticKind::MissingMetadata));
    assert!(kinds.contains(&DependencyGraphDiagnosticKind::MalformedSrcinfo));
    assert!(kinds.contains(&DependencyGraphDiagnosticKind::MetadataFailure));
    assert!(kinds.contains(&DependencyGraphDiagnosticKind::IncompatibleConstraints));
    Ok(())
}

/// Test split-package selection, conflicts, and graph safety bounds through public fixtures.
#[test]
fn test_graph_resolver_fixture_split_conflicts_and_limits() -> Result<()> {
    let outcomes = split_outcomes();
    let provider = FixtureMetadataProvider::new(outcomes);
    let resolver = DependencyResolver::new();
    let roots = [PackageRef::aur("root", "1")];

    let graph = resolver.resolve_graph(&roots, &provider, DependencyGraphConfig::default())?;
    assert!(graph.nodes.iter().any(|node| {
        node.name == "split-output"
            && node.pkgbase.as_deref() == Some("split-base")
            && node.status == arch_toolkit::deps::DependencyGraphNodeStatus::Resolved
    }));
    assert!(!graph.nodes.iter().any(|node| node.name == "other-only"));
    assert!(
        graph
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == DependencyGraphDiagnosticKind::Conflict)
    );
    assert!(graph.nodes.iter().any(|node| {
        node.name == "root"
            && node.status == arch_toolkit::deps::DependencyGraphNodeStatus::Conflicting
    }));
    assert!(graph.nodes.iter().any(|node| {
        node.name == "conflict-target"
            && node.status == arch_toolkit::deps::DependencyGraphNodeStatus::Conflicting
    }));

    let depth_limited = resolver.resolve_graph(
        &roots,
        &provider,
        DependencyGraphConfig {
            max_depth: 0,
            max_nodes: 8,
            metadata_timeout: Duration::from_secs(1),
            max_concurrency: 1,
        },
    )?;
    assert!(
        depth_limited
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == DependencyGraphDiagnosticKind::DepthLimit)
    );

    let node_limited = resolver.resolve_graph(
        &roots,
        &provider,
        DependencyGraphConfig {
            max_depth: 4,
            max_nodes: 1,
            metadata_timeout: Duration::from_secs(1),
            max_concurrency: 1,
        },
    )?;
    assert!(
        node_limited
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == DependencyGraphDiagnosticKind::NodeLimit)
    );
    Ok(())
}

/// What: Build a found AUR metadata outcome from raw `.SRCINFO` text.
///
/// Inputs:
/// - `package_name`: Selected package output.
/// - `srcinfo`: Raw `.SRCINFO`.
///
/// Output:
/// - `(requested name, outcome)` for a `BTreeMap`.
///
/// Details:
/// - Requested name equals the selected package.
fn aur_found(package_name: &str, srcinfo: &str) -> (String, FixtureMetadataOutcome) {
    (
        package_name.to_string(),
        FixtureMetadataOutcome::Found {
            package_name: package_name.to_string(),
            source: DependencySource::Aur,
            srcinfo: srcinfo.to_string(),
        },
    )
}

/// What: `(to, version_req)` of every graph edge leaving `from`.
///
/// Inputs:
/// - `graph`: Resolved graph.
/// - `from`: Parent package.
///
/// Output:
/// - Edge targets with their constraints, in graph order.
///
/// Details:
/// - Test helper only.
fn edges_from(
    graph: &arch_toolkit::deps::DependencyGraphResolution,
    from: &str,
) -> Vec<(String, String)> {
    graph
        .edges
        .iter()
        .filter(|edge| edge.from == from)
        .map(|edge| (edge.to.clone(), edge.version_req.clone()))
        .collect()
}

/// What: A field set in a `pkgname` section replaces the pkgbase value in the graph.
///
/// Inputs:
/// - `pkgbase = base / depends = basedep / pkgname = foo / depends = foodep`.
///
/// Output:
/// - Edges from `foo`: only `foodep`; `basedep` is never requested.
///
/// Details:
/// - AST-V-01 reproduction; makepkg rule (the `suite-gui` builds do not inherit base
///   `depends`).
#[test]
fn astv01_graph_override_replaces_base() -> Result<()> {
    let outcomes = BTreeMap::from([
        aur_found(
            "foo",
            "pkgbase = base\ndepends = basedep\npkgname = foo\ndepends = foodep\npkgver = 1\npkgrel = 1\n",
        ),
        aur_found(
            "foodep",
            "pkgbase = foodep\npkgname = foodep\npkgver = 1\npkgrel = 1\n",
        ),
        aur_found(
            "basedep",
            "pkgbase = basedep\npkgname = basedep\npkgver = 1\npkgrel = 1\n",
        ),
    ]);
    let provider = FixtureMetadataProvider::new(outcomes);
    let graph = DependencyResolver::new().resolve_graph(
        &[PackageRef::aur("foo", "1")],
        &provider,
        DependencyGraphConfig::default(),
    )?;
    assert_eq!(
        edges_from(&graph, "foo"),
        vec![("foodep".to_string(), String::new())]
    );
    assert_eq!(provider.request_count("basedep"), 0);
    Ok(())
}

/// What: An empty override line clears the pkgbase field.
///
/// Inputs:
/// - `pkgbase = base / depends = basedep / pkgname = foo / depends = ` (empty).
///
/// Output:
/// - No edge from `foo`; no request for `""` or `basedep`.
///
/// Details:
/// - AST-V-01 reproduction; makepkg rule (`suite-docs` has no `depend`).
#[test]
fn astv01_graph_empty_override_clears() -> Result<()> {
    let outcomes = BTreeMap::from([
        aur_found(
            "foo",
            "pkgbase = base\ndepends = basedep\npkgname = foo\ndepends = \npkgver = 1\npkgrel = 1\n",
        ),
        aur_found(
            "basedep",
            "pkgbase = basedep\npkgname = basedep\npkgver = 1\npkgrel = 1\n",
        ),
    ]);
    let provider = FixtureMetadataProvider::new(outcomes);
    let graph = DependencyResolver::new().resolve_graph(
        &[PackageRef::aur("foo", "1")],
        &provider,
        DependencyGraphConfig::default(),
    )?;
    assert_eq!(edges_from(&graph, "foo"), Vec::<(String, String)>::new());
    assert_eq!(provider.request_count(""), 0);
    assert_eq!(provider.request_count("basedep"), 0);
    Ok(())
}

/// What: Graph optdepends request the package, not its description.
///
/// Inputs:
/// - Root optdepends `cups: printing support`, `foo>=1:2.0`, `bar>=1:2.0: desc`;
///   `include_optdepends: true`.
///
/// Output:
/// - Requests contain `cups`, `foo`, `bar` and never `printing support`; edges `root→foo`
///   and `root→bar` carry `>=1:2.0`.
///
/// Details:
/// - AST-07 reproduction; makepkg `optdepends.sh` splits at `:` followed by whitespace.
#[test]
fn ast07_graph_requests_optdepend_package() -> Result<()> {
    use arch_toolkit::ResolverConfig;

    let leaf = |name: &str| {
        aur_found(
            name,
            &format!("pkgbase = {name}\npkgname = {name}\npkgver = 1:2.5\npkgrel = 1\n"),
        )
    };
    let outcomes = BTreeMap::from([
        aur_found(
            "root",
            "pkgbase = root\npkgname = root\npkgver = 1\npkgrel = 1\noptdepends = cups: printing support\noptdepends = foo>=1:2.0\noptdepends = bar>=1:2.0: desc\n",
        ),
        leaf("cups"),
        leaf("foo"),
        leaf("bar"),
    ]);
    let provider = FixtureMetadataProvider::new(outcomes);
    let resolver = DependencyResolver::with_config(ResolverConfig {
        include_optdepends: true,
        include_makedepends: false,
        include_checkdepends: false,
        max_depth: 0,
        pkgbuild_cache: None,
        check_aur: false,
    });
    let graph = resolver.resolve_graph(
        &[PackageRef::aur("root", "1")],
        &provider,
        DependencyGraphConfig::default(),
    )?;
    let requested = provider.requested_names();
    for name in ["cups", "foo", "bar"] {
        assert!(
            requested.iter().any(|r| r == name),
            "{name} not in {requested:?}"
        );
    }
    assert!(
        !requested.iter().any(|r| r.contains("printing")),
        "{requested:?}"
    );
    let edges = edges_from(&graph, "root");
    assert!(
        edges.contains(&("foo".to_string(), ">=1:2.0".to_string())),
        "{edges:?}"
    );
    assert!(
        edges.contains(&("bar".to_string(), ">=1:2.0".to_string())),
        "{edges:?}"
    );
    Ok(())
}

/// Test reverse dependency analyzer with empty input.
#[test]
fn test_reverse_dependency_analyzer_empty() -> Result<()> {
    let analyzer = ReverseDependencyAnalyzer::new();
    let result = analyzer.analyze(&[])?;
    assert_eq!(result.dependents.len(), 0);
    assert_eq!(result.summaries.len(), 0);
    Ok(())
}

/// Test reverse dependency analysis with a real package (requires pacman).
#[test]
#[ignore = "Requires pacman to be available and package to be installed"]
fn test_reverse_dependency_analyzer_real_package() -> Result<()> {
    #[cfg(unix)]
    let _host = common::fake_tools::ToolPathGuard::host();
    let analyzer = ReverseDependencyAnalyzer::new();
    let packages = vec![PackageRef {
        name: "glibc".to_string(),
        version: "2.38".to_string(),
        source: PackageSource::Official {
            repo: "core".to_string(),
            arch: "x86_64".to_string(),
        },
    }];

    let result = analyzer.analyze(&packages)?;
    println!("Found {} dependents for glibc", result.dependents.len());
    // glibc should have many dependents
    assert!(!result.dependents.is_empty());
    Ok(())
}

/// Test reverse dependency analysis with uninstalled package.
#[test]
#[ignore = "Requires pacman to be available"]
fn test_reverse_dependency_analyzer_uninstalled_package() -> Result<()> {
    #[cfg(unix)]
    let _host = common::fake_tools::ToolPathGuard::host();
    let analyzer = ReverseDependencyAnalyzer::new();
    let packages = vec![PackageRef {
        name: "nonexistent-package-xyz123".to_string(),
        version: "1.0.0".to_string(),
        source: PackageSource::Official {
            repo: "extra".to_string(),
            arch: "x86_64".to_string(),
        },
    }];

    let result = analyzer.analyze(&packages)?;
    // An uninstalled target has no dependents, but analyze still reports one
    // zero-total summary per requested target.
    assert_eq!(result.dependents.len(), 0);
    assert_eq!(result.summaries.len(), 1);
    let summary = &result.summaries[0];
    assert_eq!(summary.package, "nonexistent-package-xyz123");
    assert_eq!(summary.direct_dependents, 0);
    assert_eq!(summary.transitive_dependents, 0);
    assert_eq!(summary.total_dependents, 0);
    Ok(())
}

/// Test reverse dependency analysis with multiple packages (requires pacman).
#[test]
#[ignore = "Requires pacman to be available and packages to be installed"]
fn test_reverse_dependency_analyzer_multiple_packages() -> Result<()> {
    #[cfg(unix)]
    let _host = common::fake_tools::ToolPathGuard::host();
    let analyzer = ReverseDependencyAnalyzer::new();
    let packages = vec![
        PackageRef {
            name: "glibc".to_string(),
            version: "2.38".to_string(),
            source: PackageSource::Official {
                repo: "core".to_string(),
                arch: "x86_64".to_string(),
            },
        },
        PackageRef {
            name: "bash".to_string(),
            version: "5.2".to_string(),
            source: PackageSource::Official {
                repo: "core".to_string(),
                arch: "x86_64".to_string(),
            },
        },
    ];

    let result = analyzer.analyze(&packages)?;
    println!(
        "Found {} dependents for {} packages",
        result.dependents.len(),
        packages.len()
    );
    // Should find dependents
    assert!(!result.dependents.is_empty());
    Ok(())
}

/// Test package querying functions (requires pacman).
#[test]
#[ignore = "Requires pacman to be available"]
fn test_get_installed_packages_integration() -> Result<()> {
    #[cfg(unix)]
    let _host = common::fake_tools::ToolPathGuard::host();
    let packages = get_installed_packages()?;
    // Should have at least some packages on a real system
    println!("Found {} installed packages", packages.len());
    // We can't assert exact count since it varies, but should be > 0
    assert!(!packages.is_empty());
    Ok(())
}

/// Test upgradable packages query (requires pacman).
#[test]
#[ignore = "Requires pacman to be available"]
fn test_get_upgradable_packages_integration() -> Result<()> {
    #[cfg(unix)]
    let _host = common::fake_tools::ToolPathGuard::host();
    let packages = get_upgradable_packages()?;
    // May be empty if system is up to date
    println!("Found {} upgradable packages", packages.len());
    // This is fine - just verify it doesn't crash
    Ok(())
}

/// Test graceful degradation when pacman is unavailable.
#[test]
fn test_graceful_degradation_no_pacman() {
    // This test verifies that functions handle missing pacman gracefully
    // by checking that they return empty results rather than panicking

    // Note: This is hard to test without actually removing pacman,
    // but the code should handle Command::new("pacman") failures gracefully
    // by returning empty sets or None

    // We can at least verify the functions exist and can be called
    let _resolver = DependencyResolver::new();
    let _analyzer = ReverseDependencyAnalyzer::new();
}

#[cfg(feature = "aur")]
mod aur_tests {
    use super::*;
    use arch_toolkit::deps::{fetch_srcinfo, parse_srcinfo};
    use reqwest::Client;

    /// Test fetching .SRCINFO from AUR (requires network access).
    #[tokio::test]
    #[ignore = "Requires network access"]
    async fn test_fetch_srcinfo_from_aur() -> Result<()> {
        let client = Client::new();
        let srcinfo: String = fetch_srcinfo(&client, "yay").await?;
        assert_ne!(srcinfo, "");

        // Should be valid .SRCINFO format
        let data = parse_srcinfo(&srcinfo);
        assert_eq!(data.pkgname, "yay");
        assert_ne!(data.pkgver, "");
        Ok(())
    }

    /// Test parsing fetched .SRCINFO.
    #[tokio::test]
    #[ignore = "Requires network access"]
    async fn test_parse_fetched_srcinfo() -> Result<()> {
        let client = Client::new();
        let srcinfo = fetch_srcinfo(&client, "paru").await?;
        let data = parse_srcinfo(&srcinfo);

        assert_eq!(data.pkgname, "paru");
        assert_ne!(data.pkgver, "");
        // Should have some dependencies
        println!("Found {} dependencies for paru", data.depends.len());
        Ok(())
    }

    /// Test fetching .SRCINFO for non-existent package.
    #[tokio::test]
    #[ignore = "Requires network access"]
    async fn test_fetch_srcinfo_nonexistent() {
        // Should return an error for non-existent packages
        let client = Client::new();
        let result: arch_toolkit::error::Result<String> =
            fetch_srcinfo(&client, "nonexistent-package-xyz123").await;
        assert!(result.is_err());
    }
}

/// Hermetic fake-tool tests for operand passing (AST-17).
#[cfg(unix)]
mod operand_tests {
    use super::common::fake_tools::{FakeReply, FakeTools};
    use arch_toolkit::deps::{
        DependencyResolver, batch_fetch_official_deps, determine_dependency_source,
        fetch_package_conflicts, get_installed_required_by, has_installed_required_by,
        is_package_installed_or_provided,
    };
    #[allow(deprecated)]
    use arch_toolkit::deps::{get_available_version, get_installed_version};
    use arch_toolkit::error::ArchToolkitError;
    use arch_toolkit::{DependencySource, PackageRef, PackageSource};
    use std::collections::{HashMap, HashSet};

    /// No recorded invocations.
    #[cfg(unix)]
    const NO_CALLS: [Vec<String>; 0] = [];

    /// What: Fake tool that parses options before `--` like the real one.
    ///
    /// Inputs:
    /// - `tools`: Fake-tool directory to add the tool to.
    /// - `name`: Tool name (`pacman`, `paru`, `yay`).
    /// - `replies`: Canned replies (matched with standalone `--` removed).
    ///
    /// Output:
    /// - None; the tool is written into `tools`.
    ///
    /// Details:
    /// - Unknown operands exit 1 with "not found"; `--help` before `--` prints usage, exit 0.
    fn getopt_tool(tools: &FakeTools, name: &str, replies: &[(&str, FakeReply)]) {
        tools.canned_getopt(
            name,
            replies,
            &FakeReply::fail(1, "error: package 'X' was not found\n"),
        );
    }

    /// What: Calls of `name` whose argv contains `operand`.
    ///
    /// Inputs:
    /// - `tools`: Fake-tool directory.
    /// - `name`: Tool name.
    /// - `operand`: Argument to look for.
    ///
    /// Output:
    /// - Matching raw argv lists.
    ///
    /// Details:
    /// - None.
    fn calls_with(tools: &FakeTools, name: &str, operand: &str) -> Vec<Vec<String>> {
        tools
            .invocations(name)
            .into_iter()
            .filter(|args| args.iter().any(|a| a == operand))
            .collect()
    }

    /// What: Owned argv for comparisons.
    ///
    /// Inputs:
    /// - `args`: Expected arguments.
    ///
    /// Output:
    /// - `Vec<String>`.
    ///
    /// Details:
    /// - None.
    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(ToString::to_string).collect()
    }

    /// What: `pacman -Si`/`-Qi` block for one package.
    ///
    /// Inputs:
    /// - `name`: Package name.
    /// - `repo`: Repository field.
    /// - `depends`: `Depends On` value.
    ///
    /// Output:
    /// - Info block ending in a blank line.
    ///
    /// Details:
    /// - Field layout as printed by pacman 7 with `LC_ALL=C`.
    fn info_block(name: &str, repo: &str, depends: &str) -> String {
        format!(
            "Repository      : {repo}\nName            : {name}\nVersion         : 1.0-1\nDepends On      : {depends}\nConflicts With  : None\nRequired By     : None\n\n"
        )
    }

    #[test]
    /// What: AST-17 reproduction: an option-like name is neither installed nor provided.
    ///
    /// Inputs:
    /// - `is_package_installed_or_provided("--help", ∅, ∅)` with a getopt-emulating pacman.
    ///
    /// Output:
    /// - `false`; no pacman call (neither `-Qqo` nor `-T`).
    ///
    /// Details:
    /// - 0.3.0 ran `pacman -Qqo --help` (usage, exit 0) and answered `true`.
    fn ast17_installed_or_provided_option_like_is_false() {
        let tools = FakeTools::new();
        getopt_tool(&tools, "pacman", &[]);
        let _path_guard = tools.isolate_path();
        let empty = HashSet::new();

        assert!(!is_package_installed_or_provided("--help", &empty, &empty));
        assert_eq!(tools.invocations("pacman"), NO_CALLS);
    }

    #[test]
    /// What: `pacman -T` receives `--` before the provided name.
    ///
    /// Inputs:
    /// - Fake pacman answering `-T libfoo.so` with exit 0 (satisfied).
    ///
    /// Output:
    /// - `true`; argv `["-T", "--", "libfoo.so"]`.
    ///
    /// Details:
    /// - Wave 2 replaced the `-Qqo` file-owner probe with `pacman -T`.
    fn ast17_installed_or_provided_passes_end_of_options() {
        let tools = FakeTools::new();
        getopt_tool(&tools, "pacman", &[("-T libfoo.so", FakeReply::ok(""))]);
        let _path_guard = tools.isolate_path();
        let empty = HashSet::new();

        assert!(is_package_installed_or_provided(
            "libfoo.so",
            &empty,
            &empty
        ));
        assert_eq!(
            tools.invocations("pacman"),
            vec![argv(&["-T", "--", "libfoo.so"])]
        );
    }

    #[test]
    /// What: AST-17 reproduction: option-like names are "not found" for `get_installed_version`.
    ///
    /// Inputs:
    /// - `get_installed_version("--help")`, then `"foo"` with fake output `foo 1.2-1`.
    ///
    /// Output:
    /// - `PackageNotFound`; then `Ok("1.2")` with argv `["-Q", "--", "foo"]`.
    ///
    /// Details:
    /// - 0.3.0 parsed pacman's usage line and returned `Ok("pacman {")`-style garbage.
    /// - Regression: the deprecated function keeps its 0.3.0 pkgrel stripping.
    #[allow(deprecated)]
    fn ast17_get_installed_version_option_like_is_not_found() {
        let tools = FakeTools::new();
        getopt_tool(
            &tools,
            "pacman",
            &[("-Q foo", FakeReply::ok("foo 1.2-1\n"))],
        );
        let _path_guard = tools.isolate_path();

        let err = get_installed_version("--help").expect_err("option-like name");
        assert!(
            matches!(err, ArchToolkitError::PackageNotFound { ref package } if package == "--help"),
            "{err:?}"
        );
        assert_eq!(get_installed_version("foo").expect("foo installed"), "1.2");
        assert_eq!(
            tools.invocations("pacman"),
            vec![argv(&["-Q", "--", "foo"])]
        );
    }

    #[test]
    /// What: `get_available_version` skips option-like names and passes `--`.
    ///
    /// Inputs:
    /// - `get_available_version("--help")`, `"-x"`, then `"foo"`.
    ///
    /// Output:
    /// - `None`, `None`, `Some("1.0")`; only argv `["-Si", "--", "foo"]` recorded.
    ///
    /// Details:
    /// - 0.3.0 ran `pacman -Si --help`, which exits 0 with usage text.
    #[allow(deprecated)]
    fn ast17_get_available_version_passes_end_of_options() {
        let tools = FakeTools::new();
        getopt_tool(
            &tools,
            "pacman",
            &[(
                "-Si foo",
                FakeReply::ok(&info_block("foo", "extra", "None")),
            )],
        );
        let _path_guard = tools.isolate_path();

        assert_eq!(get_available_version("--help"), None);
        assert_eq!(get_available_version("-x"), None);
        assert_eq!(get_available_version("foo").as_deref(), Some("1.0"));
        assert_eq!(
            tools.invocations("pacman"),
            vec![argv(&["-Si", "--", "foo"])]
        );
    }

    #[test]
    /// What: `determine_dependency_source` spawns nothing for option-like names.
    ///
    /// Inputs:
    /// - `"--help"` not installed; `foo` installed with `-Qi` repository `extra`.
    ///
    /// Output:
    /// - `(Aur, false)` with no call; `(Official { extra }, false)` with argv `-Qi -- foo`.
    ///
    /// Details:
    /// - None.
    fn ast17_dependency_source_option_like_has_no_subprocess() {
        let tools = FakeTools::new();
        getopt_tool(
            &tools,
            "pacman",
            &[(
                "-Si foo",
                FakeReply::ok(&info_block("foo", "extra", "None")),
            )],
        );
        let _path_guard = tools.isolate_path();

        let not_installed: HashSet<String> = HashSet::new();
        assert_eq!(
            determine_dependency_source("--help", &not_installed),
            (DependencySource::Aur, false)
        );
        assert_eq!(tools.invocations("pacman"), NO_CALLS);

        let installed: HashSet<String> = HashSet::from(["foo".to_string()]);
        assert_eq!(
            determine_dependency_source("foo", &installed),
            (
                DependencySource::Official {
                    repo: "extra".to_string()
                },
                false
            )
        );
        // AST-18 (wave 5): installed packages are classified through the sync databases.
        assert_eq!(
            tools.invocations("pacman"),
            vec![argv(&["-Si", "--", "foo"])]
        );
    }

    #[test]
    /// What: Required-by wrappers skip `-Qi` for option-like names and pass `--` otherwise.
    ///
    /// Inputs:
    /// - Fake pacman: `-Qq` lists `root` and `lib`; `-Qi lib` reports `Required By: root`.
    ///
    /// Output:
    /// - `--help`: `false` / empty, no `-Qi` call; `lib`: `true` / `["root"]`, argv `-Qi -- lib`.
    ///
    /// Details:
    /// - The operand-free `-Qq` calls made by the wrappers are expected and answered.
    fn ast17_required_by_option_like() {
        let tools = FakeTools::new();
        getopt_tool(
            &tools,
            "pacman",
            &[
                ("-Qq", FakeReply::ok("root\nlib\n")),
                (
                    "-Qi lib",
                    FakeReply::ok(
                        "Name            : lib\nVersion         : 1.0-1\nRequired By     : root\n\n",
                    ),
                ),
            ],
        );
        let _path_guard = tools.isolate_path();

        assert!(!has_installed_required_by("--help"));
        assert_eq!(get_installed_required_by("--help"), Vec::<String>::new());
        assert!(
            !tools
                .invocations("pacman")
                .iter()
                .any(|args| args.first().map(String::as_str) == Some("-Qi")),
            "{:?}",
            tools.invocations("pacman")
        );

        assert!(has_installed_required_by("lib"));
        assert_eq!(get_installed_required_by("lib"), vec!["root".to_string()]);
        assert!(
            tools
                .invocations("pacman")
                .contains(&argv(&["-Qi", "--", "lib"]))
        );
    }

    #[test]
    /// What: `batch_fetch_official_deps` drops option-like names from each chunk.
    ///
    /// Inputs:
    /// - `["r1", "--help", "r2"]` with fake `-Si r1 r2`; then `["--help"]` alone.
    ///
    /// Output:
    /// - Entries for `r1` and `r2` with argv `-Si -- r1 r2`; empty map and no call for `--help`.
    ///
    /// Details:
    /// - With `--` a single unknown name fails the batch (`pacman -Si -- glibc --help` exits 1).
    fn ast17_batch_official_deps_filters_option_like() {
        let tools = FakeTools::new();
        let both = format!(
            "{}{}",
            info_block("r1", "extra", "glibc"),
            info_block("r2", "extra", "bash")
        );
        getopt_tool(&tools, "pacman", &[("-Si r1 r2", FakeReply::ok(&both))]);
        let _path_guard = tools.isolate_path();

        assert_eq!(batch_fetch_official_deps(&["--help"]), HashMap::new());
        assert_eq!(tools.invocations("pacman"), NO_CALLS);

        let deps = batch_fetch_official_deps(&["r1", "--help", "r2"]);
        assert_eq!(deps.get("r1"), Some(&vec!["glibc".to_string()]));
        assert_eq!(deps.get("r2"), Some(&vec!["bash".to_string()]));
        assert_eq!(
            tools.invocations("pacman"),
            vec![argv(&["-Si", "--", "r1", "r2"])]
        );
    }

    #[test]
    /// What: Conflict queries pass `--` for local, official and AUR sources.
    ///
    /// Inputs:
    /// - Fake pacman, paru and yay with no conflicts for `x`; then `"-x"` for each source.
    ///
    /// Output:
    /// - argv `-Qi -- x`, `-Si -- x`, `paru -Si -- x`, `yay -Si -- x`; no `-Si`/`-Qi` for `-x`.
    ///
    /// Details:
    /// - `--version` probes from helper detection are ignored.
    fn ast17_conflicts_pass_end_of_options() {
        let tools = FakeTools::new();
        let block = info_block("x", "extra", "None");
        for tool in ["pacman", "paru", "yay"] {
            getopt_tool(
                &tools,
                tool,
                &[
                    ("-Qi x", FakeReply::ok(&block)),
                    ("-Si x", FakeReply::ok(&block)),
                ],
            );
        }
        let _path_guard = tools.isolate_path();
        let local = PackageSource::Official {
            repo: "local".into(),
            arch: "x86_64".into(),
        };
        let extra = PackageSource::Official {
            repo: "extra".into(),
            arch: "x86_64".into(),
        };

        for source in [&local, &extra, &PackageSource::Aur] {
            assert_eq!(fetch_package_conflicts("-x", source), Vec::<String>::new());
        }
        for tool in ["pacman", "paru", "yay"] {
            assert_eq!(calls_with(&tools, tool, "-x"), NO_CALLS, "{tool}");
        }

        assert_eq!(fetch_package_conflicts("x", &local), Vec::<String>::new());
        assert_eq!(fetch_package_conflicts("x", &extra), Vec::<String>::new());
        assert_eq!(
            fetch_package_conflicts("x", &PackageSource::Aur),
            Vec::<String>::new()
        );
        assert_eq!(
            calls_with(&tools, "pacman", "x"),
            vec![argv(&["-Qi", "--", "x"]), argv(&["-Si", "--", "x"])]
        );
        for helper in ["paru", "yay"] {
            assert_eq!(
                calls_with(&tools, helper, "x"),
                vec![argv(&["-Si", "--", "x"])],
                "{helper}"
            );
        }
    }

    #[test]
    /// What: `DependencyResolver::resolve` passes `--` on every operand-taking query.
    ///
    /// Inputs:
    /// - Packages `loc` (local), `off` (extra) and `aurpkg` (AUR, fake paru); fake pacman
    ///   also answers the operand-free `-Qq`, `-Qu`, `-Q`, `-Qqm` calls.
    ///
    /// Output:
    /// - pacman argv `-Qi -- loc` and `-Si -- off`; paru argv `-Si -- aurpkg`.
    ///
    /// Details:
    /// - None.
    fn ast17_resolver_passes_end_of_options() -> arch_toolkit::error::Result<()> {
        let tools = FakeTools::new();
        getopt_tool(
            &tools,
            "pacman",
            &[
                ("-Qq", FakeReply::ok("loc\n")),
                ("-Qu", FakeReply::ok("")),
                ("-Q", FakeReply::ok("loc 1.0-1\n")),
                ("-Qqm", FakeReply::ok("")),
                (
                    "-Qi loc",
                    FakeReply::ok(&info_block("loc", "local", "glibc")),
                ),
                (
                    "-Si off",
                    FakeReply::ok(&info_block("off", "extra", "bash")),
                ),
            ],
        );
        getopt_tool(
            &tools,
            "paru",
            &[(
                "-Si aurpkg",
                FakeReply::ok(&info_block("aurpkg", "aur", "zlib")),
            )],
        );
        let _path_guard = tools.isolate_path();
        let package = |name: &str, source: PackageSource| PackageRef {
            name: name.to_string(),
            version: "1.0".to_string(),
            source,
        };

        DependencyResolver::new().resolve(&[
            package(
                "loc",
                PackageSource::Official {
                    repo: "local".into(),
                    arch: "x86_64".into(),
                },
            ),
            package(
                "off",
                PackageSource::Official {
                    repo: "extra".into(),
                    arch: "x86_64".into(),
                },
            ),
            package("aurpkg", PackageSource::Aur),
        ])?;

        let pacman = tools.invocations("pacman");
        assert!(pacman.contains(&argv(&["-Qi", "--", "loc"])), "{pacman:?}");
        assert!(pacman.contains(&argv(&["-Si", "--", "off"])), "{pacman:?}");
        let paru = tools.invocations("paru");
        assert!(paru.contains(&argv(&["-Si", "--", "aurpkg"])), "{paru:?}");
        for call in pacman.iter().chain(paru.iter()) {
            if let Some(position) = call
                .iter()
                .position(|a| a == "loc" || a == "off" || a == "aurpkg")
            {
                assert_eq!(
                    call.get(position.wrapping_sub(1)).map(String::as_str),
                    Some("--"),
                    "{call:?}"
                );
            }
        }
        Ok(())
    }
}

/// Hermetic fake-pacman tests for version-correct dependency satisfaction (wave 2).
#[cfg(unix)]
mod satisfaction_tests {
    use super::common::fake_tools::{FakeReply, FakeTools};
    use arch_toolkit::deps::{
        determine_status, get_available_full_version, get_installed_full_version,
        get_installed_full_versions, is_package_installed_or_provided,
    };
    use arch_toolkit::types::DependencyStatus;
    use std::collections::HashSet;

    /// What: Owned set of names.
    ///
    /// Inputs:
    /// - `names`: Set members.
    ///
    /// Output:
    /// - `HashSet<String>`.
    ///
    /// Details:
    /// - None.
    fn set(names: &[&str]) -> HashSet<String> {
        names.iter().map(ToString::to_string).collect()
    }

    /// What: Fake pacman with canned replies; any other call fails like "not found".
    ///
    /// Inputs:
    /// - `tools`: Fake-tool directory.
    /// - `replies`: Canned replies (standalone `--` removed before matching).
    ///
    /// Output:
    /// - None.
    ///
    /// Details:
    /// - None.
    fn pacman(tools: &FakeTools, replies: &[(&str, FakeReply)]) {
        tools.canned(
            "pacman",
            replies,
            &FakeReply::fail(1, "error: package 'X' was not found\n"),
        );
    }

    /// What: Calls whose first argument is `operation`.
    ///
    /// Inputs:
    /// - `tools`: Fake-tool directory.
    /// - `operation`: First argument, e.g. `-T`.
    ///
    /// Output:
    /// - Number of matching pacman calls.
    ///
    /// Details:
    /// - None.
    fn calls_of(tools: &FakeTools, operation: &str) -> usize {
        tools
            .invocations("pacman")
            .iter()
            .filter(|args| args.first().map(String::as_str) == Some(operation))
            .count()
    }

    /// What: Fake pacman answering the three AST-04 version queries.
    ///
    /// Inputs:
    /// - `tools`: Fake-tool directory.
    ///
    /// Output:
    /// - None.
    ///
    /// Details:
    /// - `-Q foo` → `foo 1.2-1`, `-Q` lists `foo` and `bar 1:2.0-3`, `-Si foo` → `1:1.3-2`.
    fn version_queries(tools: &FakeTools) {
        pacman(
            tools,
            &[
                ("-Q foo", FakeReply::ok("foo 1.2-1\n")),
                ("-Q", FakeReply::ok("foo 1.2-1\nbar 1:2.0-3\n")),
                (
                    "-Si foo",
                    FakeReply::ok(
                        "Repository      : extra\nName            : foo\nVersion         : 1:1.3-2\nDepends On      : None\n\n",
                    ),
                ),
            ],
        );
    }

    #[test]
    /// What: AST-04: the full-version queries keep epoch and pkgrel.
    ///
    /// Inputs:
    /// - [`version_queries`] fake.
    ///
    /// Output:
    /// - `1.2-1`, `1:2.0-3`, `1:1.3-2`; operand calls pass `--`.
    ///
    /// Details:
    /// - None.
    fn ast04_full_version_keeps_pkgrel() {
        let tools = FakeTools::new();
        version_queries(&tools);
        let _path_guard = tools.isolate_path();

        assert_eq!(
            get_installed_full_version("foo").expect("foo installed"),
            "1.2-1"
        );
        assert_eq!(
            get_installed_full_versions().get("bar").map(String::as_str),
            Some("1:2.0-3")
        );
        assert_eq!(
            get_available_full_version("foo").as_deref(),
            Some("1:1.3-2")
        );
        let calls = tools.invocations("pacman");
        assert!(calls.contains(&vec!["-Q".to_string(), "--".to_string(), "foo".to_string()]));
        assert!(calls.contains(&vec![
            "-Si".to_string(),
            "--".to_string(),
            "foo".to_string()
        ]));
    }

    #[test]
    /// What: AST-04 regression pin: the deprecated queries keep their 0.3.0 output.
    ///
    /// Inputs:
    /// - [`version_queries`] fake.
    ///
    /// Output:
    /// - `1.2`, `1:2.0`, `1:1.3` (text before the first `-`).
    ///
    /// Details:
    /// - Calls the deprecated functions on purpose.
    #[allow(deprecated)]
    fn ast04_deprecated_functions_unchanged() {
        use arch_toolkit::deps::{
            get_available_version, get_installed_version, get_installed_versions,
        };
        let tools = FakeTools::new();
        version_queries(&tools);
        let _path_guard = tools.isolate_path();

        assert_eq!(get_installed_version("foo").expect("foo installed"), "1.2");
        assert_eq!(
            get_installed_versions().get("bar").map(String::as_str),
            Some("1:2.0")
        );
        assert_eq!(get_available_version("foo").as_deref(), Some("1:1.3"));
    }

    #[test]
    /// What: AST-04: `determine_status` enforces the pkgrel of a requirement.
    ///
    /// Inputs:
    /// - Installed `{foo}`, `pacman -Q foo` → `foo 1.2-1`, `pacman -T foo>=1.2-2` → 127.
    ///
    /// Output:
    /// - `ToUpgrade { current: "1.2-1", required: ">=1.2-2" }` (vercmp `1.2-1 1.2-2` = -1);
    ///   `>=1.2` → `Installed { "1.2-1" }` without a `-T` call.
    ///
    /// Details:
    /// - 0.3.0 stripped the pkgrel and returned `Installed { "1.2" }`.
    fn ast04_determine_status_enforces_pkgrel() {
        let tools = FakeTools::new();
        pacman(
            &tools,
            &[
                ("-Q foo", FakeReply::ok("foo 1.2-1\n")),
                ("-T foo>=1.2-2", FakeReply::new(127, "foo>=1.2-2\n", "")),
            ],
        );
        let _path_guard = tools.isolate_path();
        let installed = set(&["foo"]);
        let empty = set(&[]);

        assert_eq!(
            determine_status("foo", ">=1.2-2", &installed, &empty, &empty),
            DependencyStatus::ToUpgrade {
                current: "1.2-1".to_string(),
                required: ">=1.2-2".to_string(),
            }
        );
        let before = calls_of(&tools, "-T");
        assert_eq!(
            determine_status("foo", ">=1.2", &installed, &empty, &empty),
            DependencyStatus::Installed {
                version: "1.2-1".to_string()
            }
        );
        assert_eq!(calls_of(&tools, "-T"), before, "local version decided");
    }

    #[test]
    /// What: AST-02: provides count, file ownership does not.
    ///
    /// Inputs:
    /// - Fake `-T rust-nightly` → 0, `-T true` → 127 `true`; every other call (including a
    ///   `-Qqo` regression) prints `coreutils` and exits 0.
    ///
    /// Output:
    /// - `rust-nightly` installed-or-provided, `true` not; no `-Qqo` call.
    ///
    /// Details:
    /// - 0.3.0 asked `pacman -Qqo`, which reports the owner of `/usr/bin/true`.
    fn ast02_provides_not_file_ownership() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[
                ("-T rust-nightly", FakeReply::ok("")),
                ("-T true", FakeReply::new(127, "true\n", "")),
            ],
            &FakeReply::ok("coreutils\n"),
        );
        let _path_guard = tools.isolate_path();
        let empty = set(&[]);

        assert!(is_package_installed_or_provided(
            "rust-nightly",
            &empty,
            &empty
        ));
        assert!(!is_package_installed_or_provided("true", &empty, &empty));
        assert_eq!(calls_of(&tools, "-Qqo"), 0);
    }

    #[test]
    /// What: AST-02: an unconfirmed requirement is never `Installed`.
    ///
    /// Inputs:
    /// - Empty sets, `-T true true>=99` → 127 both; then caller-injected `{virt}` with
    ///   `-Q virt` failing and `-T virt>=99` → 127.
    ///
    /// Output:
    /// - `ToInstall`; then `ToUpgrade { current: "installed", required: ">=99" }`.
    ///
    /// Details:
    /// - 0.3.0 returned `Installed { "installed" }` for the second case.
    fn ast02_determine_status_unknown_version_not_installed() {
        let tools = FakeTools::new();
        pacman(
            &tools,
            &[
                (
                    "-T true true>=99",
                    FakeReply::new(127, "true\ntrue>=99\n", ""),
                ),
                ("-T virt>=99", FakeReply::new(127, "virt>=99\n", "")),
            ],
        );
        let _path_guard = tools.isolate_path();
        let empty = set(&[]);

        assert_eq!(
            determine_status("true", ">=99", &empty, &empty, &empty),
            DependencyStatus::ToInstall
        );
        assert_eq!(
            determine_status("virt", ">=99", &set(&["virt"]), &empty, &empty),
            DependencyStatus::ToUpgrade {
                current: "installed".to_string(),
                required: ">=99".to_string(),
            }
        );
    }

    #[test]
    /// What: A provider's version from `pacman -Q <name>` does not decide a requirement.
    ///
    /// Inputs:
    /// - Empty sets; `pacman -Q rust` prints the provider line `rustup 1.29.3-1` (pacman falls
    ///   back to a satisfier); `-T rust rust>=1.20` → 127 `rust>=1.20`.
    ///
    /// Output:
    /// - `ToUpgrade { current: "installed", required: ">=1.20" }`.
    ///
    /// Details:
    /// - Host evidence: `pacman -Q rust` prints `rustup …` while `pacman -T -- 'rust>=1.70'`
    ///   exits 127 (rustup provides an unversioned `rust`). 0.3.0 compared rustup's version
    ///   and returned `Installed`.
    fn ast02_determine_status_ignores_provider_version() {
        let tools = FakeTools::new();
        pacman(
            &tools,
            &[
                ("-Q rust", FakeReply::ok("rustup 1.29.3-1\n")),
                (
                    "-T rust rust>=1.20",
                    FakeReply::new(127, "rust>=1.20\n", ""),
                ),
            ],
        );
        let _path_guard = tools.isolate_path();
        let empty = set(&[]);

        assert_eq!(
            determine_status("rust", ">=1.20", &empty, &empty, &empty),
            DependencyStatus::ToUpgrade {
                current: "installed".to_string(),
                required: ">=1.20".to_string(),
            }
        );
    }

    #[test]
    /// What: AST-02: a provider confirmed by `pacman -T` satisfies a versioned dependency.
    ///
    /// Inputs:
    /// - Empty sets, `-Q rust` not found, `-T rust rust>=1.80` → 0.
    ///
    /// Output:
    /// - `Installed { version: "installed" }`.
    ///
    /// Details:
    /// - The provider's version is not the dependency's, so the placeholder stays.
    fn ast02_determine_status_provider_satisfies() {
        let tools = FakeTools::new();
        pacman(&tools, &[("-T rust rust>=1.80", FakeReply::ok(""))]);
        let _path_guard = tools.isolate_path();
        let empty = set(&[]);

        assert_eq!(
            determine_status("rust", ">=1.80", &empty, &empty, &empty),
            DependencyStatus::Installed {
                version: "installed".to_string()
            }
        );
    }

    #[test]
    /// What: AST-02: missing pacman degrades to caller sets.
    ///
    /// Inputs:
    /// - No tools on `PATH`.
    ///
    /// Output:
    /// - Unknown names are not installed; a caller-installed name is `Installed { "installed" }`.
    ///
    /// Details:
    /// - No panic.
    fn ast02_pacman_missing_degrades() {
        let tools = FakeTools::new();
        let _path_guard = tools.isolate_path();
        let empty = set(&[]);

        assert!(!is_package_installed_or_provided("x", &empty, &empty));
        assert_eq!(
            determine_status("glibc", "", &set(&["glibc"]), &empty, &empty),
            DependencyStatus::Installed {
                version: "installed".to_string()
            }
        );
    }
}

/// Hermetic resolver tests for versioned conflicts (AST-13) and incompatible requirements (AST-14).
#[cfg(unix)]
mod resolver_version_tests {
    use super::common::fake_tools::FakeTools;
    use arch_toolkit::deps::DependencyResolver;
    use arch_toolkit::types::DependencyStatus;
    use arch_toolkit::{DependencyResolution, PackageRef, PackageSource};
    use std::fmt::Write as _;

    /// What: Single-quote a value for bash.
    ///
    /// Inputs:
    /// - `value`: Raw text.
    ///
    /// Output:
    /// - Quoted shell word.
    ///
    /// Details:
    /// - None.
    fn quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', r"'\''"))
    }

    /// What: Fake host for `DependencyResolver::resolve`.
    ///
    /// Inputs:
    /// - `installed`: `(name, version)` pairs for `-Qq` / `-Q`.
    /// - `repo`: `(name, depends, conflicts)` rows printed by `-Si` (repository `extra`).
    /// - `satisfied`: Specs `pacman -T` reports as satisfied.
    ///
    /// Output:
    /// - Fake-tool directory with `pacman` installed.
    ///
    /// Details:
    /// - `-Qu` exits 1 (no upgrades); unknown `-Si`/`-Qi`/`-Q` names exit 1 like pacman.
    fn resolver_host(
        installed: &[(&str, &str)],
        repo: &[(&str, &str, &str)],
        satisfied: &[&str],
    ) -> FakeTools {
        let mut listing = String::new();
        for (name, version) in installed {
            let _ = writeln!(listing, "{name} {version}");
        }
        let mut si_cases = String::new();
        for (name, depends, conflicts) in repo {
            let block = format!(
                "Repository      : extra\nName            : {name}\nVersion         : 1.0-1\nDepends On      : {depends}\nConflicts With  : {conflicts}\n\n"
            );
            let _ = writeln!(
                si_cases,
                "    {}) printf '%s' {} ;;",
                quote(name),
                quote(&block)
            );
        }
        let body = format!(
            r#"listing={listing}
satisfied={satisfied}
op="$1"; shift
[[ "$1" == "--" ]] && shift
si() {{
  case "$1" in
{si_cases}    *) return 1 ;;
  esac
}}
case "$op" in
  -Qq) printf '%s' "$listing" | awk '{{ print $1 }}'; exit 0 ;;
  -Qu) exit 1 ;;
  -Q)
    if [[ $# -eq 0 ]]; then printf '%s' "$listing"; exit 0; fi
    line=$(printf '%s' "$listing" | awk -v n="$1" '$1 == n {{ print; exit }}')
    [[ -n "$line" ]] && {{ printf '%s\n' "$line"; exit 0; }}
    echo "error: package '$1' was not found" >&2; exit 1 ;;
  -Si)
    rc=0
    for n in "$@"; do si "$n" || {{ echo "error: package '$n' was not found" >&2; rc=1; }}; done
    exit $rc ;;
  -T)
    rc=0
    for spec in "$@"; do
      if ! printf '%s' "$satisfied" | grep -qxF -- "$spec"; then printf '%s\n' "$spec"; rc=127; fi
    done
    exit $rc ;;
esac
echo "error: package not found" >&2
exit 1
"#,
            listing = quote(&listing),
            satisfied = quote(&satisfied.join("\n")),
        );
        let tools = FakeTools::new();
        tools.script("pacman", &body);
        tools
    }

    /// What: Official package reference.
    ///
    /// Inputs:
    /// - `name`: Package name.
    /// - `version`: `PackageRef.version` (may be empty).
    ///
    /// Output:
    /// - `PackageRef` from repository `extra`.
    ///
    /// Details:
    /// - None.
    fn official(name: &str, version: &str) -> PackageRef {
        PackageRef {
            name: name.to_string(),
            version: version.to_string(),
            source: PackageSource::Official {
                repo: "extra".into(),
                arch: "x86_64".into(),
            },
        }
    }

    /// What: Resolve roots against a fake host.
    ///
    /// Inputs:
    /// - `tools`: Fake host from [`resolver_host`].
    /// - `roots`: Root packages in input order.
    ///
    /// Output:
    /// - Resolution result.
    ///
    /// Details:
    /// - Holds the PATH guard for the call.
    fn resolve(tools: &FakeTools, roots: &[PackageRef]) -> DependencyResolution {
        let _path_guard = tools.isolate_path();
        DependencyResolver::new()
            .resolve(roots)
            .expect("resolve against fake host")
    }

    /// What: Status of `bar` in a resolution.
    ///
    /// Inputs:
    /// - `resolution`: Resolver output.
    ///
    /// Output:
    /// - `bar`'s status.
    ///
    /// Details:
    /// - Panics when `bar` is absent.
    fn bar_status(resolution: &DependencyResolution) -> DependencyStatus {
        resolution
            .dependencies
            .iter()
            .find(|dep| dep.name == "bar")
            .map(|dep| dep.status.clone())
            .expect("bar resolved")
    }

    #[test]
    /// What: AST-13: a versioned conflict is checked against the installed version.
    ///
    /// Inputs:
    /// - Installed `foo 1.2-1` and `root`; `root` conflicts `foo<1`, then `foo<2`, then `foo`.
    ///
    /// Output:
    /// - No conflict for `foo<1` (vercmp `1.2-1 1` = 1); `["foo"]` with
    ///   `Conflict { "Conflicts with root" }` for `foo<2` and for unversioned `foo`.
    ///
    /// Details:
    /// - 0.3.0 treated `foo<1` as unconditional.
    fn ast13_versioned_conflict_respects_installed_version() {
        for (conflict, expected) in [("foo<1", false), ("foo<2", true), ("foo", true)] {
            let tools = resolver_host(
                &[("foo", "1.2-1"), ("root", "1.0-1")],
                &[("root", "None", conflict)],
                &[],
            );
            let resolution = resolve(&tools, &[official("root", "1.0-1")]);
            if expected {
                assert_eq!(resolution.conflicts, vec!["foo".to_string()], "{conflict}");
                let foo = resolution
                    .dependencies
                    .iter()
                    .find(|dep| dep.name == "foo")
                    .expect("foo entry");
                assert_eq!(
                    foo.status,
                    DependencyStatus::Conflict {
                        reason: "Conflicts with root".to_string()
                    }
                );
            } else {
                assert!(
                    resolution.conflicts.is_empty(),
                    "{conflict}: {resolution:?}"
                );
            }
        }
    }

    #[test]
    /// What: AST-13: a versioned conflict with another root uses that root's version.
    ///
    /// Inputs:
    /// - Roots `root` (conflicts `bar>=2`) and `bar` with version `1.0-1`, then `""`.
    ///
    /// Output:
    /// - No conflict for `1.0-1`; conflict for an unknown version (conservative).
    ///
    /// Details:
    /// - None.
    fn ast13_conflict_with_root_version() {
        for (version, expected) in [("1.0-1", false), ("", true)] {
            let tools = resolver_host(
                &[],
                &[("root", "None", "bar>=2"), ("bar", "None", "None")],
                &[],
            );
            let resolution = resolve(
                &tools,
                &[official("root", "1.0-1"), official("bar", version)],
            );
            assert_eq!(
                resolution.conflicts.contains(&"bar".to_string()),
                expected,
                "bar version {version:?}: {resolution:?}"
            );
        }
    }

    /// What: Resolve parents `r1..rn` requiring the given `bar` specs, in both root orders.
    ///
    /// Inputs:
    /// - `requirements`: One `bar` spec per parent, assigned to `r1`, `r2`, ...
    /// - `satisfied`: `-T` answers.
    ///
    /// Output:
    /// - Resolutions for the forward and reversed root order.
    ///
    /// Details:
    /// - `bar` is not installed unless `satisfied` says so.
    fn resolve_requirements(
        requirements: &[&str],
        satisfied: &[&str],
    ) -> Vec<DependencyResolution> {
        let parents: Vec<String> = (1..=requirements.len()).map(|i| format!("r{i}")).collect();
        let repo: Vec<(&str, &str, &str)> = parents
            .iter()
            .zip(requirements)
            .map(|(parent, requirement)| (parent.as_str(), *requirement, "None"))
            .collect();
        let tools = resolver_host(&[], &repo, satisfied);
        let mut roots: Vec<PackageRef> = parents.iter().map(|p| official(p, "1.0-1")).collect();
        let forward = resolve(&tools, &roots);
        roots.reverse();
        let reverse = resolve(&tools, &roots);
        vec![forward, reverse]
    }

    /// What: Every permutation of a slice.
    ///
    /// Inputs:
    /// - `items`: Items to permute.
    ///
    /// Output:
    /// - All orderings.
    ///
    /// Details:
    /// - Small inputs only.
    fn permutations<'a>(items: &[&'a str]) -> Vec<Vec<&'a str>> {
        if items.len() <= 1 {
            return vec![items.to_vec()];
        }
        let mut result = Vec::new();
        for index in 0..items.len() {
            let mut rest = items.to_vec();
            let first = rest.remove(index);
            for mut tail in permutations(&rest) {
                tail.insert(0, first);
                result.push(tail);
            }
        }
        result
    }

    /// What: Assert whether `bar` is reported as conflicting in every resolution.
    ///
    /// Inputs:
    /// - `resolutions`: Results to check.
    /// - `conflict`: Expected answer.
    /// - `label`: Case description for failures.
    ///
    /// Output:
    /// - None; panics on mismatch.
    ///
    /// Details:
    /// - Checks both the status and `DependencyResolution.conflicts`.
    fn assert_bar_conflict(resolutions: &[DependencyResolution], conflict: bool, label: &str) {
        for resolution in resolutions {
            let status = bar_status(resolution);
            assert_eq!(
                matches!(status, DependencyStatus::Conflict { .. }),
                conflict,
                "{label}: {status:?}"
            );
            assert_eq!(
                resolution.conflicts.contains(&"bar".to_string()),
                conflict,
                "{label}: {:?}",
                resolution.conflicts
            );
        }
    }

    #[test]
    /// What: AST-14: contradictory requirements from two parents are a conflict in both orders.
    ///
    /// Inputs:
    /// - `r1` requires `bar>=2`, `r2` requires `bar<2`; `bar` not installed.
    ///
    /// Output:
    /// - `Conflict { "Incompatible version requirements: >=2 (r1), <2 (r2)" }` and `bar` in
    ///   `conflicts`, for both root orders.
    ///
    /// Details:
    /// - 0.3.0 merged the requirements silently by input order.
    fn ast14_incompatible_requirements_conflict_both_orders() {
        for resolution in resolve_requirements(&["bar>=2", "bar<2"], &[]) {
            assert_eq!(
                bar_status(&resolution),
                DependencyStatus::Conflict {
                    reason: "Incompatible version requirements: >=2 (r1), <2 (r2)".to_string()
                }
            );
            assert!(resolution.conflicts.contains(&"bar".to_string()));
        }
    }

    #[test]
    /// What: AST-14 regression: compatible requirements are not a conflict.
    ///
    /// Inputs:
    /// - `bar>=1` and `bar<3`.
    ///
    /// Output:
    /// - `bar` not conflicting (status `ToInstall`, as before).
    ///
    /// Details:
    /// - None.
    fn ast14_compatible_requirements_unchanged() {
        for resolution in resolve_requirements(&["bar>=1", "bar<3"], &[]) {
            assert_eq!(bar_status(&resolution), DependencyStatus::ToInstall);
            assert_eq!(resolution.conflicts, Vec::<String>::new());
        }
    }

    #[test]
    /// What: AST-14 reviewer cases (W02-R1-1, W02-R2-1) under every parent assignment.
    ///
    /// Inputs:
    /// - Requirement sets permuted over parents `r1..rn`, each resolved in both root orders.
    ///
    /// Output:
    /// - Conflict for `>=1.001`/`>1.1`/`<=1.1` and `>=1.001`/`<1.1`; no conflict for
    ///   `>1.0-1`/`=1.0`, `>=1.0`/`<=1.0-1`, and `>=1.0-2`/`<=1.0-1` satisfied by a
    ///   release-less provide (`pacman -T` confirms both specs).
    ///
    /// Details:
    /// - Expected answers come from host `vercmp` (`1.001 1.1` = 0) and alpm's pkgver-only
    ///   rule; host evidence for the provide case: `libv4l=1.32.0`.
    fn ast14_reviewer_cases_all_assignments() {
        let cases: [(&[&str], &[&str], bool); 5] = [
            (&["bar>=1.001", "bar>1.1", "bar<=1.1"], &[], true),
            (&["bar>=1.001", "bar<1.1"], &[], true),
            (&["bar>1.0-1", "bar=1.0"], &[], false),
            (&["bar>=1.0", "bar<=1.0-1"], &[], false),
            (
                &["bar>=1.0-2", "bar<=1.0-1"],
                &["bar", "bar>=1.0-2", "bar<=1.0-1"],
                false,
            ),
        ];
        for (requirements, satisfied, conflict) in cases {
            for assignment in permutations(requirements) {
                let label = format!("{assignment:?}");
                assert_bar_conflict(
                    &resolve_requirements(&assignment, satisfied),
                    conflict,
                    &label,
                );
            }
        }
    }

    #[test]
    /// What: W02-I1-1: requirements met by different installed providers are not a conflict.
    ///
    /// Inputs:
    /// - `bar=17` and `bar=27` from two parents under every parent assignment and both root
    ///   orders; `pacman -T` confirms `bar` and both specs, then only `bar` and `bar=17`.
    ///
    /// Output:
    /// - All confirmed: no conflict, `bar` `Installed`. One unconfirmed: the contradiction
    ///   stays a conflict.
    ///
    /// Details:
    /// - Mirrors `java-runtime=17`/`java-runtime=27` with `jdk17-openjdk` and `jdk-openjdk`
    ///   installed together; host `pacman -T -- java-runtime=17 java-runtime=27` exits 0.
    fn ast14_distinct_providers_satisfy_disjoint_requirements() {
        for assignment in permutations(&["bar=17", "bar=27"]) {
            let label = format!("{assignment:?}");
            let resolutions = resolve_requirements(&assignment, &["bar", "bar=17", "bar=27"]);
            assert_bar_conflict(&resolutions, false, &label);
            for resolution in &resolutions {
                assert!(
                    matches!(bar_status(resolution), DependencyStatus::Installed { .. }),
                    "{label}: {resolution:?}"
                );
            }
            assert_bar_conflict(
                &resolve_requirements(&assignment, &["bar", "bar=17"]),
                true,
                &label,
            );
        }
    }
}

/// Wave 5 graph admission (AST-06) and determinism goldens.
mod graph_bounds_tests {
    use super::{
        DependencyGraphConfig, DependencyGraphDiagnosticKind, DependencyMetadata,
        DependencyMetadataProvider, DependencyMetadataResponse, DependencyResolver,
        DependencySource, Duration, FixtureMetadataProvider, Mutex, PackageRef, Result,
        diagnostics_outcomes, split_outcomes, transitive_outcomes,
    };
    use arch_toolkit::types::dependency::DependencyGraphResolution;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    /// Requested name -> `(selected package, .SRCINFO)`; `None` is missing metadata.
    type MakeMetadata = Box<dyn Fn(&str) -> Option<(String, String)> + Send + Sync>;

    /// Generates metadata on demand and logs every provider batch.
    struct GenProvider {
        /// Metadata generator.
        make: MakeMetadata,
        /// Provider batches in call order.
        batches: Mutex<Vec<Vec<String>>>,
    }

    impl GenProvider {
        /// What: Provider from a generator function.
        ///
        /// Inputs:
        /// - `make`: Requested name to `(selected package, .SRCINFO)`.
        ///
        /// Output:
        /// - Provider with an empty batch log.
        ///
        /// Details:
        /// - None.
        fn new(make: impl Fn(&str) -> Option<(String, String)> + Send + Sync + 'static) -> Self {
            Self {
                make: Box::new(make),
                batches: Mutex::new(Vec::new()),
            }
        }

        /// What: Provider batches in call order.
        ///
        /// Inputs:
        /// - None.
        ///
        /// Output:
        /// - Logged batches.
        ///
        /// Details:
        /// - A poisoned mutex yields an empty log.
        fn batches(&self) -> Vec<Vec<String>> {
            self.batches
                .lock()
                .map_or_else(|_| Vec::new(), |b| b.clone())
        }

        /// What: Every requested name in request order.
        ///
        /// Inputs:
        /// - None.
        ///
        /// Output:
        /// - Flattened batch log.
        ///
        /// Details:
        /// - None.
        fn requests(&self) -> Vec<String> {
            self.batches().concat()
        }
    }

    impl DependencyMetadataProvider for GenProvider {
        fn fetch_metadata(
            &self,
            requested_names: &[String],
            _timeout: Duration,
        ) -> Vec<DependencyMetadataResponse> {
            if let Ok(mut batches) = self.batches.lock() {
                batches.push(requested_names.to_vec());
            }
            requested_names
                .iter()
                .map(|name| match (self.make)(name) {
                    Some((package, srcinfo)) => DependencyMetadataResponse::Found(
                        DependencyMetadata::new(name, &package, DependencySource::Aur, srcinfo),
                    ),
                    None => DependencyMetadataResponse::Missing {
                        requested_name: name.clone(),
                        reason: "none".to_string(),
                    },
                })
                .collect()
        }
    }

    /// What: Minimal `.SRCINFO` for one package.
    ///
    /// Inputs:
    /// - `name`: Package name.
    /// - `deps`: Dependency names.
    /// - `provides`: Provided names.
    ///
    /// Output:
    /// - `.SRCINFO` text.
    ///
    /// Details:
    /// - None.
    fn srcinfo(name: &str, deps: &[&str], provides: &[&str]) -> String {
        use std::fmt::Write as _;
        let mut text = format!("pkgbase = {name}\n\tpkgver = 1.0\n\tpkgrel = 1\n");
        for dep in deps {
            let _ = writeln!(text, "\tdepends = {dep}");
        }
        for provide in provides {
            let _ = writeln!(text, "\tprovides = {provide}");
        }
        let _ = writeln!(text, "pkgname = {name}");
        text
    }

    /// What: AUR roots by name.
    ///
    /// Inputs:
    /// - `names`: Root names.
    ///
    /// Output:
    /// - `PackageRef`s.
    ///
    /// Details:
    /// - None.
    fn roots(names: &[&str]) -> Vec<PackageRef> {
        names.iter().map(|n| PackageRef::aur(*n, "1")).collect()
    }

    /// What: Config with the given node and concurrency bounds.
    ///
    /// Inputs:
    /// - `max_nodes`, `max_concurrency`: Bounds.
    ///
    /// Output:
    /// - Config with default depth and timeout.
    ///
    /// Details:
    /// - None.
    fn config(max_nodes: usize, max_concurrency: usize) -> DependencyGraphConfig {
        DependencyGraphConfig {
            max_nodes,
            max_concurrency,
            ..DependencyGraphConfig::default()
        }
    }

    /// What: Count `NodeLimit` diagnostics and list their packages.
    ///
    /// Inputs:
    /// - `graph`: Resolution.
    ///
    /// Output:
    /// - Packages of `NodeLimit` diagnostics, in diagnostic order.
    ///
    /// Details:
    /// - None.
    fn node_limits(graph: &DependencyGraphResolution) -> Vec<String> {
        graph
            .diagnostics
            .iter()
            .filter(|d| d.kind == DependencyGraphDiagnosticKind::NodeLimit)
            .map(|d| d.package.clone())
            .collect()
    }

    /// What: Node names of a resolution.
    ///
    /// Inputs:
    /// - `graph`: Resolution.
    ///
    /// Output:
    /// - Sorted node names.
    ///
    /// Details:
    /// - None.
    fn node_names(graph: &DependencyGraphResolution) -> Vec<String> {
        graph.nodes.iter().map(|n| n.name.clone()).collect()
    }

    /// What: Root with 100 leaf dependencies `dep000`..`dep099`.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Provider.
    ///
    /// Details:
    /// - Repro of AST-06.
    fn wide_root() -> GenProvider {
        GenProvider::new(|name| {
            let deps: Vec<String> = if name == "root" {
                (0..100).map(|i| format!("dep{i:03}")).collect()
            } else {
                Vec::new()
            };
            let refs: Vec<&str> = deps.iter().map(String::as_str).collect();
            Some((name.to_string(), srcinfo(name, &refs, &[])))
        })
    }

    /// What: T-AST06-1, `max_nodes 1` fetches only the root.
    ///
    /// Inputs:
    /// - Root with 100 dependencies, `max_nodes 1`.
    ///
    /// Output:
    /// - One provider request, one node, 100 `NodeLimit` diagnostics `dep000`..`dep099`.
    ///
    /// Details:
    /// - Before AST-06: 101 requests.
    #[test]
    fn ast06_node_limit_bounds_fetches() -> Result<()> {
        let provider = wide_root();
        let graph =
            DependencyResolver::new().resolve_graph(&roots(&["root"]), &provider, config(1, 1))?;
        assert_eq!(provider.requests(), vec!["root".to_string()]);
        assert_eq!(graph.nodes.len(), 1);
        let expected: Vec<String> = (0..100).map(|i| format!("dep{i:03}")).collect();
        assert_eq!(node_limits(&graph), expected);
        Ok(())
    }

    /// What: T-AST06-2, fetches stay within `max_nodes` with lookahead.
    ///
    /// Inputs:
    /// - Root with 100 dependencies, `max_nodes 10`, `max_concurrency 4`.
    ///
    /// Output:
    /// - At most 10 requests, 10 nodes, 91 `NodeLimit` diagnostics.
    ///
    /// Details:
    /// - Before AST-06 every dependency was fetched.
    #[test]
    fn ast06_lookahead_respects_remaining_capacity() -> Result<()> {
        let provider = wide_root();
        let graph =
            DependencyResolver::new().resolve_graph(&roots(&["root"]), &provider, config(10, 4))?;
        assert!(provider.requests().len() <= 10, "{:?}", provider.batches());
        assert_eq!(graph.nodes.len(), 10);
        assert_eq!(node_limits(&graph).len(), 91);
        Ok(())
    }

    /// What: Multi-root graph `a..e`, `a -> z`, `e -> y`, optionally `b` providing `z`.
    ///
    /// Inputs:
    /// - `b_provides_z`: Map request `z` to the existing node `b`.
    ///
    /// Output:
    /// - Provider.
    ///
    /// Details:
    /// - None.
    fn multi_root(b_provides_z: bool) -> GenProvider {
        GenProvider::new(move |name| match name {
            "a" => Some(("a".into(), srcinfo("a", &["z"], &[]))),
            "e" => Some(("e".into(), srcinfo("e", &["y"], &[]))),
            "b" | "z" if b_provides_z => Some(("b".into(), srcinfo("b", &[], &["z"]))),
            other => Some((other.into(), srcinfo(other, &[], &[]))),
        })
    }

    /// What: T-AST06-4, admission order at the limit matches 0.3.0.
    ///
    /// Inputs:
    /// - Roots `a..e`, `a -> z`, `e -> y`; `max_nodes 6`, `max_concurrency 4`.
    ///
    /// Output:
    /// - Batches `[a,b,c,d]`, `[e,z]`, `[y]`; nodes `{a,b,c,d,e,y}`; one `NodeLimit` for `z`.
    ///
    /// Details:
    /// - Expected values from the 0.3.0 processing order (`y` sorts before `z`); the node set
    ///   was pinned on the pre-change tree.
    #[test]
    fn node_limit_multi_root_keeps_admission_order() -> Result<()> {
        let provider = multi_root(false);
        let graph = DependencyResolver::new().resolve_graph(
            &roots(&["a", "b", "c", "d", "e"]),
            &provider,
            config(6, 4),
        )?;
        let batch = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            provider.batches(),
            vec![
                batch(&["a", "b", "c", "d"]),
                batch(&["e", "z"]),
                batch(&["y"])
            ]
        );
        assert_eq!(node_names(&graph), batch(&["a", "b", "c", "d", "e", "y"]));
        assert_eq!(node_limits(&graph), vec!["z".to_string()]);
        Ok(())
    }

    /// What: T-AST06-5, a request that maps to an existing node is not rejected.
    ///
    /// Inputs:
    /// - Same graph, but request `z` resolves to the provider node `b`.
    ///
    /// Output:
    /// - `y` admitted, 6 nodes, no `NodeLimit`, 7 requests.
    ///
    /// Details:
    /// - Guards against reservation designs that reject valid work.
    #[test]
    fn node_limit_reservation_does_not_reject_valid_work() -> Result<()> {
        let provider = multi_root(true);
        let graph = DependencyResolver::new().resolve_graph(
            &roots(&["a", "b", "c", "d", "e"]),
            &provider,
            config(6, 4),
        )?;
        assert_eq!(
            node_names(&graph),
            vec!["a", "b", "c", "d", "e", "y"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );
        assert_eq!(node_limits(&graph), Vec::<String>::new());
        assert_eq!(provider.requests().len(), 7);
        assert!(
            graph
                .edges
                .iter()
                .any(|e| e.from == "a" && e.to == "b" && e.requested_name == "z")
        );
        Ok(())
    }

    /// What: T-AST06-6, wide multi-root graph stays within `max_nodes + max_concurrency - 1`.
    ///
    /// Inputs:
    /// - `a -> z1,z2,z3`, `e -> y1,y2,y3`; `max_nodes 8`, `max_concurrency 4`.
    ///
    /// Output:
    /// - At most 11 requests, 8 nodes, admitted set equal to the pre-change run.
    ///
    /// Details:
    /// - Pre-change admitted set (captured on the wave 4 tree): `a b c d e y1 y2 y3`.
    #[test]
    fn node_limit_wide_multi_root_bound() -> Result<()> {
        let provider = GenProvider::new(|name| match name {
            "a" => Some(("a".into(), srcinfo("a", &["z1", "z2", "z3"], &[]))),
            "e" => Some(("e".into(), srcinfo("e", &["y1", "y2", "y3"], &[]))),
            other => Some((other.into(), srcinfo(other, &[], &[]))),
        });
        let graph = DependencyResolver::new().resolve_graph(
            &roots(&["a", "b", "c", "d", "e"]),
            &provider,
            config(8, 4),
        )?;
        assert!(provider.requests().len() <= 11, "{:?}", provider.batches());
        assert_eq!(
            node_names(&graph),
            ["a", "b", "c", "d", "e", "y1", "y2", "y3"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    /// What: Layered DAG provider (`root -> l1n*`, `l1nI -> l2n*`, ...).
    ///
    /// Inputs:
    /// - `width`, `layers`: Shape.
    ///
    /// Output:
    /// - Provider.
    ///
    /// Details:
    /// - The finder repro `layered_provider`.
    fn layered(width: usize, layers: usize) -> GenProvider {
        GenProvider::new(move |name| {
            let next = if name == "root" {
                Some(1)
            } else {
                name.strip_prefix('l')
                    .and_then(|rest| rest.split_once('n'))
                    .and_then(|(layer, _)| layer.parse::<usize>().ok())
                    .map(|layer| layer + 1)
            };
            let deps: Vec<String> = match next {
                Some(layer) if layer <= layers => {
                    (0..width).map(|i| format!("l{layer}n{i}")).collect()
                }
                _ => Vec::new(),
            };
            let refs: Vec<&str> = deps.iter().map(String::as_str).collect();
            Some((name.to_string(), srcinfo(name, &refs, &[])))
        })
    }

    /// What: Render nodes, edges, diagnostics and requests for a golden comparison.
    ///
    /// Inputs:
    /// - `graph`: Resolution.
    /// - `requests`: Provider request sequence.
    ///
    /// Output:
    /// - Debug text.
    ///
    /// Details:
    /// - `render_tree` is excluded: AST-01 changes it for shared nodes on purpose.
    fn golden_text(graph: &DependencyGraphResolution, requests: &[String]) -> String {
        format!(
            "roots: {:?}\nnodes: {:#?}\nedges: {:#?}\ndiagnostics: {:#?}\nrequests: {:?}\n",
            graph.roots, graph.nodes, graph.edges, graph.diagnostics, requests
        )
    }

    /// What: Compare against `tests/fixtures/graph_golden/<name>.txt`.
    ///
    /// Inputs:
    /// - `name`: Golden name.
    /// - `actual`: Current text.
    ///
    /// Output:
    /// - Panics on mismatch.
    ///
    /// Details:
    /// - The goldens were captured on the wave 4 tree before AST-06 (T-AST06-3). Set
    ///   `ATK_WRITE_GRAPH_GOLDEN=1` only to capture them on a reference tree.
    fn assert_golden(name: &str, actual: &str) {
        let path: PathBuf = [
            env!("CARGO_MANIFEST_DIR"),
            "tests",
            "fixtures",
            "graph_golden",
            &format!("{name}.txt"),
        ]
        .iter()
        .collect();
        if std::env::var_os("ATK_WRITE_GRAPH_GOLDEN").is_some() {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("create golden dir");
            std::fs::write(&path, actual).expect("write golden");
            return;
        }
        let expected = std::fs::read_to_string(&path).expect("read golden");
        assert_eq!(actual, expected, "graph golden {name} changed");
    }

    /// What: T-AST06-3, graphs that never reach `max_nodes` are unchanged.
    ///
    /// Inputs:
    /// - The three fixture graphs and `layered(4, 4)`.
    ///
    /// Output:
    /// - Nodes, edges, diagnostics and request sequence equal the pre-change capture.
    ///
    /// Details:
    /// - Pins ordering of the new frontier against `sort_pending` + `remove(0)`.
    #[test]
    fn ast06_goldens_unchanged() -> Result<()> {
        let resolver = DependencyResolver::new();
        let cases = [
            (
                "transitive",
                transitive_outcomes(),
                vec![
                    PackageRef::aur("other-root", "1"),
                    PackageRef::aur("aur-root", "1"),
                ],
                DependencyGraphConfig {
                    max_depth: 4,
                    max_nodes: 16,
                    metadata_timeout: Duration::from_secs(1),
                    max_concurrency: 2,
                },
            ),
            (
                "diagnostics",
                diagnostics_outcomes(),
                vec![PackageRef::aur("cycle-root", "1")],
                DependencyGraphConfig {
                    max_depth: 4,
                    max_nodes: 16,
                    metadata_timeout: Duration::from_secs(1),
                    max_concurrency: 1,
                },
            ),
            (
                "split",
                split_outcomes(),
                vec![PackageRef::aur("root", "1")],
                DependencyGraphConfig::default(),
            ),
        ];
        for (name, outcomes, roots, config) in cases {
            let provider = FixtureMetadataProvider::new(outcomes);
            let graph = resolver.resolve_graph(&roots, &provider, config)?;
            assert_golden(name, &golden_text(&graph, &provider.requested_names()));
        }
        let provider = layered(4, 4);
        let graph = resolver.resolve_graph(
            &[PackageRef::aur("root", "1")],
            &provider,
            DependencyGraphConfig::default(),
        )?;
        assert_golden("layered_4x4", &golden_text(&graph, &provider.requests()));
        let distinct: BTreeSet<&String> = graph.edges.iter().map(|e| &e.to).collect();
        assert!(!distinct.is_empty());
        Ok(())
    }
}
