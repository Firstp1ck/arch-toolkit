//! Bounded, fixture-friendly dependency graph resolution.
//!
//! This module keeps graph expansion separate from the legacy synchronous host resolver so callers
//! can inject verified `.SRCINFO` metadata without enabling the `aur` feature.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::deps::host_architecture;
use crate::deps::parse::{optdepend_spec, parse_dep_spec};
use crate::deps::srcinfo::{GraphSrcinfoData, SrcinfoPackage, parse_srcinfo_graph};
use crate::deps::version::{parse_evr, rpmvercmp, version_satisfies};
use crate::error::{ArchToolkitError, Result};
use crate::types::dependency::{
    DependencyConstraintRange, DependencyGraphConfig, DependencyGraphDiagnostic,
    DependencyGraphDiagnosticKind, DependencyGraphEdge, DependencyGraphNode,
    DependencyGraphNodeStatus, DependencyGraphResolution, DependencyMetadataResponse,
    DependencyProvenance, DependencySource, DependencyVersionBound, PackageRef,
};

/// What: Fetch verified raw `.SRCINFO` metadata for graph-resolution requests.
///
/// Inputs:
/// - A lexically sorted batch of requested package or virtual names.
/// - A per-batch timeout supplied by `DependencyGraphConfig`.
///
/// Output:
/// - Returns one `DependencyMetadataResponse` per request whenever possible.
///
/// Details:
/// - The trait belongs to `deps` and has no AUR, HTTP, runtime, or helper dependency. Providers
///   may batch internally and must honor the supplied timeout for cancellable I/O. The synchronous
///   resolver issues batches serially, so it never has more than one provider call in flight.
pub trait DependencyMetadataProvider: Send + Sync {
    /// What: Retrieve raw metadata for a bounded batch of requested names.
    ///
    /// Inputs:
    /// - `requested_names`: Lexically sorted, unique requested package or virtual names.
    /// - `timeout`: Maximum time allocated to this provider batch.
    ///
    /// Output:
    /// - Returns found, missing, or failed metadata responses.
    ///
    /// Details:
    /// - Providers should return a response for every input. The resolver records a structured
    ///   protocol diagnostic for omitted, duplicate, or unrequested responses.
    fn fetch_metadata(
        &self,
        requested_names: &[String],
        timeout: Duration,
    ) -> Vec<DependencyMetadataResponse>;
}

/// What: Track one dependency request waiting for metadata processing.
///
/// Inputs:
/// - Parent package, requested name, version requirement, depth, and active path.
///
/// Output:
/// - Carries deterministic traversal state between bounded provider batches.
///
/// Details:
/// - `path` contains actual selected package names, permitting cycle detection after virtual
///   provider selection.
#[derive(Clone, Debug)]
struct PendingRequest {
    /// Actual parent package, or `None` for a root request.
    parent: Option<String>,
    /// Requested package or virtual dependency name.
    requested_name: String,
    /// Requested version requirement.
    version_req: String,
    /// Edge depth from a root.
    depth: usize,
    /// Actual package names active on the traversal path, shared by all siblings.
    path: Rc<[String]>,
}

/// What: Validate graph-resolution bounds before metadata lookup.
///
/// Inputs:
/// - `config`: Caller-provided graph bounds.
///
/// Output:
/// - Returns `Ok(())` for usable bounds or an actionable invalid-input error.
///
/// Details:
/// - Zero node, timeout, or provider-batch limits are rejected rather than silently disabling a
///   safety bound. A zero depth remains valid and resolves root metadata only.
fn validate_graph_config(config: &DependencyGraphConfig) -> Result<()> {
    if config.max_nodes == 0 {
        return Err(ArchToolkitError::InvalidInput(
            "dependency graph max_nodes must be greater than zero".to_string(),
        ));
    }
    if config.metadata_timeout.is_zero() {
        return Err(ArchToolkitError::InvalidInput(
            "dependency graph metadata_timeout must be greater than zero".to_string(),
        ));
    }
    if config.max_concurrency == 0 {
        return Err(ArchToolkitError::InvalidInput(
            "dependency graph max_concurrency must be greater than zero".to_string(),
        ));
    }
    Ok(())
}

/// Frontier ordering key: `(depth, requested_name, parent, version_req, insertion sequence)`.
type PendingKey = (usize, String, Option<String>, String, u64);

/// What: Ordered frontier of requests waiting for metadata processing.
///
/// Inputs:
/// - Requests pushed during traversal.
///
/// Output:
/// - Yields requests in breadth-first lexical order.
///
/// Details:
/// - Orders by depth, requested name, parent and constraint; the insertion sequence keeps equal
///   keys in push order, as the stable sort of 0.3.0 did. `pop_first` replaces sort plus
///   `remove(0)`, which was quadratic in the frontier size.
#[derive(Debug, Default)]
struct Frontier {
    /// Traversal path of each request; the key holds its other fields.
    queue: BTreeMap<PendingKey, Rc<[String]>>,
    /// Next insertion sequence number.
    next_seq: u64,
}

impl Frontier {
    /// What: Queue one request.
    ///
    /// Inputs:
    /// - `request`: Request to process later.
    ///
    /// Output:
    /// - Adds the request at its ordered position.
    ///
    /// Details:
    /// - Never replaces an earlier request because the sequence number is unique.
    fn push(&mut self, request: PendingRequest) {
        let key = (
            request.depth,
            request.requested_name,
            request.parent,
            request.version_req,
            self.next_seq,
        );
        self.next_seq += 1;
        self.queue.insert(key, request.path);
    }

    /// What: Remove the next request in processing order.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - The first request, or `None` when the frontier is empty.
    ///
    /// Details:
    /// - None.
    fn pop_first(&mut self) -> Option<PendingRequest> {
        self.queue
            .pop_first()
            .map(
                |((depth, requested_name, parent, version_req, _), path)| PendingRequest {
                    parent,
                    requested_name,
                    version_req,
                    depth,
                    path,
                },
            )
    }

    /// What: Requested names still queued, in processing order.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Iterator over queued requested names.
    ///
    /// Details:
    /// - Used to fill provider batches with lookahead.
    fn requested_names(&self) -> impl Iterator<Item = &str> {
        self.queue
            .keys()
            .map(|(_, requested_name, ..)| requested_name.as_str())
    }
}

/// What: Metadata of one selected package with its `.SRCINFO` already parsed.
///
/// Inputs:
/// - Built once per provider response.
///
/// Output:
/// - Shared by every request for the same name.
///
/// Details:
/// - Replaces the raw text in the cache: a package is requested once per dependent, and
///   parsing it each time dominated the resolution.
#[derive(Debug)]
struct ParsedMetadata {
    /// Package output the provider selected.
    package_name: String,
    /// Verified source of the metadata.
    source: DependencySource,
    /// Parsed `.SRCINFO`.
    data: GraphSrcinfoData,
}

/// What: Cached answer for one requested name.
///
/// Inputs:
/// - Converted from a provider response.
///
/// Output:
/// - Parsed metadata, or the response that explains its absence.
///
/// Details:
/// - None.
#[derive(Clone, Debug)]
enum CachedResponse {
    /// The provider found the package.
    Found(Rc<ParsedMetadata>),
    /// A `Missing` or `Failure` response.
    Unavailable(DependencyMetadataResponse),
}

impl From<DependencyMetadataResponse> for CachedResponse {
    /// What: Parse a found response, keep any other one.
    ///
    /// Inputs:
    /// - `response`: Provider response.
    ///
    /// Output:
    /// - Cache entry.
    ///
    /// Details:
    /// - None.
    fn from(response: DependencyMetadataResponse) -> Self {
        match response {
            DependencyMetadataResponse::Found(metadata) => Self::Found(Rc::new(ParsedMetadata {
                data: parse_srcinfo_graph(&metadata.srcinfo, host_architecture()),
                package_name: metadata.package_name,
                source: metadata.source,
            })),
            unavailable => Self::Unavailable(unavailable),
        }
    }
}

/// What: Return the requested name carried by a provider response.
///
/// Inputs:
/// - `response`: One metadata provider response.
///
/// Output:
/// - Returns the response's requested package or virtual name.
///
/// Details:
/// - This allows the resolver to reject batch protocol mismatches before parsing metadata.
fn response_requested_name(response: &DependencyMetadataResponse) -> &str {
    match response {
        DependencyMetadataResponse::Found(metadata) => &metadata.requested_name,
        DependencyMetadataResponse::Missing { requested_name, .. }
        | DependencyMetadataResponse::Failure { requested_name, .. } => requested_name,
    }
}

/// What: Add a structured graph diagnostic.
///
/// Inputs:
/// - `diagnostics`: Destination diagnostics.
/// - `kind`: Stable event category.
/// - `package`: Affected package or requested name.
/// - `related_package`: Optional related package.
/// - `message`: Actionable event detail.
///
/// Output:
/// - Appends one diagnostic entry.
///
/// Details:
/// - Final result sorting makes diagnostic order deterministic regardless of provider ordering.
fn push_diagnostic(
    diagnostics: &mut Vec<DependencyGraphDiagnostic>,
    kind: DependencyGraphDiagnosticKind,
    package: impl Into<String>,
    related_package: Option<String>,
    message: impl Into<String>,
) {
    diagnostics.push(DependencyGraphDiagnostic {
        kind,
        package: package.into(),
        related_package,
        message: message.into(),
    });
}

