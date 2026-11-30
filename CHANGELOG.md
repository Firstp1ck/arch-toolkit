# Changelog

All notable changes to arch-toolkit will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0] - 2026-11-30

### Added

- `deps::get_installed_full_version`, `deps::get_installed_full_versions` and `deps::get_available_full_version`, which return `[epoch:]pkgver-pkgrel` exactly as pacman prints it.
- `index::fetch_official_index_with` and `fetch_official_index_with_async` with `IndexFetchOptions`: fetch the official index for repositories in the given order (for example `detect_enabled_repos()`), report each repository pacman cannot list in `IndexFetchReport::failures` instead of failing the whole fetch, dedup first-seen, and resolve a package name present in several repositories to the first repository, as pacman does. `IndexFetchOptions::new().strict(true)` stops at the first failure.
- `index::IndexError`, a typed error for the new index APIs (`ToolMissing`, `ToolFailed { status, stderr }`, `Cancelled`, `NoRuntime`, ...). It converts into `ArchToolkitError` with `?`.
- `OfficialIndex::from_packages`, which builds an index whose name lookup keeps the first package for each name.
- `index::try_refresh_installed_cache`, `try_refresh_explicit_cache` and their `_async` twins: return `Err` when pacman fails and leave the caller's cache untouched.
- `index::try_spawn_index_refresh`, which returns `Err(IndexError::NoRuntime)` outside a Tokio runtime instead of panicking, and `IndexRefreshHandle::wait_detailed` with typed cancellation and task errors.
- `deps::parse_srcinfo_deps_for(srcinfo, pkgname, arch)` returns the dependencies of one split-package output for one architecture, using makepkg's override rules. `deps::parse_pkgbuild_deps_for(pkgbuild, arch)` also reads `<field>_<arch>` arrays. `deps::host_architecture()` gives the pacman architecture name of the build host. `PackageDependencies` holds the four lists; `into_parts()` returns the old tuple shape. Migration (optional): `parse_srcinfo_deps(text)` → `parse_srcinfo_deps_for(text, pkgname, deps::host_architecture()).map(PackageDependencies::into_parts)`.
- `OfficialIndex::get`: name lookup that never scans on a miss and never returns a package with a different name when the name map is stale.
- `index::save_to_disk_if_nonempty`: saves like `save_to_disk` but keeps the previous file when the index is empty (`Ok(false)`).
- `CacheInvalidator::try_search`, `try_info`, `try_comments`, `try_pkgbuild`, `try_package` and `try_all` return disk-cache removal errors instead of ignoring them. The existing chainable methods are unchanged and remain best-effort. Migration (optional): `client.invalidate_cache().package("x")` → `client.invalidate_cache().try_package("x")?`.
- Constructors and `with_*` builder methods for `OfficialPackage`, `AurPackage` and `SecurityAdvisory`, and `const fn` `InstallOptions::new`/`with_needed`/`with_noconfirm`/`with_aur_only` (usable in `const fn`). Build these types through them instead of struct literals: a later breaking release will mark them `#[non_exhaustive]`, and struct literals will stop compiling then. Migration hint: `InstallOptions { needed: x, noconfirm: true, aur_only: true }` → `InstallOptions::new().with_needed(x)`; `OfficialPackage { name, repo, .. }` → `OfficialPackage::new(name).with_repo(repo)…`; build `OfficialIndex` with `OfficialIndex::from_packages`.
- `ArchClientBuilder::http_client(client)` makes the AUR client send every request through a caller-built `reqwest::Client` (build it with `arch_toolkit::http::reqwest`). Use it for network policy the builder does not expose, such as preferring IPv6 through a custom DNS resolver, a proxy or extra root certificates. The builder's `timeout` and `user_agent` are not applied to a supplied client; set them on the client.
- `arch_toolkit::http::reqwest` re-exports the `reqwest` crate arch-toolkit is built with (features `aur`/`news`). It is not re-exported at the crate root or in the prelude. The new public `http` module can collide with a caller's own item named `http` that is also brought in by a second glob import.

### Changed