/// What: Cache one bounded provider batch and diagnose protocol violations.
///
/// Inputs:
/// - `requests`: Unique requested names sent to the provider.
/// - `responses`: Provider output for the batch.
/// - `cache`: Per-run metadata response cache.
/// - `diagnostics`: Resolution diagnostics.
///
/// Output:
/// - Caches a response or deterministic synthetic failure for every request.
///
/// Details:
/// - Duplicate and unrequested responses are diagnosed. Missing responses become failures so the
///   resolver does not silently issue repeat requests or infer package provenance.
fn cache_batch_responses(
    requests: &[String],
    responses: Vec<DependencyMetadataResponse>,
    cache: &mut BTreeMap<String, CachedResponse>,
    diagnostics: &mut Vec<DependencyGraphDiagnostic>,
) {
    let requested = requests.iter().collect::<BTreeSet<_>>();
    let mut seen = BTreeSet::new();
    for response in responses {
        let response_name = response_requested_name(&response).to_string();
        if !requested.contains(&response_name) {
            push_diagnostic(
                diagnostics,
                DependencyGraphDiagnosticKind::MetadataProtocol,
                response_name,
                None,
                "metadata provider returned a response for an unrequested name",
            );
            continue;
        }
        if !seen.insert(response_name.clone()) {
            push_diagnostic(
                diagnostics,
                DependencyGraphDiagnosticKind::MetadataProtocol,
                response_name,
                None,
                "metadata provider returned duplicate responses for one request",
            );
            continue;
        }
        cache.insert(response_name, response.into());
    }
    for request in requests {
        if !seen.contains(request) {
            push_diagnostic(
                diagnostics,
                DependencyGraphDiagnosticKind::MetadataProtocol,
                request,
                None,
                "metadata provider omitted a response for the request",
            );
            cache.insert(
                request.clone(),
                CachedResponse::Unavailable(DependencyMetadataResponse::Failure {
                    requested_name: request.clone(),
                    message: "metadata provider omitted a response".to_string(),
                }),
            );
        }
    }
}

/// What: Insert a graph node without exceeding the configured per-run node bound.
///
/// Inputs:
/// - `node`: Candidate graph node.
/// - `nodes`: Nodes indexed by actual package name.
/// - `config`: Graph-resolution bounds.
/// - `diagnostics`: Resolution diagnostics.
///
/// Output:
/// - Returns `true` when the node exists after the call and `false` when the node limit blocks it.
///
/// Details:
/// - Existing nodes are always reusable. New-node rejection is explicit and leaves the branch
///   unexpanded rather than exceeding the configured resource bound.
fn insert_node_if_allowed(
    node: DependencyGraphNode,
    nodes: &mut BTreeMap<String, DependencyGraphNode>,
    config: &DependencyGraphConfig,
    diagnostics: &mut Vec<DependencyGraphDiagnostic>,
) -> bool {
    if nodes.contains_key(&node.name) {
        return true;
    }
    if nodes.len() >= config.max_nodes {
        push_diagnostic(
            diagnostics,
            DependencyGraphDiagnosticKind::NodeLimit,
            &node.name,
            None,
            format!("dependency graph node limit ({}) reached", config.max_nodes),
        );
        return false;
    }
    nodes.insert(node.name.clone(), node);
    true
}

/// What: Build a missing graph node without inventing source provenance.
///
/// Inputs:
/// - `name`: Requested package or virtual name.
/// - `depth`: Traversal depth where metadata became unavailable.
/// - `source`: Verified source if malformed metadata existed, otherwise `None`.
///
/// Output:
/// - Returns a graph node in `Missing` state.
///
/// Details:
/// - Missing nodes provide an edge target for partial graph consumers while retaining the policy
///   that an unknown package is not automatically an AUR package.
fn missing_node(
    name: &str,
    depth: usize,
    source: Option<crate::types::dependency::DependencySource>,
) -> DependencyGraphNode {
    DependencyGraphNode {
        name: name.to_string(),
        pkgbase: None,
        version: None,
        provenance: DependencyProvenance {
            requested_name: name.to_string(),
            source,
            provider: None,
        },
        status: DependencyGraphNodeStatus::Missing,
        constraints: DependencyConstraintRange::default(),
        provides: Vec::new(),
        conflicts: Vec::new(),
        depth,
    }
}

/// What: Construct a package version retaining epoch and pkgrel semantics.
///
/// Inputs:
/// - `data`: Parsed `.SRCINFO` metadata for the selected package base.
///
/// Output:
/// - Returns an optional `epoch:pkgver-pkgrel` version string.
///
/// Details:
/// - Empty package version metadata is left absent so constraints are not claimed to be verified.
fn srcinfo_version(data: &GraphSrcinfoData) -> Option<String> {
    if data.pkgver.is_empty() {
        return None;
    }
    let epoch_prefix = if data.epoch.is_empty() {
        String::new()
    } else {
        format!("{}:", data.epoch)
    };
    let pkgrel_suffix = if data.pkgrel.is_empty() {
        String::new()
    } else {
        format!("-{}", data.pkgrel)
    };
    Some(format!("{epoch_prefix}{}{pkgrel_suffix}", data.pkgver))
}

/// What: Check that an actual provider output verifies a virtual requested name.
///
/// Inputs:
/// - `package`: Selected package output from `.SRCINFO`.
/// - `requested_name`: Original virtual dependency name.
/// - `version_req`: Requested virtual version constraint.
///
/// Output:
/// - Returns `true` when a matching `provides` entry verifies the request.
///
/// Details:
/// - An unversioned provide satisfies only an unversioned request. A versioned provide is compared
///   using the same epoch/pkgver/pkgrel comparator as ordinary dependency constraints.
fn provider_satisfies_request(
    package: &SrcinfoPackage,
    requested_name: &str,
    version_req: &str,
) -> bool {
    package.provides.iter().any(|provided| {
        let provided_spec = parse_dep_spec(provided);
        if provided_spec.name != requested_name {
            return false;
        }
        if version_req.is_empty() {
            return true;
        }
        let Some(version) = provided_spec.version_req.strip_prefix('=') else {
            return false;
        };
        version_satisfies(version, version_req)
    })
}

/// What: Parse and intersect one dependency requirement with a version range.
///
/// Inputs:
/// - `range`: Existing compatible range.
/// - `requirement`: A dependency operator and version, or an empty requirement.
///
/// Output:
/// - Returns an intersected range or `None` when the requirement is malformed or incompatible.
///
/// Details:
/// - The interval supports `=`, `>`, `>=`, `<`, and `<=`; exact constraints become equal inclusive
///   lower and upper bounds. The function never inspects host package state.
/// - Bounds compare with alpm semantics through [`bound_key_cmp`]: a bound without pkgrel
///   constrains only `[epoch:]pkgver`, so `>1.0-1` and `=1.0` intersect (at `1.0-2`).
pub(super) fn intersect_requirement(
    range: &DependencyConstraintRange,
    requirement: &str,
) -> Option<DependencyConstraintRange> {
    if requirement.is_empty() {
        return Some(range.clone());
    }
    let (operator, version) = [">=", "<=", "=", ">", "<"].iter().find_map(|operator| {
        requirement
            .strip_prefix(operator)
            .map(|version| (*operator, version))
    })?;
    if version.is_empty() {
        return None;
    }
    let mut candidate = range.clone();
    let bound = DependencyVersionBound {
        version: version.to_string(),
        inclusive: matches!(operator, ">=" | "<=" | "="),
    };
    match operator {
        ">" | ">=" => update_lower(&mut candidate.lower, bound),
        "<" | "<=" => update_upper(&mut candidate.upper, bound),
        "=" => {
            update_lower(&mut candidate.lower, bound.clone());
            update_upper(&mut candidate.upper, bound);
        }
        _ => return None,
    }
    range_is_valid(&candidate).then_some(candidate)
}

/// What: Split a bound version into its `[epoch:]pkgver` part and optional pkgrel.
///
/// Inputs:
/// - `version`: Bound version such as `1:2.0-3` or `2.0`.
///
/// Output:
/// - `(epoch, pkgver, release)` borrowed from `version`; the epoch is `"0"` when absent.
///
/// Details:
/// - Delegates to the libalpm `parseEVR` port so bounds and `compare_versions` split alike.
fn split_release(version: &str) -> (&str, &str, Option<&str>) {
    parse_evr(version)
}