- Development: lint toolchain pinned in `rust-toolchain.toml`. CI runs tests independently of clippy and adds semver-checks (against the published release), RustSec audit and rustdoc `-D warnings` gates. `release.fish` runs the same gates plus MSRV checks.
- Option-like names now give "not found" answers: `deps::get_installed_version` returns `PackageNotFound`, `get_available_version` returns `None`, and `batch_fetch_official_deps` skips them. Test doubles for pacman that read operands by position must expect `--` before them (for example `pacman -Sl -- core`).
- `DependencyStatus::Installed { version }`, `ToUpgrade { current, required }` and `DependencyDelta.installed_version` now carry the full version including pkgrel (`1.2-1` instead of `1.2`).
- `sandbox` analysis now reports foreign (AUR/local) installed dependencies like every other dependency, including their version constraints. Before, they were left out of the result.
- `ReverseDependencyAnalyzer::analyze` now returns `Err` when `pacman -Qi` cannot run or fails for a reason other than "package not found", including when pacman is not installed. It used to report such packages as having no dependents, which made a removal look safe. Packages that are not installed are still skipped.
- `DependencyGraphResolution::render_tree` prints a node's dependencies only once; later occurrences appear as `name (*)`. Output for trees and cycles is unchanged. Rendering is iterative and no longer overflows the stack on deep graphs.
- `ResolverConfig.max_depth` documentation: neither `resolve` nor `resolve_graph` reads it; use `DependencyGraphConfig::max_depth`.
- New optional Unix dependency `rustix` (enabled by the `deps` and `index` features) to kill a timed-out tool's whole process group. `Cargo.lock` reuses the existing 1.1.x entry.
- Random jitter (0-500 ms) is now added only while the archlinux.org backoff is raised, not to every rate-limited request. Bursts of AUR requests are spaced exactly 500 ms apart.
- AUR operations wait between retries for the larger of the policy delay and the remaining server-requested cooldown; the public `retry_with_policy` is unchanged. Timeouts, connection errors and 5xx other than 503 with `Retry-After` no longer change the shared backoff.
- Disk cache: each entry now records its full key and filenames use an injective `_XX` escape. Cache files written by 0.3.x are treated as misses once and replaced on the next write.
- `CacheWrapper::invalidate` and `CacheWrapper::clear` now return `Err(CacheError::Io)` when a disk file cannot be removed, as their documentation already stated. Removing an entry that does not exist is still `Ok`.
- AUR operations release the archlinux.org request permit as soon as the HTTP response is read, before parsing comment HTML and before cache writes.
- `ArchClientBuilder::with_env`/`from_env` log a warning naming the variable when an `ARCH_TOOLKIT_*` value is set but cannot be parsed (or is not valid UTF-8). The value is still ignored, and it is not included in the log.
- Replaced the unmaintained `chrono` dependency (RUSTSEC-2026-0543) with `jiff` 1.0 for feed date normalization and AUR comment dates. Output is unchanged for all real dates: `normalize_feed_date` returns the same `YYYY-MM-DD` values, and `AurComment::date` keeps its `YYYY-MM-DD HH:MM (<TZ name or UTC±H[:MM]>)` form, still following `/etc/localtime` when `TZ` is invalid. Dates outside jiff's range are no longer parsed: years outside −9999..=9999, and instants after `9999-12-30T22:00:00Z` or before `-9999-01-02T01:59:59Z` on the RFC 2822 feed path and for AUR comment timestamps and local display. Feed dates fall back to the stripped input string, comment timestamps become `None` and the comment date is shown as written. No API change; crates that enable `aur` or `news` no longer pull in `chrono`.

### Deprecated

- `deps::get_installed_version` → use `deps::get_installed_full_version`; the old function strips the pkgrel, so `>=1.2-2` cannot be checked. Migration: `get_installed_version(name)` → `get_installed_full_version(name)`.
- `deps::get_installed_versions` → `deps::get_installed_full_versions`. Migration: `get_installed_versions()` → `get_installed_full_versions()`.
- `deps::get_available_version` → `deps::get_available_full_version`. Migration: `get_available_version(name)` → `get_available_full_version(name)`.
- `index::fetch_official_index`: it queries a fixed core/extra/multilib list and fails when one is not configured. Migrate: `fetch_official_index()?` → `fetch_official_index_with(&detect_enabled_repos(), &IndexFetchOptions::new())?.index`.
- `index::fetch_official_index_async`: same fixed list; when the pacman attempt fails it falls back to the archweb API (feature `aur`). The replacement `fetch_official_index_with_async` is pacman-only and reports per-repository failures; callers that relied on the network fallback can keep the deprecated function until a fallback API is added. Migrate: `fetch_official_index_async().await?` → `fetch_official_index_with_async(detect_enabled_repos(), IndexFetchOptions::new()).await?.index`.
- `index::fetch_official_index_for_repos` and `fetch_official_index_for_repos_async`: one unknown repository fails the whole fetch, and packages are sorted by repository name. Migrate: `fetch_official_index_for_repos_async(repos).await?` → `fetch_official_index_with_async(repos, IndexFetchOptions::new()).await?.index` (check `.failures`).
- `index::refresh_installed_cache`, `refresh_installed_cache_async`, `refresh_explicit_cache`, `refresh_explicit_cache_async`: on failure they clear the cache and return `Ok` with an empty set. Migrate: `refresh_installed_cache(Some(&mut c))?` → `try_refresh_installed_cache(Some(&mut c))?` (same for the others).
- `index::get_installed_packages`: returns an empty set on failure. Migrate: `index::get_installed_packages()?` → `index::try_refresh_installed_cache(None)?` or `deps::get_installed_packages()?`.
- `OfficialIndex::find_package_by_name`: use `OfficialIndex::get`. Migration: `index.find_package_by_name(name)` → `index.get(name)`. Difference: `get` returns `None` for a package added to `pkgs` after the last `rebuild_name_index` (call `rebuild_name_index` or build with `OfficialIndex::from_packages`).

### Removed

### Fixed