/// What: Compare two interval bounds as keys in the ordered space of full versions.
///
/// Inputs:
/// - `a`, `b`: Bounds to compare.
/// - `a_lower`, `b_lower`: Whether each bound is a lower bound (`>`, `>=`, lower half of `=`).
///
/// Output:
/// - Ordering of the two bound keys.
///
/// Details:
/// - Each key is `(epoch:pkgver, rel)`. A bound without pkgrel gets a sentinel `rel`: lower
///   inclusive and upper exclusive → `-inf`; lower exclusive and upper inclusive → `+inf`. With
///   `-inf < Some(r) < +inf`, `>=p`, `>p`, `<p`, `<=p` match alpm's pkgver-only comparison.
/// - The `epoch:pkgver` parts never include a release, so pkgrel cannot leak into that step,
///   and equal spellings (`1.001` vs `1.1`) compare `Equal`.
fn bound_key_cmp(
    a: &DependencyVersionBound,
    a_lower: bool,
    b: &DependencyVersionBound,
    b_lower: bool,
) -> Ordering {
    let (a_epoch, a_version, a_release) = split_release(&a.version);
    let (b_epoch, b_version, b_release) = split_release(&b.version);
    rpmvercmp(a_epoch.as_bytes(), b_epoch.as_bytes())
        .then_with(|| rpmvercmp(a_version.as_bytes(), b_version.as_bytes()))
        .then_with(|| {
            release_key(a_release, a.inclusive, a_lower).cmp_with(&release_key(
                b_release,
                b.inclusive,
                b_lower,
            ))
        })
}

/// What: Release component of a bound key.
///
/// Inputs:
/// - None (enum).
///
/// Output:
/// - Ordered as `NegInf < Release(_) < PosInf`.
///
/// Details:
/// - Two `Release` values compare through `rpmvercmp`, so `Ord` is not derived.
enum ReleaseKey<'a> {
    /// Below every concrete release.
    NegInf,
    /// A concrete pkgrel.
    Release(&'a str),
    /// Above every concrete release.
    PosInf,
}

impl ReleaseKey<'_> {
    /// What: Compare two release keys.
    ///
    /// Inputs:
    /// - `other`: Key to compare against.
    ///
    /// Output:
    /// - Ordering with `NegInf < Release(_) < PosInf`.
    ///
    /// Details:
    /// - Concrete releases use `rpmvercmp`.
    fn cmp_with(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Release(a), Self::Release(b)) => rpmvercmp(a.as_bytes(), b.as_bytes()),
            _ => self.rank().cmp(&other.rank()),
        }
    }

    /// What: Coarse rank used for sentinel comparisons.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - 0 for `NegInf`, 1 for `Release`, 2 for `PosInf`.
    ///
    /// Details:
    /// - Only called when at least one side is a sentinel.
    const fn rank(&self) -> u8 {
        match self {
            Self::NegInf => 0,
            Self::Release(_) => 1,
            Self::PosInf => 2,
        }
    }
}

/// What: Build the release key of one bound.
///
/// Inputs:
/// - `release`: Bound pkgrel, if the version has one.
/// - `inclusive`: Whether the bound includes its version.
/// - `lower`: Whether the bound is a lower bound.
///
/// Output:
/// - The bound's `ReleaseKey`.
///
/// Details:
/// - Lower inclusive / upper exclusive → `NegInf`; lower exclusive / upper inclusive → `PosInf`.
const fn release_key(release: Option<&str>, inclusive: bool, lower: bool) -> ReleaseKey<'_> {
    match release {
        Some(release) => ReleaseKey::Release(release),
        None if inclusive == lower => ReleaseKey::NegInf,
        None => ReleaseKey::PosInf,
    }
}

/// What: Update an interval lower bound with the more restrictive requirement.
///
/// Inputs:
/// - `current`: Existing lower bound.
/// - `candidate`: New lower bound.
///
/// Output:
/// - Keeps the larger bound key; on equal keys an exclusive bound replaces an inclusive one.
///
/// Details:
/// - This is pure constraint algebra and deliberately does not query installed packages.
/// - Keys come from [`bound_key_cmp`]; no string equality is used.
fn update_lower(current: &mut Option<DependencyVersionBound>, candidate: DependencyVersionBound) {
    let should_replace = current.as_ref().is_none_or(|existing| {
        match bound_key_cmp(&candidate, true, existing, true) {
            Ordering::Greater => true,
            Ordering::Equal => !candidate.inclusive && existing.inclusive,
            Ordering::Less => false,
        }
    });
    if should_replace {
        *current = Some(candidate);
    }
}

/// What: Update an interval upper bound with the more restrictive requirement.
///
/// Inputs:
/// - `current`: Existing upper bound.
/// - `candidate`: New upper bound.
///
/// Output:
/// - Keeps the smaller bound key; on equal keys an exclusive bound replaces an inclusive one.
///
/// Details:
/// - This is pure constraint algebra and deliberately does not query installed packages.
/// - Keys come from [`bound_key_cmp`]; no string equality is used.
fn update_upper(current: &mut Option<DependencyVersionBound>, candidate: DependencyVersionBound) {
    let should_replace = current.as_ref().is_none_or(|existing| {
        match bound_key_cmp(&candidate, false, existing, false) {
            Ordering::Less => true,
            Ordering::Equal => !candidate.inclusive && existing.inclusive,
            Ordering::Greater => false,
        }
    });
    if should_replace {
        *current = Some(candidate);
    }
}

/// What: Determine whether an intersected version interval contains any version.
///
/// Inputs:
/// - `range`: Candidate lower and upper version bounds.
///
/// Output:
/// - Returns `true` for compatible or unbounded ranges.
///
/// Details:
/// - Compares bound keys ([`bound_key_cmp`]); equal keys are compatible only when both bounds
///   include the point.
fn range_is_valid(range: &DependencyConstraintRange) -> bool {
    let (Some(lower), Some(upper)) = (&range.lower, &range.upper) else {
        return true;
    };
    match bound_key_cmp(lower, true, upper, false) {
        Ordering::Less => true,
        Ordering::Greater => false,
        Ordering::Equal => lower.inclusive && upper.inclusive,
    }
}

/// What: Merge an edge constraint into a selected graph node.
///
/// Inputs:
/// - `node`: Selected graph node.
/// - `requirement`: Direct-package version requirement from an incoming edge.
/// - `parent`: Parent package that declared the requirement.
/// - `diagnostics`: Resolution diagnostics.
///
/// Output:
/// - Updates the node's compatible range or emits an incompatibility diagnostic.
///
/// Details:
/// - Virtual-provider constraints are validated against `provides` separately and are not applied to
///   the provider's own package version interval.
fn merge_node_requirement(
    node: &mut DependencyGraphNode,
    requirement: &str,
    parent: Option<&str>,
    diagnostics: &mut Vec<DependencyGraphDiagnostic>,
) {
    if !requirement_is_well_formed(requirement) {
        push_diagnostic(
            diagnostics,
            DependencyGraphDiagnosticKind::MalformedConstraint,
            &node.name,
            parent.map(str::to_string),
            format!("requirement '{requirement}' has no supported operator and version"),
        );
        return;
    }
    let Some(range) = intersect_requirement(&node.constraints, requirement) else {
        push_diagnostic(
            diagnostics,
            DependencyGraphDiagnosticKind::IncompatibleConstraints,
            &node.name,
            parent.map(str::to_string),
            format!("requirement '{requirement}' has no compatible intersection"),
        );
        return;
    };
    node.constraints = range;
}

/// What: Validate the syntax accepted by graph constraint intersection.
///
/// Inputs:
/// - `requirement`: Empty requirement or an operator-prefixed version requirement.
///
/// Output:
/// - `true` for empty requirements and supported operators with a non-empty version.
///
/// Details:
/// - Keeps malformed metadata diagnostics distinct from valid but incompatible intervals.
fn requirement_is_well_formed(requirement: &str) -> bool {
    requirement.is_empty()
        || [">=", "<=", "=", ">", "<"]
            .iter()
            .find_map(|operator| requirement.strip_prefix(operator))
            .is_some_and(|version| !version.is_empty())
}

/// What: Add a graph edge while preserving a stable duplicate-free result.
///
/// Inputs:
/// - `edges`: Existing graph edges.
/// - `parent`: Actual parent package.
/// - `child`: Actual selected or missing child package.
/// - `requested_name`: Dependency name written by the parent.
/// - `version_req`: Requested version constraint.
///
/// Output:
/// - Appends the edge; `resolve_graph` removes duplicates after its final edge sort.
///
/// Details:
/// - Multiple requirements for one package remain distinct edges when their constraints differ.
fn add_edge(
    edges: &mut Vec<DependencyGraphEdge>,
    parent: Option<&str>,
    child: &str,
    requested_name: &str,
    version_req: &str,
) {
    let Some(parent) = parent else {
        return;
    };
    let edge = DependencyGraphEdge {
        from: parent.to_string(),
        to: child.to_string(),
        requested_name: requested_name.to_string(),
        version_req: version_req.to_string(),
    };
    edges.push(edge);
}

/// What: Process an unavailable or failed metadata response.
///
/// Inputs:
/// - `pending`: Request being resolved.
/// - `response`: Missing or failed provider response.
/// - `nodes`, `edges`, `roots`, `config`, and `diagnostics`: Mutable graph state.
///
/// Output:
/// - Adds a partial missing node and edge when the node bound permits it.
///
/// Details:
/// - Provider errors remain structured diagnostics and do not abort unrelated resolution branches.
fn process_unavailable_metadata(
    pending: &PendingRequest,
    response: &DependencyMetadataResponse,
    nodes: &mut BTreeMap<String, DependencyGraphNode>,
    edges: &mut Vec<DependencyGraphEdge>,
    roots: &mut BTreeSet<String>,
    config: &DependencyGraphConfig,
    diagnostics: &mut Vec<DependencyGraphDiagnostic>,
) {
    let (kind, message) = match response {
        DependencyMetadataResponse::Missing { reason, .. } => (
            DependencyGraphDiagnosticKind::MissingMetadata,
            format!("metadata unavailable: {reason}"),
        ),
        DependencyMetadataResponse::Failure { message, .. } => (
            DependencyGraphDiagnosticKind::MetadataFailure,
            format!("metadata retrieval failed: {message}"),
        ),
        DependencyMetadataResponse::Found(_) => return,
    };
    push_diagnostic(
        diagnostics,
        kind,
        &pending.requested_name,
        pending.parent.clone(),
        message,
    );
    let node = missing_node(&pending.requested_name, pending.depth, None);
    if insert_node_if_allowed(node, nodes, config, diagnostics) {
        add_edge(
            edges,
            pending.parent.as_deref(),
            &pending.requested_name,
            &pending.requested_name,
            &pending.version_req,
        );
        if pending.parent.is_none() {
            roots.insert(pending.requested_name.clone());
        }
    }
}