- Module documentation snippets now use `cargo add arch-toolkit --features <feature>` instead of outdated `0.1.2`/`0.2` version pins.
- `SECURITY.md` lists the supported release line correctly.
- The `pacman -Sl` index tests now exercise a fake pacman instead of asserting tautologies, and no longer use a fixed temp path or reach the network.
- `normalize_feed_date`, `parse_arch_news_rss` and `parse_advisories_atom` no longer panic on dates with multi-byte characters near the end.
- `extract_article_text` no longer panics on non-ASCII characters (for example typographic quotes) between attributes of a link.
- A cache TTL too large for `Instant` (for example `Duration::MAX`) now means "never expires" instead of panicking; disk-cache expiry no longer overflows.
- Retry and backoff delays saturate and are capped instead of overflowing; huge `initial_delay_ms` or `Retry-After` values no longer panic in debug builds or wrap to an immediate retry in release builds.
- Mirror probe paths whose first segment contains `:` are now requested under the mirror base URL.
- `deps::compare_versions` and `deps::version_satisfies` now follow libalpm `vercmp` exactly. Examples of changed answers (vercmp result): `1.0` < `1.0.0`, `1.0rc2` < `1.0rc10`, `1_a` = `1.a`, `1.0-1.1` = `1.0`, `1.a` < `1.1`, `1.5.0` no longer satisfies `=1.5`. Very long numeric segments and epochs no longer overflow.
- Installed-or-provided checks use `pacman -T`, so virtual dependencies are recognized through `provides` and file names such as `true` no longer count as installed. Provided dependencies without a version constraint are now reported as satisfied in sandbox analysis.
- `determine_status` no longer reports `Installed` when a version requirement could not be checked, enforces pkgrel in requirements such as `>=1.2-2`, and no longer reports a provider's version (`pacman -Q rust` printing `rustup ...`) as the dependency's installed version.
- Dependency resolution checks versioned conflicts (`foo<1`) against the installed version instead of treating them as unconditional.
- Dependency resolution reports contradictory requirements from different packages (`bar>=2` and `bar<2`) as a conflict, independent of input order. Requirements that installed packages already satisfy, such as `java-runtime=17` and `java-runtime=27` with two JDKs installed, are not a conflict.
- Dependency graph range merging compares bounds with alpm semantics, so equal spellings (`1.001`, `1.1`) and requirements without pkgrel (`=1.0` with `>1.0-1`) no longer give order-dependent or false incompatibilities.
- Official package details include the epoch in `version` (`2:1.0-1`).
- AUR search and info now return `ArchToolkitError::Parse` with the server's message when the AUR RPC answers with an error envelope (for example `Too many package results.` or `Query arg too small.`) or with a body that has no `results` array. They used to return an empty result, which with caching enabled was also cached. Real empty results are still `Ok` with an empty list.
- PKGBUILD dependency and conflict arrays: comments, quotes, escapes and `)` inside quoted descriptions no longer end a multi-line array early or drop entries, and multi-line `conflicts=` keeps its first line. The text is still never executed.
- `sandbox::analyze_srcinfo` reports only the named split-package output's dependencies for the host architecture, following makepkg: a field set in the output replaces the pkgbase value, and `makedepends`/`checkdepends` always come from pkgbase. `.SRCINFO` files without a matching `pkgname` section give the same result as before.
- `sandbox::analyze_pkgbuild` includes `depends_<arch>`-style arrays for the host architecture.
- `pacman -Si` dependency and conflict parsing no longer drops real packages such as `which`, `at` and `r`; tokens are checked against pacman's package-name rules, and `.so` entries are still skipped. Only a line that starts with `Depends On`/`Conflicts With` is read as that field, so a `Description` mentioning those words no longer is.
- Dependency graph: optional dependencies resolve the package instead of its description; split outputs no longer inherit overridden pkgbase dependencies; other architectures' dependencies are ignored; large `.SRCINFO` files no longer take quadratic time.
- pacman, paru and yay calls no longer hang: local pacman queries are stopped after 10 s, AUR helper calls and the full `pacman -Qi` snapshot after 30 s, and output above 64 MiB is rejected. The process is killed and reaped, and the call reports failure through its existing error or fallback path.
- Reverse-dependency analysis starts at most 8 per-package `pacman -Qi` calls plus one full `pacman -Qi`, instead of one call per visited package.
- `determine_dependency_source` reports installed foreign (AUR/local) packages as `Local` and installed repository packages with their sync repository. It used to guess `core`/`extra` from the package name. Reverse-dependency reports now carry the sync repository and `is_core` instead of `Local` for every package.
- `resolve_graph` no longer fetches metadata for packages beyond `max_nodes`.
- `DependencyResolver::resolve` honors `ResolverConfig::include_optdepends`, `include_makedepends` and `include_checkdepends`.
- `batch_fetch_official_deps` keeps going after a failed batch of 50 names.
- `save_to_disk` replaces the file atomically (temp file + rename in the same directory) when it can create the temp file, writes through symlinks, keeps file permissions, and on a failure in the atomic path leaves the previous file intact. In a read-only directory or for a dangling symlink it keeps 0.3.0's in-place write.
- The archweb API fallback of `fetch_official_index_async` (used when pacman is unavailable) now queries the repository names archweb accepts. It returns an error instead of an empty index when archweb rejects the query, and it caps the response size and page count.
- `search_official` lowercases the query once per search.
- AUR operations now honor `Retry-After` (delay-seconds) on HTTP 429 and 503. The shared archlinux.org backoff is raised on 429 (doubling when no header is sent) and on 503 with `Retry-After`. It is reset only after a successful (2xx) response, and the next request waits out the cooldown, counted from the throttling response. Previously the header was discarded and any response, including the 429 itself, reset the backoff.
- The shared archlinux.org rate limiter now keeps at least 500 ms between request starts. Previously the timestamp was taken before the wait, so every second queued request was sent immediately. The PKGBUILD limiter keeps its 200 ms spacing the same way, also under concurrent calls.
- `pkgbuild()` now uses the client's configured timeout instead of a hard-coded 10 seconds. Clients with the default 30 s timeout wait up to 30 s; call `ArchClientBuilder::timeout(Duration::from_secs(10))` to keep the old limit.
- Health checks read at most 64 KiB of the response body, include the body in the reported latency, and report a body that stalls past the timeout as `Timeout` instead of `Degraded`.
- Disk cache no longer returns one key's data for a different key (for example `search:foo_bar` returning the results of `foo bar`, or `pkgbuild:pkg+name` returning `pkg_name`'s PKGBUILD).
- `invalidate_cache().package(name)` now also removes info entries for the package, including batched entries.
- Concurrent writers of the same disk-cache key no longer share one temporary file, which could publish a corrupt entry.
- A disk-cache hit promoted to memory keeps its remaining lifetime instead of a fresh five minutes.
- Expired disk-cache files and stale temporary files are now deleted every 64 disk writes; previously they accumulated forever. The sweep re-checks and deletes each candidate while holding a per-directory lock file (`<subdir>/.lock`) that disk-cache writes and invalidations also take, so it never removes a fresh entry or undoes an invalidation from another thread or arch-toolkit process. Without lock support the sweep deletes no entries.
- `aur().comments()` now decides pinned status from the page's section headings. A regular comment is no longer marked pinned when a pinned comment links to it, when its id is a prefix of a pinned comment's id, or when "latest comments" appears in comment text; pinned comments whose text mentions "latest comments" stay pinned. Comment headers without an id are pinned only when they sit under "Pinned Comments".
- `aur().comments()` collects comment bodies in one pass over the page instead of one full-document search per comment (was quadratic in the number of comments).
- `news::extract_article_text` no longer rescans the rest of the input for `-->` at every unterminated `<!--`; worst-case input within the 512 KiB limit took about 2 s of CPU.