/// What: Select and validate a package output from injected `.SRCINFO` metadata.
///
/// Inputs:
/// - `metadata`: Parsed provider metadata.
/// - `pending`: Dependency request that selected the metadata.
/// - `diagnostics`: Resolution diagnostics.
///
/// Output:
/// - Returns the selected package output when validation succeeds.
///
/// Details:
/// - Split packages are selected strictly by `metadata.package_name`. Virtual provider selections
///   must prove the originally requested name through a matching `provides` entry.
fn select_srcinfo_package<'m>(
    metadata: &'m ParsedMetadata,
    pending: &PendingRequest,
    diagnostics: &mut Vec<DependencyGraphDiagnostic>,
) -> Option<&'m SrcinfoPackage> {
    let Some(package) = metadata
        .data
        .packages
        .iter()
        .find(|package| package.name == metadata.package_name)
    else {
        push_diagnostic(
            diagnostics,
            DependencyGraphDiagnosticKind::MalformedSrcinfo,
            &pending.requested_name,
            pending.parent.clone(),
            format!(
                ".SRCINFO does not contain selected package output '{}'",
                metadata.package_name
            ),
        );
        return None;
    };
    let provider_verified =
        || provider_satisfies_request(package, &pending.requested_name, &pending.version_req);
    if metadata.package_name != pending.requested_name && !provider_verified() {
        push_diagnostic(
            diagnostics,
            DependencyGraphDiagnosticKind::MetadataProtocol,
            &pending.requested_name,
            pending.parent.clone(),
            format!(
                "selected provider '{}' does not verify requested virtual dependency",
                metadata.package_name
            ),
        );
        return None;
    }
    Some(package)
}

/// What: Collect included dependency fields from a selected `.SRCINFO` package.
///
/// Inputs:
/// - `package`: Selected package-output metadata.
/// - Inclusion flags from the legacy resolver configuration.
///
/// Output:
/// - Returns deduplicated dependency specifications in lexical order.
///
/// Details:
/// - Runtime dependencies are always included; optional, make, and check dependencies remain
///   opt-in to preserve the old resolver's configuration semantics.
fn selected_dependencies(
    package: &SrcinfoPackage,
    include_optdepends: bool,
    include_makedepends: bool,
    include_checkdepends: bool,
) -> Vec<String> {
    let mut dependencies = package.depends.clone();
    if include_optdepends {
        dependencies.extend(
            package
                .optdepends
                .iter()
                .map(|entry| optdepend_spec(entry).to_string()),
        );
    }
    if include_makedepends {
        dependencies.extend(package.makedepends.clone());
    }
    if include_checkdepends {
        dependencies.extend(package.checkdepends.clone());
    }
    dependencies.sort();
    dependencies.dedup();
    dependencies
}

/// What: Process verified metadata and enqueue its bounded child dependency requests.
///
/// Inputs:
/// - `pending`: Request and active traversal path.
/// - `metadata`: Verified provider metadata.
/// - Resolution flags, bounds, and mutable graph state.
///
/// Output:
/// - Adds a graph node/edge and queues selected child requests when allowed.
///
/// Details:
/// - Cycles, depth limits, node limits, malformed metadata, and incompatible constraints become
///   diagnostics while sibling traversal continues in lexical order.
#[allow(clippy::too_many_arguments)]
fn process_found_metadata(
    pending: PendingRequest,
    metadata: &ParsedMetadata,
    include_optdepends: bool,
    include_makedepends: bool,
    include_checkdepends: bool,
    nodes: &mut BTreeMap<String, DependencyGraphNode>,
    edges: &mut Vec<DependencyGraphEdge>,
    roots: &mut BTreeSet<String>,
    config: &DependencyGraphConfig,
    diagnostics: &mut Vec<DependencyGraphDiagnostic>,
    frontier: &mut Frontier,
    expanded_depths: &mut BTreeMap<String, usize>,
) {
    let Some(package) = select_srcinfo_package(metadata, &pending, diagnostics) else {
        let missing = missing_node(
            &pending.requested_name,
            pending.depth,
            Some(metadata.source.clone()),
        );
        if insert_node_if_allowed(missing, nodes, config, diagnostics) {
            add_edge(
                edges,
                pending.parent.as_deref(),
                &pending.requested_name,
                &pending.requested_name,
                &pending.version_req,
            );
            if pending.parent.is_none() {
                roots.insert(pending.requested_name);
            }
        }
        return;
    };
    let data = &metadata.data;
    let selected_name = package.name.clone();
    let is_provider = selected_name != pending.requested_name;
    if !nodes.contains_key(&selected_name) {
        let node = DependencyGraphNode {
            name: selected_name.clone(),
            pkgbase: (!data.pkgbase.is_empty()).then_some(data.pkgbase.clone()),
            version: srcinfo_version(data),
            provenance: DependencyProvenance {
                requested_name: pending.requested_name.clone(),
                source: Some(metadata.source.clone()),
                provider: is_provider.then_some(selected_name.clone()),
            },
            status: DependencyGraphNodeStatus::Resolved,
            constraints: DependencyConstraintRange::default(),
            provides: package.provides.clone(),
            conflicts: package.conflicts.clone(),
            depth: pending.depth,
        };
        if !insert_node_if_allowed(node, nodes, config, diagnostics) {
            return;
        }
    }
    add_edge(
        edges,
        pending.parent.as_deref(),
        &selected_name,
        &pending.requested_name,
        &pending.version_req,
    );
    if pending.parent.is_none() {
        roots.insert(selected_name.clone());
    }
    let Some(node) = nodes.get_mut(&selected_name) else {
        return;
    };
    node.depth = node.depth.min(pending.depth);
    if !is_provider {
        merge_node_requirement(
            node,
            &pending.version_req,
            pending.parent.as_deref(),
            diagnostics,
        );
    }
    if pending.path.contains(&selected_name) {
        push_diagnostic(
            diagnostics,
            DependencyGraphDiagnosticKind::Cycle,
            &selected_name,
            pending.parent,
            "dependency cycle detected; branch expansion stopped",
        );
        return;
    }
    if !mark_expansion(expanded_depths, &selected_name, pending.depth) {
        return;
    }
    if pending.depth >= config.max_depth {
        let has_dependencies = !selected_dependencies(
            package,
            include_optdepends,
            include_makedepends,
            include_checkdepends,
        )
        .is_empty();
        if has_dependencies {
            push_diagnostic(
                diagnostics,
                DependencyGraphDiagnosticKind::DepthLimit,
                &selected_name,
                None,
                format!(
                    "dependency graph depth limit ({}) reached",
                    config.max_depth
                ),
            );
        }
        return;
    }
    let next_path: Rc<[String]> = pending
        .path
        .iter()
        .chain(std::iter::once(&selected_name))
        .cloned()
        .collect();
    for dependency in selected_dependencies(
        package,
        include_optdepends,
        include_makedepends,
        include_checkdepends,
    ) {
        let specification = parse_dep_spec(&dependency);
        if specification.name.is_empty() {
            continue;
        }
        frontier.push(PendingRequest {
            parent: Some(selected_name.clone()),
            requested_name: specification.name,
            version_req: specification.version_req,
            depth: pending.depth + 1,
            path: Rc::clone(&next_path),
        });
    }
}

/// What: Record the shallowest expansion depth for one selected package.
///
/// Inputs:
/// - `expanded_depths`: Package-to-shallowest-expanded-depth map.
/// - `package`: Selected package identity.
/// - `depth`: Incoming traversal depth.
///
/// Output:
/// - `true` when children must be expanded, `false` for an already-expanded equal/deeper path.
///
/// Details:
/// - Bounds traversal work by package/depth instead of the exponential number of distinct paths.
/// - A later shallower path is allowed to expand because it can reach children hidden by the
///   maximum-depth bound on an earlier path.
fn mark_expansion(
    expanded_depths: &mut BTreeMap<String, usize>,
    package: &str,
    depth: usize,
) -> bool {
    if expanded_depths
        .get(package)
        .is_some_and(|known_depth| *known_depth <= depth)
    {
        return false;
    }
    expanded_depths.insert(package.to_string(), depth);
    true
}

/// What: Match a declared conflict against one resolved package or virtual provider.
///
/// Inputs:
/// - `conflict`: Raw conflict specification.
/// - `candidate`: Other resolved graph node.
///
/// Output:
/// - Returns `true` when package or virtual identity and any version requirement match.
///
/// Details:
/// - Versioned virtual provides use their declared `=version`; unversioned provides only satisfy
///   unversioned conflicts, avoiding unverified version assumptions.
fn conflict_matches_node(conflict: &str, candidate: &DependencyGraphNode) -> bool {
    let conflict_spec = parse_dep_spec(conflict);
    if conflict_spec.name.is_empty() {
        return false;
    }
    if candidate.name == conflict_spec.name {
        return conflict_spec.version_req.is_empty()
            || candidate
                .version
                .as_deref()
                .is_some_and(|version| version_satisfies(version, &conflict_spec.version_req));
    }
    candidate.provides.iter().any(|provided| {
        let provided_spec = parse_dep_spec(provided);
        if provided_spec.name != conflict_spec.name {
            return false;
        }
        if conflict_spec.version_req.is_empty() {
            return true;
        }
        provided_spec
            .version_req
            .strip_prefix('=')
            .is_some_and(|version| version_satisfies(version, &conflict_spec.version_req))
    })
}

/// What: Index graph nodes by the names they have or provide.
///
/// Inputs:
/// - `nodes`: Graph nodes.
///
/// Output:
/// - For each name the positions of its nodes, ascending and without repeats.
///
/// Details:
/// - A node may provide one name in many versions. It is listed once, because a conflict check
///   reads all its `provides` anyway.
fn nodes_by_offered_name(nodes: &[&DependencyGraphNode]) -> HashMap<String, Vec<usize>> {
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, node) in nodes.iter().enumerate() {
        let provided = node.provides.iter().map(|spec| parse_dep_spec(spec).name);
        for name in std::iter::once(node.name.clone()).chain(provided) {
            let indices = by_name.entry(name).or_default();
            if indices.last() != Some(&index) {
                indices.push(index);
            }
        }
    }
    by_name
}

/// What: Mark mutually conflicting graph nodes and preserve conflict diagnostics.
///
/// Inputs:
/// - `nodes`: Resolved graph nodes indexed by package name.
/// - `diagnostics`: Resolution diagnostics.
///
/// Output:
/// - Updates conflicting node status and appends deterministic conflict events.
///
/// Details:
/// - The check works for official, local, and AUR metadata because it relies only on verified
///   injected source metadata and does not infer a source from missing system commands.
/// - Looks up each conflict among the nodes that have or provide its name, so the cost follows
///   the number of declared conflicts instead of the number of node pairs.
fn apply_conflicts(
    nodes: &mut BTreeMap<String, DependencyGraphNode>,
    diagnostics: &mut Vec<DependencyGraphDiagnostic>,
) {
    let resolved: Vec<&DependencyGraphNode> = nodes
        .values()
        .filter(|node| node.status == DependencyGraphNodeStatus::Resolved)
        .collect();
    if resolved.iter().all(|node| node.conflicts.is_empty()) {
        return;
    }
    let by_name = nodes_by_offered_name(&resolved);
    // Ordered by left, then right node, which is the order diagnostics are reported in.
    let mut pairs = BTreeSet::new();
    for (index, node) in resolved.iter().enumerate() {
        for conflict in &node.conflicts {
            let candidates = by_name.get(&parse_dep_spec(conflict).name);
            for &other in candidates.into_iter().flatten() {
                if other != index && conflict_matches_node(conflict, resolved[other]) {
                    pairs.insert((index.min(other), index.max(other)));
                }
            }
        }
    }
    let matches: Vec<(String, String)> = pairs
        .into_iter()
        .map(|(left, right)| (resolved[left].name.clone(), resolved[right].name.clone()))
        .collect();
    for (left_name, right_name) in matches {
        if let Some(left) = nodes.get_mut(&left_name) {
            left.status = DependencyGraphNodeStatus::Conflicting;
        }
        if let Some(right) = nodes.get_mut(&right_name) {
            right.status = DependencyGraphNodeStatus::Conflicting;
        }
        push_diagnostic(
            diagnostics,
            DependencyGraphDiagnosticKind::Conflict,
            left_name,
            Some(right_name),
            "declared package or virtual conflict matched another resolved graph node",
        );
    }
}

/// What: Choose the names for one provider batch.
///
/// Inputs:
/// - `first`: Requested name being processed; always fetched.
/// - `frontier`: Remaining requests, in processing order.
/// - `cache`: Names whose metadata is already known.
/// - `reserved`: Current nodes plus fetched names whose requests are still queued.
/// - `config`: Batch and node bounds.
///
/// Output:
/// - `first` followed by uncached lookahead names in frontier order.
///
/// Details:
/// - Lookahead uses only capacity not yet admitted or reserved, so speculative fetches cannot
///   exceed `max_nodes`. Reservations never reject `first`, so a request mapping to an existing
///   node is still processed.
fn plan_batch(
    first: &str,
    frontier: &Frontier,
    cache: &BTreeMap<String, CachedResponse>,
    reserved: usize,
    config: &DependencyGraphConfig,
) -> Vec<String> {
    let mut batch = vec![first.to_string()];
    for name in frontier.requested_names() {
        if batch.len() >= config.max_concurrency || reserved + batch.len() >= config.max_nodes {
            break;
        }
        if !cache.contains_key(name) && !batch.iter().any(|queued| queued == name) {
            batch.push(name.to_string());
        }
    }
    batch
}

/// What: Fetch one provider batch into the metadata cache.
///
/// Inputs:
/// - `provider`: Metadata provider.
/// - `batch`: Unique uncached requested names.
/// - `config`: Timeout bound.
/// - `cache`: Per-run response cache.
/// - `diagnostics`: Resolution diagnostics.
///
/// Output:
/// - Caches one response per name.
///
/// Details:
/// - A provider call that exceeds `metadata_timeout` turns the whole batch into failures with a
///   `Timeout` diagnostic per name.
fn fetch_batch<P: DependencyMetadataProvider>(
    provider: &P,
    batch: &[String],
    config: &DependencyGraphConfig,
    cache: &mut BTreeMap<String, CachedResponse>,
    diagnostics: &mut Vec<DependencyGraphDiagnostic>,
) {
    let started = Instant::now();
    let responses = provider.fetch_metadata(batch, config.metadata_timeout);
    if started.elapsed() <= config.metadata_timeout {
        cache_batch_responses(batch, responses, cache, diagnostics);
        return;
    }
    for name in batch {
        push_diagnostic(
            diagnostics,
            DependencyGraphDiagnosticKind::Timeout,
            name,
            None,
            format!(
                "metadata provider exceeded timeout of {:?}",
                config.metadata_timeout
            ),
        );
    }
    let failures = batch
        .iter()
        .map(|name| DependencyMetadataResponse::Failure {
            requested_name: name.clone(),
            message: "metadata provider timed out".to_string(),
        })
        .collect();
    cache_batch_responses(batch, failures, cache, diagnostics);
}

/// What: Resolve a bounded dependency graph through injected `.SRCINFO` metadata.
///
/// Inputs:
/// - `packages`: Root package references; their declared source is not treated as metadata proof.
/// - `provider`: Mockable provider returning verified `.SRCINFO` metadata in batches.
/// - `config`: Depth, node, timeout, and provider-batch bounds.
/// - Inclusion flags: Optional, make, and check dependency controls from the legacy resolver.
///
/// Output:
/// - Returns a deterministic graph with partial nodes and diagnostics for non-fatal branch errors.
///
/// Details:
/// - Metadata is cached for the duration of one call, traversed breadth-first in lexical order, and
///   requested in bounded serial batches. This function never executes pacman, an AUR helper, or
///   network I/O itself, keeping `deps` independent from the `aur` feature.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_dependency_graph<P: DependencyMetadataProvider>(
    packages: &[PackageRef],
    provider: &P,
    config: DependencyGraphConfig,
    include_optdepends: bool,
    include_makedepends: bool,
    include_checkdepends: bool,
) -> Result<DependencyGraphResolution> {
    validate_graph_config(&config)?;
    let mut frontier = Frontier::default();
    for package in packages {
        frontier.push(PendingRequest {
            parent: None,
            requested_name: package.name.clone(),
            version_req: String::new(),
            depth: 0,
            path: Rc::default(),
        });
    }
    let mut cache = BTreeMap::new();
    let mut nodes = BTreeMap::new();
    let mut edges = Vec::new();
    let mut roots = BTreeSet::new();
    let mut diagnostics = Vec::new();
    let mut expanded_depths = BTreeMap::new();
    let mut prefetched = HashSet::new();

    while let Some(request) = frontier.pop_first() {
        prefetched.remove(&request.requested_name);
        if !cache.contains_key(&request.requested_name) {
            // why: admission happens only while processing in frontier order and nodes are never
            // removed, so an unfetched name that is not a node can never be admitted any more.
            if nodes.len() >= config.max_nodes && !nodes.contains_key(&request.requested_name) {
                push_diagnostic(
                    &mut diagnostics,
                    DependencyGraphDiagnosticKind::NodeLimit,
                    &request.requested_name,
                    None,
                    format!("dependency graph node limit ({}) reached", config.max_nodes),
                );
                continue;
            }
            let batch = plan_batch(
                &request.requested_name,
                &frontier,
                &cache,
                nodes.len() + prefetched.len(),
                &config,
            );
            fetch_batch(provider, &batch, &config, &mut cache, &mut diagnostics);
            prefetched.extend(batch.into_iter().skip(1));
        }
        let Some(response) = cache.get(&request.requested_name).cloned() else {
            continue;
        };
        match response {
            CachedResponse::Found(metadata) => process_found_metadata(
                request,
                &metadata,
                include_optdepends,
                include_makedepends,
                include_checkdepends,
                &mut nodes,
                &mut edges,
                &mut roots,
                &config,
                &mut diagnostics,
                &mut frontier,
                &mut expanded_depths,
            ),
            CachedResponse::Unavailable(unavailable) => process_unavailable_metadata(
                &request,
                &unavailable,
                &mut nodes,
                &mut edges,
                &mut roots,
                &config,
                &mut diagnostics,
            ),
        }
    }

    apply_conflicts(&mut nodes, &mut diagnostics);
    edges.sort_by(|left, right| {
        left.from
            .cmp(&right.from)
            .then_with(|| left.to.cmp(&right.to))
            .then_with(|| left.requested_name.cmp(&right.requested_name))
            .then_with(|| left.version_req.cmp(&right.version_req))
    });
    // why: `add_edge` appends without a membership scan (quadratic on large `.SRCINFO`
    // files). Edges are never read before this point, and the sort compares every field, so
    // equal edges are adjacent and `dedup` yields the same set in the same order as before.
    edges.dedup();
    diagnostics.sort_by(|left, right| {
        format!("{:?}", left.kind)
            .cmp(&format!("{:?}", right.kind))
            .then_with(|| left.package.cmp(&right.package))
            .then_with(|| left.related_package.cmp(&right.related_package))
            .then_with(|| left.message.cmp(&right.message))
    });
    Ok(DependencyGraphResolution {
        roots: roots.into_iter().collect(),
        nodes: nodes.into_values().collect(),
        edges,
        diagnostics,
    })
}