### Security

- Raised the `lru` requirement to `0.18.2` so dependents no longer resolve the unsound `0.16.x` (RUSTSEC-2026-0253). No API change.
- Refreshed `Cargo.lock`. This clears the rustls, rustls-webpki, h2, url, tokio and quinn advisories for builds from this repository; library consumers resolve their own lockfile.
- Mirrorlist generation and mirror discovery now reject mirror URLs containing control or whitespace characters, a query, a fragment or user credentials. Previously one crafted row could inject `pacman.conf` directives such as `SigLevel = Never` or a new repository section. Accepted URLs are emitted unchanged.
- Package and repository names are now passed to pacman, paru and yay after `--`, and names starting with `-` are never passed to them. Previously a name such as `--help` was parsed as an option, so `is_installed("--help")` and `is_package_installed_or_provided("--help", ..)` returned `true` and `fetch_official_index_for_repos(&["--help"])` returned an empty index.
- `check_mirror_health` rejects probe paths containing backslashes or dot segments (including percent-encoded `%2e%2e`) and checks that every probe URL stays on the mirror's scheme, host, port and base path.
- `sandbox::analyze_pkgbuild_security` now flags command substitution inside double quotes that contain an apostrophe (for example `pkgdesc="it's $(curl …)"`), which was hidden before.

## [0.3.0] - 2026-08-08

### Added

- Official repository index discovery, persistence, repo-aware fetching, and ranked optional fuzzy search.
- Shell-safe install/update/remove command planning, mixed official/AUR install plans, doas-first privilege detection, and AUR-helper fallback bodies.
- Arch news and security-advisory feed parsing/fetching.
- PKGBUILD and `.SRCINFO` sandbox dependency preflight analysis.
- Bounded, deterministic dependency graph resolution with injected metadata, cycle diagnostics, constraint intersection, provider provenance, split-package handling, and stable tree rendering.
- Deterministic feature-matrix, complexity, missing-tool, and compatibility quality gates.
- Exact no-default-feature Pacsea compatibility projection for `aur,deps,index,install,news,sandbox`, including optional-dependency isolation checks.
- One private streamed HTTP response reader shared by AUR info, comments, PKGBUILD, and `.SRCINFO` retrieval.

### Changed

- Selected the next minor version, `0.3.0`, because post-v0.2.0 work adds multiple public feature-gated modules while preserving existing entry points.
- Package version comparison now handles epochs and follows libalpm by comparing numeric pkgrel only when both operands declare one.
- Existing Arch news and advisory fetch functions now reject responses above 512 KiB with `InputTooLong`; AUR search responses are bounded to 4 MiB without imposing a result-count cap.
- AUR info, comments, PKGBUILD, and `.SRCINFO` responses now enforce strict streamed 10 MiB byte ceilings and reject invalid UTF-8 before parsing.
- Malformed AUR info JSON now returns a contextual `Parse` error instead of an `InfoFailed` transport error; `.SRCINFO` mid-body transport failures likewise return contextual `Parse` errors naming the package.
- Generated install/remove argv and AUR install fallback bodies now place `--` before package operands.
- The missing-AUR-helper fallback now writes the existing message to stderr and exits with status 127 instead of appearing successful.
- Release preview now performs local verification without committing, tagging, pushing, creating releases, or publishing.
- Internal pacman and helper parsing remains locale-independent through `LC_ALL=C`/`LANG=C`; no unused localized-label API was added.