impl DependencyGraphResolution {
    /// What: Render an already-resolved graph as a stable plain-text dependency tree.
    ///
    /// Inputs:
    /// - `self`: A graph result returned by `DependencyResolver::resolve_graph`.
    ///
    /// Output:
    /// - Returns a deterministic newline-terminated tree without performing metadata resolution.
    ///
    /// Details:
    /// - Children are lexical. A node whose dependencies were already printed is printed again as
    ///   `name (*)` without repeating them (the convention of `cargo tree`), and active-path
    ///   cycles use `↺`. The number of lines is linear in reachable nodes plus edges (bytes still
    ///   grow with indentation depth and label length). Rendering is iterative, so deep graphs do
    ///   not overflow the stack, and does not mutate graph state.
    #[must_use]
    pub fn render_tree(&self) -> String {
        let mut renderer = TreeRenderer::new(self);
        for (index, root) in self.roots.iter().enumerate() {
            renderer.render_root(root, index + 1 < self.roots.len());
        }
        renderer.output
    }
}

/// What: Label shown for a graph node in the rendered tree.
///
/// Inputs:
/// - `node`: Graph node.
///
/// Output:
/// - Borrowed `name`, or owned `name (for requested)` for a provider selected by another name.
///
/// Details:
/// - Borrowing avoids a heap allocation for every non-provider node.
fn render_label(node: &DependencyGraphNode) -> Cow<'_, str> {
    if node.provenance.requested_name == node.name {
        Cow::Borrowed(node.name.as_str())
    } else {
        Cow::Owned(format!(
            "{} (for {})",
            node.name, node.provenance.requested_name
        ))
    }
}

/// One pending node in the iterative render.
struct RenderFrame<'graph> {
    /// Node name.
    name: &'graph str,
    /// Prefix length in `TreeRenderer::prefix` before entering this frame's children.
    prefix_len: usize,
    /// Whether a sibling follows this node.
    has_next: bool,
    /// Index of the next child to visit, or `None` before the node line is written.
    next_child: Option<usize>,
}

/// What: Iterative renderer state for `DependencyGraphResolution::render_tree`.
///
/// Inputs:
/// - Graph borrowed for the duration of one render.
///
/// Output:
/// - Accumulates the rendered text in `output`.
///
/// Details:
/// - Labels and lexical child lists are built once. `expanded` is shared across roots so every
///   node's children are printed at most once. A single reusable `prefix` buffer avoids
///   per-node string allocations.
struct TreeRenderer<'graph> {
    /// Node labels by name; the first node with a name wins, as the 0.3.0 lookup did.
    labels: HashMap<&'graph str, Cow<'graph, str>>,
    /// Lexical, deduplicated children by parent name.
    children: HashMap<&'graph str, Vec<&'graph str>>,
    /// Names on the active path (cycle detection).
    on_path: HashSet<&'graph str>,
    /// Names whose children were already printed.
    expanded: HashSet<&'graph str>,
    /// Reusable indentation prefix for the current DFS path.
    prefix: String,
    /// Rendered text.
    output: String,
}

impl<'graph> TreeRenderer<'graph> {
    /// What: Build the label and child indexes for one graph.
    ///
    /// Inputs:
    /// - `graph`: Graph to render.
    ///
    /// Output:
    /// - Renderer with empty output.
    ///
    /// Details:
    /// - Runs in `O(nodes + edges log edges)` without allocating a `BTreeSet` per parent.
    fn new(graph: &'graph DependencyGraphResolution) -> Self {
        let mut labels = HashMap::with_capacity(graph.nodes.len());
        for node in &graph.nodes {
            labels
                .entry(node.name.as_str())
                .or_insert_with(|| render_label(node));
        }
        let mut children: HashMap<&str, Vec<&str>> = HashMap::with_capacity(graph.nodes.len());
        for edge in &graph.edges {
            children
                .entry(edge.from.as_str())
                .or_default()
                .push(edge.to.as_str());
        }
        for kids in children.values_mut() {
            kids.sort_unstable();
            kids.dedup();
        }
        let capacity = graph
            .edges
            .len()
            .saturating_mul(24)
            .saturating_add(graph.nodes.len().saturating_mul(16));
        Self {
            labels,
            children,
            on_path: HashSet::with_capacity(64),
            expanded: HashSet::with_capacity(graph.nodes.len()),
            prefix: String::with_capacity(128),
            output: String::with_capacity(capacity),
        }
    }

    /// What: Render one root and its descendants.
    ///
    /// Inputs:
    /// - `root`: Root name.
    /// - `has_next`: Whether another root follows.
    ///
    /// Output:
    /// - Appends lines to `output`.
    ///
    /// Details:
    /// - Explicit stack instead of recursion; emits the same lines as the 0.3.0 recursive render
    ///   except that a repeated expanded node is shown as `name (*)`.
    fn render_root(&mut self, root: &'graph str, has_next: bool) {
        self.prefix.clear();
        let mut stack = vec![RenderFrame {
            name: root,
            prefix_len: 0,
            has_next,
            next_child: None,
        }];
        while let Some(frame) = stack.last_mut() {
            let Some(index) = frame.next_child else {
                if self.enter(frame) {
                    // why: roots also get a connector, so every child prefix extends its parent's
                    // prefix, as in 0.3.0.
                    self.prefix
                        .push_str(if frame.has_next { "│   " } else { "    " });
                    frame.next_child = Some(0);
                } else {
                    stack.pop();
                }
                continue;
            };
            let kids = self.children.get(frame.name).map_or(&[][..], Vec::as_slice);
            let Some(child) = kids.get(index).copied() else {
                self.on_path.remove(frame.name);
                self.prefix.truncate(frame.prefix_len);
                stack.pop();
                continue;
            };
            frame.next_child = Some(index + 1);
            let child_has_next = index + 1 < kids.len();
            let child_prefix_len = self.prefix.len();
            stack.push(RenderFrame {
                name: child,
                prefix_len: child_prefix_len,
                has_next: child_has_next,
                next_child: None,
            });
        }
    }