### Fixed

- AUR info names are percent-encoded correctly.
- Environment- and PATH-mutating tests are serialized and restore process state.
- The previous complexity script no longer reports success after analyzing zero functions.
- Documentation and automation now consistently use `v<version>` tags.
- Install command builders reject package names whose first byte is not a lowercase ASCII letter or digit, preventing leading-option and hidden-name confusion while preserving valid internal punctuation.

### Compatibility and intentional differences

- Command planners never execute commands or implicitly combine `pacman -Sy && pacman -S`; callers own terminals, passwords/PAM, dry-run presentation, and execution.
- News caching is feature-neutral rather than coupled to AUR cache internals.
- AUR search does not claim unsupported server-side pagination, a fixed 200-result cap, streaming, or WebSocket support.
- Live network/system tests remain ignored diagnostics; deterministic fixtures are release gates.

## [0.2.0] - 2025-12-24

# Release v0.2.0 - Complete Dependency Management

**Release Date**: 2025-12-24

## 🚀 What's New

This release completes the dependency management module with full resolution, querying, version comparison, and reverse dependency analysis capabilities. The `deps` feature is now production-ready for comprehensive Arch Linux package dependency management.

### ✨ New Features

**Dependency Resolution**
- Resolve dependencies for official, AUR, and local packages
- Configurable resolution (include optional, make, check dependencies)
- Batch dependency fetching for efficient queries
- Conflict detection and status determination
- Support for PKGBUILD cache callbacks

**Reverse Dependency Analysis**
- Find all packages that depend on packages being removed
- Distinguish direct vs transitive dependents
- Generate conflict status with detailed reasons
- Helper functions for quick dependency checks

**Version Comparison**
- Pacman-compatible version comparison algorithm
- Version requirement satisfaction checking
- Major version bump detection
- Extract major version components

**Package Querying**
- Query installed packages
- Query upgradable packages
- Get installed and available package versions
- Check if packages are installed or provided
- Graceful degradation when pacman is unavailable

**Source Determination**
- Determine package source (official, AUR, local)
- Identify core repository packages
- Detect critical system packages

### 📚 Examples

Seven comprehensive example files demonstrate all new functionality:
- `examples/deps_example.rs` - Complete dependency module overview
- `examples/parse_example.rs` - Dependency specification parsing
- `examples/query_example.rs` - Package querying examples
- `examples/resolve_example.rs` - Dependency resolution examples
- `examples/reverse_example.rs` - Reverse dependency analysis examples
- `examples/source_example.rs` - Source determination examples
- `examples/version_example.rs` - Version comparison examples

## Quick Start

### Dependency Resolution

```rust
use arch_toolkit::deps::DependencyResolver;
use arch_toolkit::{PackageRef, PackageSource};

let resolver = DependencyResolver::new();
let packages = vec![
    PackageRef {
        name: "firefox".into(),
        version: "121.0".into(),
        source: PackageSource::Official {
            repo: "extra".into(),
            arch: "x86_64".into(),
        },
    },
];

let result = resolver.resolve(&packages)?;
println!("Found {} dependencies", result.dependencies.len());
```

### Reverse Dependency Analysis

```rust
use arch_toolkit::deps::ReverseDependencyAnalyzer;

let analyzer = ReverseDependencyAnalyzer::new();
let packages = vec![
    PackageRef {
        name: "wget".into(),
        version: "1.21.4".into(),
        source: PackageSource::Official {
            repo: "core".into(),
            arch: "x86_64".into(),
        },
    },
];

let report = analyzer.analyze(&packages)?;
println!("{} packages would be affected", report.dependents.len());
```

### Version Comparison

```rust
use arch_toolkit::deps::{compare_versions, version_satisfies};
use std::cmp::Ordering;

assert_eq!(compare_versions("1.2.3", "1.2.4"), Ordering::Less);
assert!(version_satisfies("2.0", ">=1.5"));
```

### Package Querying

```rust
use arch_toolkit::deps::{
    get_installed_packages, get_upgradable_packages,
    get_installed_version, get_available_version,
};

let installed = get_installed_packages()?;
println!("Found {} installed packages", installed.len());

if let Ok(version) = get_installed_version("pacman") {
    println!("Installed version: {}", version);
}
```

### Source Determination

```rust
use arch_toolkit::deps::{determine_dependency_source, is_system_package};

let installed = get_installed_packages()?;
let (source, is_core) = determine_dependency_source("bash", &installed);
println!("Source: {:?}, Is core: {}", source, is_core);

if is_system_package("bash") {
    println!("Critical system package");
}
```

## Installation

```bash
cargo add arch-toolkit@0.2.0 --features deps
```

Or update your `Cargo.toml`:

```toml
[dependencies]
arch-toolkit = { version = "0.2.0", features = ["deps"] }
```

For AUR integration:

```toml
[dependencies]
arch-toolkit = { version = "0.2.0", features = ["deps", "aur"] }
```

## Migration from v0.1.2

No breaking changes! This is a backward-compatible release. All existing code will continue to work.

**New capabilities:**
- Use `DependencyResolver` to resolve dependencies for packages
- Use `ReverseDependencyAnalyzer` to analyze reverse dependencies
- Use version comparison functions for package version checks
- Query installed and upgradable packages
- Determine package sources and system package status
- Check out the comprehensive example files for usage patterns