    /// What: Write a node line and decide whether to visit its children.
    ///
    /// Inputs:
    /// - `frame`: Node being entered.
    ///
    /// Output:
    /// - `true` when the children must be visited next.
    ///
    /// Details:
    /// - Active-path nodes print `↺`; already expanded nodes with children print ` (*)`.
    fn enter(&mut self, frame: &RenderFrame<'graph>) -> bool {
        let has_children = self
            .children
            .get(frame.name)
            .is_some_and(|kids| !kids.is_empty());
        let repeated = has_children
            && !self.on_path.contains(frame.name)
            && self.expanded.contains(frame.name);
        self.output.push_str(&self.prefix);
        self.output.push_str(if frame.has_next {
            "├── "
        } else {
            "└── "
        });
        match self.labels.get(frame.name) {
            Some(label) => self.output.push_str(label),
            None => self.output.push_str(frame.name),
        }
        if repeated {
            self.output.push_str(" (*)");
        }
        self.output.push('\n');
        if self.on_path.contains(frame.name) {
            self.output.push_str(&self.prefix);
            self.output.push_str("    ↺\n");
            return false;
        }
        if repeated {
            return false;
        }
        self.expanded.insert(frame.name);
        self.on_path.insert(frame.name);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What: Verify epoch and pkgrel-aware constraint intersection.
    ///
    /// Inputs:
    /// - Static compatible and incompatible requirement strings.
    ///
    /// Output:
    /// - Confirms lower and upper bounds use full package version semantics.
    ///
    /// Details:
    /// - The test is pure and does not require host package metadata or a provider.
    #[test]
    fn intersect_requirement_handles_epoch_and_pkgrel() {
        let range = intersect_requirement(&DependencyConstraintRange::default(), ">=1:2.0-3")
            .unwrap_or_default();
        let range = intersect_requirement(&range, "<=1:3.0-1").unwrap_or_default();
        assert_eq!(
            range.lower.as_ref().map(|bound| bound.version.as_str()),
            Some("1:2.0-3")
        );
        assert_eq!(
            range.upper.as_ref().map(|bound| bound.version.as_str()),
            Some("1:3.0-1")
        );
        assert!(intersect_requirement(&range, "<1:2.0-3").is_none());
    }

    /// What: Fold requirements with `intersect_requirement` in the given order.
    ///
    /// Inputs:
    /// - `requirements`: Requirements without the package name.
    ///
    /// Output:
    /// - `true` when the intersection is non-empty.
    ///
    /// Details:
    /// - Test helper for the W02-R1-1 reviewer cases.
    fn fold_is_compatible(requirements: &[&str]) -> bool {
        requirements
            .iter()
            .try_fold(
                DependencyConstraintRange::default(),
                |range, requirement| intersect_requirement(&range, requirement),
            )
            .is_some()
    }

    #[test]
    /// What: W02-R1-1 reviewer cases are order- and spelling-independent.
    ///
    /// Inputs:
    /// - Requirement sets folded in every order.
    ///
    /// Output:
    /// - `>=1.001`/`>1.1`/`<=1.1` and `>=1.001`/`<1.1` are empty; `>1.0-1`/`=1.0`,
    ///   `>=1.0`/`<=1.0-1` and `=1.0`/`>=1.0-1` are compatible; `>=1.0-2`/`<=1.0-1` is empty.
    ///
    /// Details:
    /// - Expected answers come from host `vercmp` (`1.001 1.1` = 0, `1.0-2 1.0` = 0) and alpm's
    ///   pkgver-only rule; 0.3.0 broke ties by string equality.
    fn intersect_requirement_bound_keys_follow_alpm() {
        let cases: [(&[&str], bool); 7] = [
            (&[">=1.001", ">1.1", "<=1.1"], false),
            (&[">=1.001", "<1.1"], false),
            (&[">1.0-1", "=1.0"], true),
            (&[">=1.0", "<=1.0-1"], true),
            (&["=1.0", ">=1.0-1"], true),
            (&[">=1.0-2", "<=1.0-1"], false),
            (&[">=1.0", "<1.0"], false),
        ];
        for (requirements, expected) in cases {
            let mut forward = requirements.to_vec();
            assert_eq!(fold_is_compatible(&forward), expected, "{forward:?}");
            forward.reverse();
            assert_eq!(fold_is_compatible(&forward), expected, "{forward:?}");
            if requirements.len() == 3 {
                let rotated = [requirements[1], requirements[2], requirements[0]];
                assert_eq!(fold_is_compatible(&rotated), expected, "{rotated:?}");
            }
        }
    }

    #[test]
    /// What: Release-less bounds use sentinels; equal spellings pick the stricter bound.
    ///
    /// Inputs:
    /// - `>=1.1` then `>1.001`; `<=1.1` then `<1.001`.
    ///
    /// Output:
    /// - The exclusive bound replaces the inclusive one regardless of spelling.
    ///
    /// Details:
    /// - None.
    fn intersect_requirement_equal_spelling_prefers_exclusive() {
        let range = intersect_requirement(&DependencyConstraintRange::default(), ">=1.1")
            .and_then(|range| intersect_requirement(&range, ">1.001"))
            .and_then(|range| intersect_requirement(&range, "<=1.1"))
            .and_then(|range| intersect_requirement(&range, "<1.001"));
        assert!(range.is_none());
        let lower = intersect_requirement(&DependencyConstraintRange::default(), ">=1.1")
            .and_then(|range| intersect_requirement(&range, ">1.001"))
            .and_then(|range| range.lower);
        assert_eq!(
            lower,
            Some(DependencyVersionBound {
                version: "1.001".to_string(),
                inclusive: false
            })
        );
    }

    /// What: Verify graph configuration rejects disabled safety bounds.
    ///
    /// Inputs:
    /// - Default config with each mandatory bound set to zero in turn.
    ///
    /// Output:
    /// - Confirms invalid bounds return errors before provider I/O.
    ///
    /// Details:
    /// - A zero depth remains valid because it intentionally permits root-only metadata resolution.
    #[test]
    fn validate_graph_config_rejects_zero_mandatory_bounds() {
        assert!(
            validate_graph_config(&DependencyGraphConfig {
                max_nodes: 0,
                ..DependencyGraphConfig::default()
            })
            .is_err()
        );
        assert!(
            validate_graph_config(&DependencyGraphConfig {
                metadata_timeout: Duration::ZERO,
                ..DependencyGraphConfig::default()
            })
            .is_err()
        );
        assert!(
            validate_graph_config(&DependencyGraphConfig {
                max_concurrency: 0,
                ..DependencyGraphConfig::default()
            })
            .is_err()
        );
    }

    /// What: Verify shared graph nodes expand once unless later reached by a shallower path.
    ///
    /// Inputs:
    /// - Repeated package/depth pairs against one expansion map.
    ///
    /// Output:
    /// - Equal/deeper repeats are skipped; a shallower repeat is accepted once.
    ///
    /// Details:
    /// - Prevents traversal work from scaling with the number of paths through dense shared graphs.
    #[test]
    fn expansion_memoization_bounds_shared_paths() {
        let mut expanded = BTreeMap::new();
        assert!(mark_expansion(&mut expanded, "shared", 4));
        assert!(!mark_expansion(&mut expanded, "shared", 4));
        assert!(!mark_expansion(&mut expanded, "shared", 6));
        assert!(mark_expansion(&mut expanded, "shared", 2));
        assert!(!mark_expansion(&mut expanded, "shared", 3));
    }

    /// What: Verify malformed requirements are distinguished from valid incompatible intervals.
    ///
    /// Inputs:
    /// - Empty, valid operator-prefixed, operator-less, and empty-version requirements.
    ///
    /// Output:
    /// - Only syntax accepted by interval intersection is reported well formed.
    ///
    /// Details:
    /// - Keeps actionable metadata diagnostics from mislabeling malformed input as a range conflict.
    #[test]
    fn requirement_validation_distinguishes_malformed_constraints() {
        assert!(requirement_is_well_formed(""));
        assert!(requirement_is_well_formed(">=1.0"));
        assert!(!requirement_is_well_formed("1.0"));
        assert!(!requirement_is_well_formed(">="));
    }
    /// What: Graph edge with an empty requirement.
    ///
    /// Inputs:
    /// - `from`, `to`: Edge ends.
    ///
    /// Output:
    /// - Edge whose requested name is `to`.
    ///
    /// Details:
    /// - Render tests only.
    fn render_edge(from: &str, to: &str) -> DependencyGraphEdge {
        DependencyGraphEdge {
            from: from.to_string(),
            to: to.to_string(),
            requested_name: to.to_string(),
            version_req: String::new(),
        }
    }

    /// What: Graph from roots and `(from, to)` pairs, without nodes.
    ///
    /// Inputs:
    /// - `roots`: Root names.
    /// - `edges`: Edge pairs.
    ///
    /// Output:
    /// - Resolution whose labels fall back to plain names.
    ///
    /// Details:
    /// - Render tests only.
    fn render_graph(roots: &[&str], edges: &[(&str, &str)]) -> DependencyGraphResolution {
        DependencyGraphResolution {
            roots: roots.iter().map(ToString::to_string).collect(),
            nodes: Vec::new(),
            edges: edges.iter().map(|(f, t)| render_edge(f, t)).collect(),
            diagnostics: Vec::new(),
        }
    }

    /// What: T-AST01-3, a tree with two roots and a provider label renders unchanged.
    ///
    /// Inputs:
    /// - Roots `alpha`, `beta`; `alpha -> {a1, a2}`, `a1 -> a1x`, `beta -> real` selected for
    ///   `virt`.
    ///
    /// Output:
    /// - The literal tree below, byte-identical to the 0.3.0 render.
    ///
    /// Details:
    /// - Hand-written from the format rules and checked against the pre-change output.
    #[test]
    fn render_tree_golden_tree_unchanged() {
        let mut graph = render_graph(
            &["alpha", "beta"],
            &[
                ("alpha", "a1"),
                ("alpha", "a2"),
                ("a1", "a1x"),
                ("beta", "real"),
            ],
        );
        graph.edges[3].requested_name = "virt".to_string();
        graph.nodes.push(DependencyGraphNode {
            name: "real".to_string(),
            pkgbase: None,
            version: None,
            provenance: DependencyProvenance {
                requested_name: "virt".to_string(),
                source: None,
                provider: Some("real".to_string()),
            },
            status: DependencyGraphNodeStatus::Resolved,
            constraints: DependencyConstraintRange::default(),
            provides: vec!["virt".to_string()],
            conflicts: Vec::new(),
            depth: 1,
        });
        assert_eq!(
            graph.render_tree(),
            "├── alpha\n│   ├── a1\n│   │   └── a1x\n│   └── a2\n└── beta\n    └── real (for virt)\n"
        );
    }

    /// What: T-AST01-4, cycle and single-node renders are unchanged.
    ///
    /// Inputs:
    /// - `a -> b -> a`; a single root without edges.
    ///
    /// Output:
    /// - The literal 0.3.0 renders.
    ///
    /// Details:
    /// - Checked against the pre-change output.
    #[test]
    fn render_tree_cycle_and_single_node_unchanged() {
        let cycle = render_graph(&["a"], &[("a", "b"), ("b", "a")]);
        assert_eq!(
            cycle.render_tree(),
            "└── a\n    └── b\n        └── a\n            ↺\n"
        );
        assert_eq!(render_graph(&["a"], &[]).render_tree(), "└── a\n");
    }

    /// What: T-AST01-5, a shared subtree is printed once, later occurrences get ` (*)`.
    ///
    /// Inputs:
    /// - `root -> {l, r}`, `l -> s`, `r -> s`, `s -> t`; and a shared leaf `x`.
    ///
    /// Output:
    /// - Second `s` renders as `s (*)`; a shared leaf prints twice without `(*)`.
    ///
    /// Details:
    /// - Only the `(*)` line differs from 0.3.0.
    #[test]
    fn render_tree_marks_repeated_subtree() {
        let shared = render_graph(
            &["root"],
            &[
                ("root", "l"),
                ("root", "r"),
                ("l", "s"),
                ("r", "s"),
                ("s", "t"),
            ],
        );
        assert_eq!(
            shared.render_tree(),
            "└── root\n    ├── l\n    │   └── s\n    │       └── t\n    └── r\n        └── s (*)\n"
        );
        let leaf = render_graph(
            &["root"],
            &[("root", "l"), ("root", "r"), ("l", "x"), ("r", "x")],
        );
        assert_eq!(
            leaf.render_tree(),
            "└── root\n    ├── l\n    │   └── x\n    └── r\n        └── x\n"
        );
    }

    /// What: T-AST01-1, render lines are linear in a layered DAG.
    ///
    /// Inputs:
    /// - Root plus 6 layers of width 5, each node depending on every node of the next layer.
    ///
    /// Output:
    /// - Line count equals roots plus distinct edges (131).
    ///
    /// Details:
    /// - 0.3.0 printed 19,531 lines for this graph.
    #[test]
    fn render_tree_lines_linear_in_edges() {
        let width = 5;
        let layers = 6;
        let mut pairs = Vec::new();
        for i in 0..width {
            pairs.push(("root".to_string(), format!("l1n{i}")));
        }
        for layer in 1..layers {
            for from in 0..width {
                for to in 0..width {
                    pairs.push((format!("l{layer}n{from}"), format!("l{}n{to}", layer + 1)));
                }
            }
        }
        let graph = DependencyGraphResolution {
            roots: vec!["root".to_string()],
            nodes: Vec::new(),
            edges: pairs.iter().map(|(f, t)| render_edge(f, t)).collect(),
            diagnostics: Vec::new(),
        };
        let distinct = pairs.iter().collect::<BTreeSet<_>>().len();
        assert_eq!(graph.render_tree().lines().count(), 1 + distinct);
    }

    /// What: Child half of T-AST01-2: render a 3,000-edge chain on a 256 KiB stack.
    ///
    /// Inputs:
    /// - Chain `p0 -> p1 -> ... -> p3000`.
    ///
    /// Output:
    /// - 3,001 lines; a recursive render overflows the stack and aborts the process.
    ///
    /// Details:
    /// - Ignored: run only by `render_tree_deep_chain_is_iterative` in a separate process.
    #[test]
    #[ignore = "run in a child process by render_tree_deep_chain_is_iterative"]
    fn render_tree_deep_chain_child() {
        let edges = (0..3_000)
            .map(|i| render_edge(&format!("p{i}"), &format!("p{}", i + 1)))
            .collect();
        let graph = DependencyGraphResolution {
            roots: vec!["p0".to_string()],
            nodes: Vec::new(),
            edges,
            diagnostics: Vec::new(),
        };
        let lines = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || graph.render_tree().lines().count())
            .expect("spawn render thread")
            .join()
            .expect("render thread");
        assert_eq!(lines, 3_001);
    }

    /// What: T-AST01-2, deep chains render without stack overflow.
    ///
    /// Inputs:
    /// - Re-runs this test binary with only `render_tree_deep_chain_child`.
    ///
    /// Output:
    /// - The child process exits successfully.
    ///
    /// Details:
    /// - A separate process keeps a stack overflow from killing the whole test binary.
    #[test]
    fn render_tree_deep_chain_is_iterative() {
        let exe = std::env::current_exe().expect("current test binary");
        let output = std::process::Command::new(exe)
            .args([
                "deps::graph::tests::render_tree_deep_chain_child",
                "--exact",
                "--ignored",
                "--test-threads=1",
            ])
            .output()
            .expect("run child test");
        assert!(
            output.status.success(),
            "child failed: {:?}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    /// What: Build a graph node for the conflict tests.
    ///
    /// Inputs:
    /// - `name`, `provides`, `conflicts`: Package fields; the version is always `2-1`.
    ///
    /// Output:
    /// - Resolved node.
    ///
    /// Details:
    /// - None.
    fn conflict_node(name: &str, provides: &[&str], conflicts: &[&str]) -> DependencyGraphNode {
        let owned = |values: &[&str]| values.iter().map(ToString::to_string).collect();
        DependencyGraphNode {
            version: Some("2-1".to_string()),
            status: DependencyGraphNodeStatus::Resolved,
            provides: owned(provides),
            conflicts: owned(conflicts),
            ..missing_node(name, 0, None)
        }
    }

    #[test]
    /// What: A node that provides one name in many versions is a candidate once.
    ///
    /// Inputs:
    /// - `a` providing `virt` in three versions and its own name; `b` providing `virt`.
    ///
    /// Output:
    /// - One position per node and name.
    ///
    /// Details:
    /// - Repeats made the conflict check quadratic in the number of versions.
    fn offered_names_list_each_node_once() {
        let a = conflict_node("a", &["virt=1", "virt=2", "virt=3", "a=2"], &[]);
        let b = conflict_node("b", &["virt"], &[]);
        let by_name = nodes_by_offered_name(&[&a, &b]);
        assert_eq!(by_name["virt"], [0, 1]);
        assert_eq!(by_name["a"], [0]);
        assert_eq!(by_name["b"], [1]);
    }

    #[test]
    /// What: The indexed conflict lookup reports each conflicting pair once, in name order.
    ///
    /// Inputs:
    /// - Conflicts by name, by virtual name and by version; mutual conflicts; a package that
    ///   conflicts with what it provides itself; a missing node; an empty conflict name.
    ///
    /// Output:
    /// - The same pairs as checking every node against every other one.
    ///
    /// Details:
    /// - Guards the order of the diagnostics and the statuses, which callers can observe.
    fn apply_conflicts_matches_pairwise_check() {
        let mut missing = conflict_node("m", &["virt"], &["a"]);
        missing.status = DependencyGraphNodeStatus::Missing;
        let mut nodes: BTreeMap<String, DependencyGraphNode> = [
            conflict_node("a", &["virt=1"], &["virt", "z>=2", ">=1"]),
            conflict_node("b", &["virt=3", "virt"], &["a", "z<2"]),
            conflict_node("c", &[], &["virt>=2", "m", "absent"]),
            conflict_node("d", &["other"], &["other"]),
            missing,
            conflict_node("z", &[], &["a"]),
        ]
        .into_iter()
        .map(|node| (node.name.clone(), node))
        .collect();
        let conflicts_with = |left: &DependencyGraphNode, right: &DependencyGraphNode| {
            left.conflicts
                .iter()
                .any(|conflict| conflict_matches_node(conflict, right))
        };
        let resolved: Vec<_> = nodes
            .values()
            .filter(|node| node.status == DependencyGraphNodeStatus::Resolved)
            .collect();
        let mut expected = Vec::new();
        for (index, left) in resolved.iter().enumerate() {
            for right in &resolved[index + 1..] {
                if conflicts_with(left, right) || conflicts_with(right, left) {
                    expected.push((left.name.clone(), right.name.clone()));
                }
            }
        }

        let mut diagnostics = Vec::new();
        apply_conflicts(&mut nodes, &mut diagnostics);

        let reported: Vec<_> = diagnostics
            .into_iter()
            .map(|found| {
                (
                    found.package,
                    found.related_package.expect("related package"),
                )
            })
            .collect();
        assert_eq!(reported, expected);
        let pairs: Vec<_> = reported
            .iter()
            .map(|(left, right)| (left.as_str(), right.as_str()))
            .collect();
        assert_eq!(pairs, [("a", "b"), ("a", "z"), ("b", "c")]);
        let status = |name: &str| nodes[name].status.clone();
        assert_eq!(status("d"), DependencyGraphNodeStatus::Resolved);
        assert_eq!(status("m"), DependencyGraphNodeStatus::Missing);
        assert_eq!(status("c"), DependencyGraphNodeStatus::Conflicting);
    }
}