## Documentation

- [Full API Documentation](https://docs.rs/arch-toolkit/0.2.0)
- [GitHub Repository](https://github.com/Firstp1ck/arch-toolkit)
- [Examples](https://github.com/Firstp1ck/arch-toolkit/tree/main/examples)

## Feedback

Found a bug or have a feature request? Open an issue on [GitHub](https://github.com/Firstp1ck/arch-toolkit/issues)!

---

**Full Changelog**: See [CHANGELOG.md](../CHANGELOG.md) for detailed technical changes.


---

## [0.1.2] - 2025-12-22

# Release v0.1.2 - Dependency Parsing

**Release Date**: 2025-12-22

## 🚀 What's New

This release introduces comprehensive dependency parsing capabilities, allowing you to extract and analyze dependencies from PKGBUILD files, .SRCINFO files, and pacman output.

### ✨ New Features

**Dependency Parsing Module (`deps` feature)**
- Parse dependencies from PKGBUILD files
  - Supports single-line and multi-line bash array syntax
  - Handles append syntax (`depends+=`) in PKGBUILD functions
  - Extracts `depends`, `makedepends`, `checkdepends`, and `optdepends`
  - Automatic filtering of virtual packages (.so files)
  - Automatic deduplication of dependencies
- Parse dependencies from .SRCINFO files
  - Extract structured data from .SRCINFO content
  - Handle architecture-specific dependencies
  - Support for split packages
  - Fetch .SRCINFO from AUR (requires `aur` feature)
- Parse dependency specifications
  - Parse dependency specs with version constraints (e.g., `package>=1.2.3`)
  - Parse pacman `-Si` output for dependencies and conflicts
  - Handle multi-line dependencies and deduplication

**Dependency Types**
- Comprehensive type system for dependency management
- Support for dependency status, sources, and specifications
- Ready for future dependency resolution features

### 📚 Examples

Two new example files demonstrate the parsing capabilities:
- `examples/pkgbuild_example.rs` - 16 usage examples for PKGBUILD parsing
- `examples/srcinfo_example.rs` - Comprehensive .SRCINFO parsing examples

## Quick Start

### Parsing PKGBUILD Files

```rust
use arch_toolkit::deps::parse_pkgbuild_deps;

let pkgbuild = r"
depends=('glibc' 'python>=3.10')
makedepends=('make' 'gcc')
";

let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps(pkgbuild);
println!("Runtime dependencies: {:?}", depends);
```

### Parsing .SRCINFO Files

```rust
use arch_toolkit::deps::{parse_srcinfo, parse_srcinfo_deps};

let srcinfo = r"
pkgbase = example-package
depends = glibc
depends = python>=3.10
makedepends = make
";

// Parse full .SRCINFO into structured data
let data = parse_srcinfo(srcinfo)?;

// Or just extract dependencies
let (depends, makedepends, checkdepends, optdepends) = parse_srcinfo_deps(srcinfo);
```

### Fetching .SRCINFO from AUR

```rust
use arch_toolkit::deps::fetch_srcinfo;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let srcinfo = fetch_srcinfo("yay").await?;
    let data = parse_srcinfo(&srcinfo)?;
    println!("Package: {}", data.pkgbase);
    Ok(())
}
```

### Parsing Dependency Specifications

```rust
use arch_toolkit::deps::parse_dep_spec;

let spec = "python>=3.10";
let dep = parse_dep_spec(spec)?;
println!("Package: {}, Version: {:?}", dep.name, dep.version);
```

## Installation

```bash
cargo add arch-toolkit@0.1.2 --features deps
```

Or update your `Cargo.toml`:

```toml
[dependencies]
arch-toolkit = { version = "0.1.2", features = ["deps"] }
```

For AUR integration (fetching .SRCINFO):

```toml
[dependencies]
arch-toolkit = { version = "0.1.2", features = ["deps", "aur"] }
```

## Migration from v0.1.1

No breaking changes! This is a backward-compatible release. All existing code will continue to work.

**New capabilities:**
- Enable the `deps` feature to access dependency parsing functions
- Use `parse_pkgbuild_deps()` to extract dependencies from PKGBUILD files
- Use `parse_srcinfo()` or `fetch_srcinfo()` for .SRCINFO parsing
- Check out the example files for comprehensive usage patterns

## Documentation

- [Full API Documentation](https://docs.rs/arch-toolkit/0.1.2)
- [GitHub Repository](https://github.com/Firstp1ck/arch-toolkit)
- [Examples](https://github.com/Firstp1ck/arch-toolkit/tree/main/examples)

## Feedback

Found a bug or have a feature request? Open an issue on [GitHub](https://github.com/Firstp1ck/arch-toolkit/issues)!

---

## [0.1.1] - 2025-12-22

# Release v0.1.1 - Developer Experience & Robustness

**Release Date**: 2025-12-21

## 🚀 What's New

This release focuses on improving developer experience, adding configuration flexibility, and enhancing robustness with input validation and health checks.

### ✨ New Features

**Environment Variable Configuration**
- Configure the client entirely via environment variables
- Support for `ARCH_TOOLKIT_*` variables:
  - `ARCH_TOOLKIT_TIMEOUT` - Request timeout
  - `ARCH_TOOLKIT_USER_AGENT` - Custom user agent
  - `ARCH_TOOLKIT_MAX_RETRIES` - Maximum retry attempts
  - `ARCH_TOOLKIT_RETRY_ENABLED` - Enable/disable retries
  - `ARCH_TOOLKIT_VALIDATION_STRICT` - Strict validation mode
  - `ARCH_TOOLKIT_CACHE_SIZE` - Cache size configuration
- Perfect for CI/CD and Docker environments
- Use `ArchClientBuilder::from_env()` for pure environment-based configuration
- Use `ArchClientBuilder::with_env()` to merge env vars into existing builder

**Health Check Functionality**
- Check AUR service status and latency
- `client.health_check()` - Quick health check
- `client.health_status()` - Detailed health status with latency
- Automatic status classification:
  - `Healthy` - Service responding quickly (< 2s)
  - `Degraded` - Service responding slowly (≥ 2s)
  - `Unreachable` - Service not responding
  - `Timeout` - Request timed out
- Configurable health check timeout

**Input Validation**
- Automatic validation of package names and search queries
- Validates against Arch Linux packaging standards
- Configurable validation behavior:
  - Strict mode: Returns errors for empty/invalid inputs
  - Lenient mode: Returns empty results for invalid inputs
- New error types:
  - `EmptyInput` - Empty input provided
  - `InvalidPackageName` - Invalid package name format
  - `InvalidSearchQuery` - Invalid search query
  - `InputTooLong` - Input exceeds maximum length

**Prelude Module**
- Convenient single-import module: `use arch_toolkit::prelude::*;`
- Re-exports all commonly used types and functions
- Cleaner imports for common use cases

**Rich Error Context**
- Enhanced error messages with more context
- Better error classification and reporting
- Improved debugging experience

**Trait-Based Design**
- `AurApi` trait for better testability
- Easier to mock and test AUR operations
- More flexible architecture

### 🔧 Improvements

- Better error messages with more context
- Improved testability with trait-based design
- Enhanced robustness with input validation
- MIT License added to project
- Various dev usability improvements

## Quick Start

### Using Environment Variables

```bash
export ARCH_TOOLKIT_TIMEOUT=60
export ARCH_TOOLKIT_USER_AGENT="my-app/1.0"
export ARCH_TOOLKIT_MAX_RETRIES=3
```

```rust
use arch_toolkit::ArchClient;

// Create client from environment variables
let client = ArchClient::builder()
    .from_env()
    .build()?;
```

### Health Checks

```rust
use arch_toolkit::ArchClient;

let client = ArchClient::new()?;

// Quick health check
let is_healthy = client.health_check().await?;
println!("AUR is healthy: {}", is_healthy);

// Detailed health status
let status = client.health_status().await?;
println!("Status: {:?}, Latency: {:?}", status.status, status.latency);
```

### Input Validation

```rust
use arch_toolkit::ArchClient;
use arch_toolkit::validation::ValidationConfig;

// Strict validation (default)
let client = ArchClient::new()?;
// Empty search will return an error
let result = client.aur().search("").await; // Returns Err(EmptyInput)

// Lenient validation
let config = ValidationConfig {
    strict_empty: false,
    ..Default::default()
};
let client = ArchClient::builder()
    .validation_config(config)
    .build()?;
// Empty search will return empty results
let result = client.aur().search("").await?; // Returns Ok(vec![])
```

### Using Prelude

```rust
use arch_toolkit::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    let client = ArchClient::new()?;
    let packages = client.aur().search("yay").await?;
    Ok(())
}
```

## Migration from v0.1.0

No breaking changes! This is a backward-compatible release. All existing code will continue to work.

**Optional upgrades:**
- Consider using `prelude::*` for cleaner imports
- Add health checks to monitor AUR service status
- Use environment variables for configuration in CI/CD environments
- Enable input validation for better error handling

## Installation

```bash
cargo add arch-toolkit@0.1.1 --features aur
```

Or update your `Cargo.toml`:

```toml
[dependencies]
arch-toolkit = { version = "0.1.1", features = ["aur"] }
```

## Documentation

- [Full API Documentation](https://docs.rs/arch-toolkit/0.1.1)
- [GitHub Repository](https://github.com/Firstp1ck/arch-toolkit)
- [Examples](https://github.com/Firstp1ck/arch-toolkit/tree/main/examples)

## Feedback

Found a bug or have a feature request? Open an issue on [GitHub](https://github.com/Firstp1ck/arch-toolkit/issues)!

---

## [0.1.0] - 2025-12-21

### Added

#### AUR Module (`feature = "aur"`)
- **AUR Search**: Search for packages in the Arch User Repository by name
  - Uses AUR RPC v5 search endpoint
  - Returns up to 200 results
  - Includes popularity, out-of-date status, and maintainer information
- **AUR Package Info**: Fetch detailed information for one or more AUR packages
  - Batch query support (fetch multiple packages in a single request)
  - Comprehensive package details including dependencies, licenses, groups, provides, conflicts, replaces
  - Timestamps for first submission and last modification
  - Vote counts and popularity scores
- **AUR Comments**: Scrape and parse comments from AUR package pages
  - HTML parsing with `scraper` crate
  - Date parsing and timezone conversion
  - Pinned comment detection
  - Markdown-like formatting for comment content
  - Sorted by date (latest first)
- **PKGBUILD Fetching**: Retrieve PKGBUILD content for AUR packages
  - Fetches from AUR cgit repository
  - Dual-level rate limiting (200ms minimum interval + exponential backoff)
  - 10-second timeout
- **Optional Caching Layer**: In-memory and disk caching for AUR operations
  - In-memory LRU cache with configurable TTL per operation
  - Optional disk cache with JSON serialization for persistence
  - Per-operation cache enable/disable flags (search, info, comments, pkgbuild)
  - Configurable TTLs for each operation type
  - Cache promotion from disk to memory on hit
  - Thread-safe implementation with Arc and Mutex
  - Standardized cache key generation functions for consistent key formatting
  - Generic `Cache<K, V>` trait for extensible cache implementations

#### Core Infrastructure
- **Unified Error Type**: `ArchToolkitError` enum with comprehensive error variants
  - Network errors (HTTP/network failures)
  - JSON parsing errors
  - Custom parsing errors
  - Rate limiting errors with retry-after information
  - Not found errors
  - Invalid input errors
  - Cache errors (serialization, I/O, expiration)
- **HTTP Client with Rate Limiting**: Shared client with built-in rate limiting
  - Exponential backoff for archlinux.org requests (500ms base, max 60s)
  - Semaphore-based request serialization
  - Random jitter to prevent thundering herd
  - Automatic backoff reset on successful requests
- **Client Builder Pattern**: `ArchClientBuilder` for flexible client configuration
  - Custom timeout configuration
  - User agent customization
  - Retry policy configuration with exponential backoff
  - Cache configuration support
- **Retry Policy**: Configurable retry behavior for transient network failures
  - Exponential backoff with configurable initial and max delays
  - Random jitter to prevent thundering herd
  - Per-operation retry enable/disable flags (search, info, comments, pkgbuild)
  - Automatic retry-after header handling
  - Error classification (timeouts, 5xx, 429 are retryable)
- **Cache Invalidation API**: `CacheInvalidator` builder for manual cache management
  - Invalidate specific search queries
  - Invalidate info cache for specific packages
  - Invalidate comments cache for specific packages
  - Invalidate pkgbuild cache for specific packages
  - Invalidate all caches for a package
  - Clear all caches
- **AUR Operations Wrapper**: `Aur` struct providing fluent API for AUR operations
  - Method chaining: `client.aur().search()`, `client.aur().info()`, etc.
  - Automatic rate limiting and retry handling
  - Integrated caching when configured
- **Type System**: Comprehensive data types for AUR operations
  - `AurPackage`: Minimal package info for search results
  - `AurPackageDetails`: Full package details with all metadata
  - `AurComment`: Comment structure with author, date, content, pinned status
- **Utility Functions**: JSON parsing and URL encoding helpers
  - `percent_encode()`: RFC 3986-compliant URL encoding
  - `s()`, `ss()`, `arrs()`, `u64_of()`: JSON extraction helpers
  - `is_retryable_error()`: Classify network errors as retryable or not
  - `extract_retry_after()`: Extract Retry-After header from HTTP responses
  - `cache_key_*()`: Standardized cache key generation for all operation types

#### Documentation
- Comprehensive rustdoc comments for all public APIs
  - What/Inputs/Output/Details format
  - Usage examples in documentation
  - Error documentation with `# Errors` sections
- Crate-level documentation with examples for all AUR operations
- README with usage examples
- Example programs demonstrating AUR operations (`examples/aur_example.rs`)
- Example program demonstrating caching layer (`examples/with_caching.rs`)

#### Testing
- Unit tests for search and info parsing
- Test coverage for JSON parsing edge cases
- Unit tests for cache implementations (memory and disk)
- Integration tests for caching layer (`tests/cache_integration.rs`)
- Test coverage for cache TTL expiration and LRU eviction
- Thread safety tests for concurrent cache access

#### Development Infrastructure
- GitHub Pull Request template for standardized PRs
- GitHub issue templates for bug reports and feature requests
- GitHub Actions workflows for CI/CD
  - Rust build and test workflow
  - Documentation deployment workflow
  - Release automation workflow
  - CodeQL security analysis workflow
- Cursor IDE commands for development workflow

### Technical Details
- **Async-first design**: All I/O operations use `tokio` async/await
- **Feature flags**: Modular design with `aur` and `cache-disk` feature flags
- **Zero dependencies by default**: Minimal core dependencies (serde, thiserror, tracing)
- **Optional dependencies**: HTTP client, HTML parsing, date handling only when `aur` feature is enabled
- **Caching dependencies**: LRU cache and directory utilities only when caching is used
- **Strict code quality**: Clippy pedantic and nursery rules enabled
- **Complexity thresholds**: Cyclomatic and data flow complexity < 25
- **Cache design**: Generic `Cache<K, V>` trait for extensibility

[Unreleased]: https://github.com/Firstp1ck/arch-toolkit/compare/v0.4.0...HEAD
[0.4.0]: https://github.com/Firstp1ck/arch-toolkit/releases/tag/v0.4.0
[0.3.0]: https://github.com/Firstp1ck/arch-toolkit/releases/tag/v0.3.0
[0.2.0]: https://github.com/Firstp1ck/arch-toolkit/releases/tag/v0.2.0
[0.1.0]: https://github.com/Firstp1ck/arch-toolkit/releases/tag/v0.1.0
