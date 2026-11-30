# Wave 0: make verification trustworthy

Base: `main` at `0f3a06f` (source identical to tag `v0.3.0`; `git diff v0.3.0..HEAD -- src Cargo.toml` is empty). Branch `wave00/verification-foundation`, merged into `release/0.4.0`.

## 1. Goal

Every CI run of the `Rust` workflow has failed since 2026-11-03. The `quality` job uses whatever clippy is current on stable, the crate denies `pedantic` and `nursery`, and clippy 1.100 added `assert_is_empty`. Clippy fails first, so the test steps after it never run. No CI job has run the `--all-features` tests since August, and nothing in CI or `dev/scripts/release.fish` checks semver compatibility, RustSec advisories or rustdoc warnings. The ten waves after this one rely on those gates: they make deprecations and behavior fixes that the "no public API break" rule has to catch. This wave pins the lint toolchain, fixes the current lint errors without changing behavior, splits tests away from linting, and adds semver, audit and rustdoc gates. It also raises `lru` off its unsound version, gives the CHANGELOG a real `[0.3.0]` section plus an `[Unreleased]` skeleton for 0.4.0, fixes version drift in the docs, and adds a shared hermetic fake-tool test helper. Waves 1 to 5 build on that helper.

## 2. Scope

| ID | Summary |
| --- | --- |
| SON-V-01 | CI is red: unpinned stable clippy with `pedantic`/`nursery` denied, and the tests are skipped because they run after clippy. Pin the toolchain, fix the 50 current errors, split the jobs. |
| SON-05 | No semver-checks, audit or rustdoc `-D warnings` gate in CI or `release.fish`. Add all three, plus an MSRV gate in `release.fish`. |
| SON-06 | `lru = "0.16"` holds consumers on an unsound version (RUSTSEC-2026-0253). Raise it to `0.18.2` and refresh the lock (fixes 7 compiled-crate advisories in our lock). |
| SON-15 | `CHANGELOG.md` has no `[0.3.0]` heading, `SECURITY.md` lists `0.2.x` as supported, and module docs pin `version = "0.2"`/`"0.1.2"`. The maintainer authorized these `*.md` edits for this wave. |
| SON-16 | The `-Sl` parser tests are tautologies (`x \|\| !x`), use a fixed temp path, and can reach the network. Replace them with fake-pacman tests and add the shared helper. |

**Non-goals**
- No fix for SON-02, SON-03 or SON-08 (`-Sl` all-or-nothing, repo order, missing `--`). This wave only pins the current behavior of the existing functions. Waves 1 and 3 change it.
- No replacement for `chrono`. That is wave 10 (D8); here it only gets a temporary audit allow-list entry.
- No migration of PATH guards outside `tests/index_integration.rs` (`tests/compatibility_contract.rs` keeps its own guard in its own binary). Later waves migrate a file when they add fake-tool tests to it.
- No `-Z minimal-versions` leg (nightly only; verify note on SON-05).
- No README, wiki or CONTRIBUTING edits. README still says `0.3`; the release step bumps it.
- No `cargo deny` and no Dependabot config.

## 3. Decisions applied

- **D6:** this wave adds no deprecations. The CHANGELOG skeleton it creates is where every later wave records its `since = "0.4.0"` entries.
- **D8:** `chrono` is replaced in wave 10. The audit gate allow-lists `RUSTSEC-2026-0441` (`pin-utils`, unmaintained, pulled in by `futures-util`, no fixed version) permanently, with the reason written beside it. It allow-lists `RUSTSEC-2026-0543` (`chrono`, unmaintained) only until wave 10, and the comment says so.
- **Lint toolchain (settled here):** use `rust-toolchain.toml` with `channel = "1.100.0"`, not a version written into the CI job. Then local `cargo clippy` (which `AGENTS.md` requires), `release.fish` and every CI job run the same clippy from one source of truth. MSRV checks select their toolchain explicitly with `cargo +<msrv>`, which takes precedence over the file. Bump the pin on purpose in its own PR, together with the lint fixes the new clippy needs.
- **Lint fixes (settled here):** fix the `assert_is_empty` sites. Do not allow the lint in `Cargo.toml`, because the fixed asserts show the offending value when they fail.
- **Semver release type (settled here):** always pass `--release-type minor`. The version bump from 0.3 to 0.4 would otherwise let cargo-semver-checks accept breaking changes, and D6 requires 0.4.0 to be non-breaking. A future breaking release changes this flag on purpose.
- **Rustdoc deprecation guard (settled here):** add `#![doc(test(attr(deny(deprecated))))]` to `src/lib.rs`. Doctests do not warn on deprecated items, even with `RUSTDOCFLAGS=-D warnings` (verify note 2 on SON-05). With the attribute, a doctest that calls a deprecated item fails. I checked this on a probe crate with rustc 1.100.0: the doctest failed with `error: use of deprecated function`.
- **Snippets (settled here):** replace the versioned `toml` snippets in module docs with version-free `cargo add` lines (verify note on SON-15), so they cannot drift again.
- **SECURITY.md (settled here):** set `0.4.x` as supported. This wave only lands on `main` when 0.4.0 ships.
- `OPEN-1`, audit schedule. Should the audit also run on a weekly schedule so new advisories show up without a push? **Default: no schedule.** The `audit` job runs on push and PR like the rest of `rust.yml`. The maintainer can add `schedule:` later.
- `OPEN-2`, tool versions. The exact `cargo-semver-checks` and `cargo-audit` versions are not known offline. **Default:** the implementer runs `cargo install --locked cargo-semver-checks`, uses the version it installs, and pins that same version in CI with `tool: cargo-semver-checks@<that version>`. For `cargo-audit`, pin the version installed on the host (`cargo audit --version`). If that version cannot read the current advisory DB, upgrade it locally the same way.

## 4. Public API changes

None. Two crate-internal additions:
- `src/test_support.rs`, compiled only under `cfg(all(test, unix))` as `pub(crate) mod test_support`. It is not part of the published API surface.
- `#![doc(test(attr(deny(deprecated))))]` on the crate root. It affects doctests only.

`cargo semver-checks` must report no changes against 0.3.0.

## 5. Behavior changes without compiler signal

| Change | Who sees it | CHANGELOG |
| --- | --- | --- |
| `lru` requirement `0.16` → `0.18.2`. The cache keeps its LRU semantics (13 cache tests passed on the upgraded copy). | Downstream resolvers: Pacsea's lock drops its duplicate `lru 0.16.4` and keeps `0.18.x`. | Security |
| Refreshed `Cargo.lock` (rustls 0.23.46, rustls-webpki 0.103.17, h2 0.4.21, url 2.5.9, tokio 1.54.1, and others). | Only builds from this repo (tests, examples, `cargo install`). Library consumers resolve their own lock. | Security |
| Module docs show `cargo add arch-toolkit --features <f>` instead of a versioned `toml` snippet. | docs.rs readers | Fixed |
| `SECURITY.md` lists `0.4.x` as supported | Security reporters | Fixed |

## 6. Implementation steps

Run every cargo command through `t3-build`, one heavy Rust job at a time, for example `flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo ...`. Do not raise `CARGO_BUILD_JOBS`.

### Step 1: pin the lint toolchain (SON-V-01)

Create `rust-toolchain.toml` at the repo root:

```toml
# Lint toolchain for clippy, rustfmt, rustdoc and tests, used locally and in CI.
# The crate denies clippy `pedantic` and `nursery`, so every new stable can add
# failing lints without a code change (CI was red from 2026-11-03 for that reason).
# Bump this deliberately in its own PR together with the lint fixes it needs.
# MSRV checks use `cargo +<rust-version>` and are not affected by this file.
[toolchain]
channel = "1.100.0"
components = ["rustfmt", "clippy"]
profile = "minimal"
```

`rustdoc` ships in the `rustc` component, so `minimal` is enough. The file is not in `Cargo.toml` `include`, so it is not published. Leave `include` unchanged.

### Step 2: fix the current clippy errors (SON-V-01)

I re-checked this on the current tree with clippy 1.100.0 and `--keep-going`. The log is at `/mnt/SSD_NVME_4TB/Development/Scratch/atk-plan-wave0/clippy-1100-b.log`. There are **50 errors in three lints, and nothing else.** With these three lints allowed, `cargo clippy --all-targets --all-features -- -D warnings` exits 0. The finder's count of "41 + 2" missed the integration-test targets, which never compiled because the lib failed.

**2a. `clippy::needless_bool` at `src/deps/pkgbuild.rs:518` (lib).** Replace the tail

```rust
    let has_valid_chars = dep
        .chars()
        .any(|c| c.is_alphanumeric() || c == '-' || c == '_');
    if !has_valid_chars {
        return false;
    }

    true
```

with the expression itself, keeping the comment above it:

```rust
    dep.chars()
        .any(|c| c.is_alphanumeric() || c == '-' || c == '_')
```

The result is identical for every input.

**2b. `clippy::branches_sharing_code` at `src/deps/resolve.rs:747` (`fetch_package_conflicts`, lib).** Both match arms end with `Vec::new()`. Remove the trailing `Vec::new()` from the `PackageSource::Official { .. }` arm and from the `PackageSource::Aur` arm (after the `#[cfg(feature = "aur")]` debug block). End the function with `Vec::new()` after the `match`, so the `match` becomes a statement. Every early `return` stays as it is. This is behavior-neutral. Keep the edit this small: waves 1 and 5 rewrite these `Command` calls.

**2c. `clippy::assert_is_empty` (pedantic, new in 1.100): 48 sites, 47 after Step 6 deletes `src/index/fetch.rs:621`.** I probed the lint on rustc 1.100.0: it fires only on a bare `assert!(x.is_empty())` or `assert!(!x.is_empty())` *without* a message. Apply these rules mechanically:
- `String`/`&str` place expression: `assert!(s.is_empty())` → `assert_eq!(s, "")`, and `assert!(!s.is_empty())` → `assert_ne!(s, "")`.
- Collection variable: `assert!(v.is_empty(), "<what> should be empty, got {v:?}")` (inlined, because `clippy::uninlined_format_args` is denied under pedantic), and `assert!(!v.is_empty(), "<what> should not be empty")`.
- Collection field expression (cannot be inlined): keep an explicit debug argument, e.g. `assert!(index.pkgs.is_empty(), "packages should be empty, got {:?}", index.pkgs)`, and `assert!(!index.pkgs.is_empty(), "packages should not be empty")`.
- Reviewer check (W00-R1-1): these spellings applied to the 48 sites plus 2a/2b give a clean all-target/all-feature clippy without allowing any of the three lints (`/mnt/SSD_NVME_4TB/Development/Scratch/atk-review-wave0/corrected-fixes-clippy.log`).
- Call expression (do not evaluate twice): add a message only, e.g. `assert!(parse_advisories_atom("", 10, None).is_empty(), "empty feed must yield no advisories")`.

Do not use clippy's suggested `[] as [T; 0]` form.

| File:line | Kind |
| --- | --- |
| `src/deps/parse.rs:324`, `src/types/dependency.rs:844` | string (`version_req`) |
| `src/deps/query.rs:626,636` | string not empty (`version`) |
| `src/deps/parse.rs:443,450,466,519,526,533`, `src/deps/pkgbuild.rs:869`, `src/deps/srcinfo.rs:653,786-792` | collection |
| `src/deps/reverse.rs:882,883,886` | call (`split_ws_or_none`) |
| `src/index/persist.rs:377`, `src/index/query.rs:307`, `src/index/refresh.rs:153` | collection |
| `src/install/batch.rs:261,424,425,426` | collection |
| `src/news/advisories.rs:481` | collection; `586,587` call |
| `src/news/arch.rs:388,389` | call |
| `src/sandbox/analyze.rs:402` | call (`missing_packages()`); `420` collection |
| `src/sandbox/security.rs:423`, `src/types/sandbox.rs:311` | collection / call |
| `tests/cache_integration.rs:230`, `tests/news_integration.rs:217,238` | collection not empty |
| `tests/news_integration.rs:239`, `tests/deps_integration.rs:630,635,648` | string not empty |
| `tests/compatibility_contract.rs:171`, `tests/deps_integration.rs:304` | call / collection |
| `src/index/fetch.rs:621` | deleted in Step 6 |

Check: `cargo clippy --all-targets --all-features -- -D warnings` exits 0 on the pinned toolchain.

### Step 3: split CI (SON-V-01) and add gates (SON-05)

Replace `.github/workflows/rust.yml` with the following. Triggers and permissions stay as they are. Nothing uses `needs:`, so tests run even when lints fail. No ruleset requires the old `quality` job name (checked with `gh api .../rulesets/11298635`: there are no required status checks).

```yaml
name: Rust

on:
  push:
  pull_request:

permissions:
  contents: read

env:
  CARGO_TERM_COLOR: always

jobs:
  lint:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Install pinned toolchain (rust-toolchain.toml)
        run: |
          rustup toolchain install
          rustup show active-toolchain
          cargo clippy --version
      - uses: Swatinem/rust-cache@v2
      - name: Format
        run: cargo fmt --all -- --check
      - name: Clippy
        run: cargo clippy --all-targets --all-features -- -D warnings
      - name: Rustdoc
        env:
          RUSTDOCFLAGS: -D warnings
        run: cargo doc --all-features --no-deps
      - name: Complexity analyzer contract
        run: bash dev/scripts/complexity_selftest.sh
      - name: Complexity threshold
        run: bash dev/scripts/complexity_report.sh --quiet

  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Install pinned toolchain (rust-toolchain.toml)
        run: rustup toolchain install
      - uses: Swatinem/rust-cache@v2
      - name: Check default features
        run: cargo check
      - name: Test default features
        run: cargo test -- --test-threads=1
      - name: Test all features serially
        run: cargo test --all-features -- --test-threads=1
      - name: Test all features in parallel
        run: cargo test --all-features

  feature-matrix:
    # unchanged matrix and steps, except replace `dtolnay/rust-toolchain@stable` with:
    #   - name: Install pinned toolchain (rust-toolchain.toml)
    #     run: rustup toolchain install
    # (keep the step before Swatinem/rust-cache)

  msrv:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Install MSRV toolchain from Cargo.toml rust-version
        id: msrv
        run: |
          msrv="$(sed -n 's/^rust-version = "\(.*\)"$/\1/p' Cargo.toml)"
          test -n "$msrv"
          rustup toolchain install "$msrv" --profile minimal
          echo "version=$msrv" >> "$GITHUB_OUTPUT"
      - uses: Swatinem/rust-cache@v2
      - name: MSRV all features
        run: cargo +${{ steps.msrv.outputs.version }} check --locked --all-features
      - name: MSRV default features
        run: cargo +${{ steps.msrv.outputs.version }} check --locked
      - name: MSRV Pacsea projection
        run: cargo +${{ steps.msrv.outputs.version }} check --locked --no-default-features --features aur,deps,index,install,news,sandbox

  semver:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Install pinned toolchain (rust-toolchain.toml)
        run: rustup toolchain install
      - uses: Swatinem/rust-cache@v2
      - uses: taiki-e/install-action@v2
        with:
          tool: cargo-semver-checks@<VERSION from OPEN-2>
      # --release-type minor: 0.4.0 must be non-breaking against the published 0.3.0 (D6),
      # although a 0.3 -> 0.4 bump would otherwise permit breaking changes.
      - name: Semver (default features)
        run: cargo semver-checks check-release --release-type minor --default-features
      - name: Semver (all features)
        run: cargo semver-checks check-release --release-type minor --all-features
      - name: Semver (Pacsea projection)
        run: cargo semver-checks check-release --release-type minor --only-explicit-features --features aur,deps,index,install,news,sandbox

  audit:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Install pinned toolchain (rust-toolchain.toml)
        run: rustup toolchain install
      - uses: taiki-e/install-action@v2
        with:
          tool: cargo-audit@<VERSION from OPEN-2>
      # Ignored advisories and their reasons live in .cargo/audit.toml.
      - name: RustSec audit
        run: cargo audit --deny warnings
```

Notes for the implementer:
- `rustup toolchain install` with no argument installs the toolchain named in `rust-toolchain.toml`, including its components (rustup ≥ 1.28). If the runner's rustup is older and the step fails, replace it with `rustup show`, which installed the file's toolchain in older rustup versions. The `audit` job installs the toolchain only because the `cargo` proxy resolves through `rust-toolchain.toml`.
- Check the cargo-semver-checks flag names (`--default-features`, `--all-features`, `--only-explicit-features`, `--features`, `--release-type`) with `cargo semver-checks check-release --help` for the pinned version, and adjust the spelling if needed. Keep the three feature sets.
- In `.github/workflows/doc-rust.yml`, replace `dtolnay/rust-toolchain@stable` with the same `rustup toolchain install` step. Its deploy job stays as it is. The `-D warnings` rustdoc gate lives in `lint`.

Create `.cargo/audit.toml`:

```toml
# cargo audit configuration (used by CI `audit` and dev/scripts/release.fish).
# The gate runs `cargo audit --deny warnings`: vulnerabilities, unsound, yanked and
# unmaintained advisories all fail, except the entries below.
[advisories]
ignore = [
    # pin-utils is unmaintained with no successor release; it reaches us only through
    # futures-util (reqwest/tokio stack). No exposure in our code. Keep until
    # futures-util drops it.
    "RUSTSEC-2026-0441",
    # chrono is unmaintained. It is used only internally (aur/comments.rs, news/date.rs).
    # TEMPORARY: wave 10 of the 0.4.0 plan replaces chrono (D8) and removes this entry.
    "RUSTSEC-2026-0543",
]
```

### Step 4: `release.fish` gates (SON-05)

In `dev/scripts/release.fish`:

1. Add two helpers after `run_gate`:

```fish
function require_cargo_subcommand
    # What: Fail early with an install hint when a cargo plugin gate is unavailable.
    set -l name $argv[1]
    cargo $name --version >/dev/null 2>&1
    or return (fail "cargo $name is not installed; install it with: cargo install --locked cargo-$name")
end

function manifest_rust_version
    string match -r '^rust-version = "([^" ]+)"' < "$ROOT/Cargo.toml" | string replace -r '^rust-version = "' '' | string replace '"' '' | head -n 1
end
```

2. In `verify_local`, replace the `documentation` gate with a rustdoc gate placed directly after `clippy`:
   `run_gate "rustdoc (-D warnings)" env RUSTDOCFLAGS="-D warnings" cargo doc --all-features --no-deps; or return 1`
3. After the feature-isolation loop and `minimal feature isolation`, add:

```fish
    set -l msrv (manifest_rust_version)
    test -n "$msrv"; or return (fail "rust-version missing from Cargo.toml")
    run_gate "MSRV $msrv all features" cargo +$msrv check --locked --all-features; or return 1
    run_gate "MSRV $msrv default features" cargo +$msrv check --locked; or return 1
    run_gate "MSRV $msrv Pacsea projection" cargo +$msrv check --locked --no-default-features --features aur,deps,index,install,news,sandbox; or return 1

    require_cargo_subcommand audit; or return 1
    run_gate "RustSec audit" cargo audit --deny warnings; or return 1

    require_cargo_subcommand semver-checks; or return 1
    # --release-type minor: a 0.x minor bump would otherwise allow breaking changes;
    # change this only for a planned breaking release.
    run_gate "semver (default features)" cargo semver-checks check-release --release-type minor --default-features; or return 1
    run_gate "semver (all features)" cargo semver-checks check-release --release-type minor --all-features; or return 1
    run_gate "semver (Pacsea projection)" cargo semver-checks check-release --release-type minor --only-explicit-features --features aur,deps,index,install,news,sandbox; or return 1
```

4. Update the header `Details:` block with one line: "Preview needs `cargo-audit` and `cargo-semver-checks`, plus network access for the advisory DB and the crates.io baseline."

Preview mode still edits nothing; all new gates are read-only. Check with `fish -n dev/scripts/release.fish`.

### Step 5: `lru` and lock refresh (SON-06)

1. In `Cargo.toml`, change `lru = { version = "0.16", optional = true }` to `lru = { version = "0.18.2", optional = true }`. The comment stays.
2. `cargo update`. Resolver v3 (edition 2024) prefers versions compatible with `rust-version = "1.91"`. The upgraded copy (`repo-upd`) showed rustls 0.23.46, rustls-webpki 0.103.17, h2 0.4.21, url 2.5.9, tokio 1.54.1, quinn-proto 0.11.19, quinn-udp 0.5.16, webpki-root-certs 1.0.12, rustix 1.1.6, chacha20 0.10.2 and lru 0.18.5. Newer patch versions are fine.
3. Verify (Step 8): `cargo +1.91 check --locked` for all three feature sets, and `cargo audit --deny warnings` reports 0 vulnerabilities and 0 warnings once the two ignores apply. `src/cache/memory.rs` needs no code change (same `LruCache::new(NonZeroUsize)` API; it builds on the copy).

### Step 6: shared fake-tool helper and `-Sl` tests (SON-16)

**6a. Helper: `src/test_support.rs`.** One source file, shared by unit and integration tests. It may use only `std` and `tempfile` (already a dev-dependency). Declare it at the end of `src/lib.rs`:

```rust
#[cfg(all(test, unix))]
#[allow(dead_code, reason = "shared fake-tool helper; not every test uses every item")]
pub(crate) mod test_support;
```

Integration tests include the same file through `tests/common/mod.rs` (Cargo does not build `tests/common/mod.rs` as a test target):

```rust
//! Shared helpers for integration tests.

#[cfg(unix)]
#[path = "../../src/test_support.rs"]
#[allow(dead_code, reason = "shared fake-tool helper; not every test binary uses every item")]
pub mod fake_tools;
```

and each integration test that needs it adds `mod common;` at the top of the file (outside the feature-gated `mod tests`).

API (all items get What/Inputs/Output/Details rustdoc; `missing_docs_in_private_items` is on):

```rust
/// Serializes every test in one binary that changes PATH or spawns external tools.
static TOOL_PATH_LOCK: std::sync::Mutex<()>;

#[derive(Debug, Clone)]
pub struct FakeReply { stdout: String, stderr: String, status: i32 }
impl FakeReply {
    pub fn ok(stdout: &str) -> Self;                       // status 0, empty stderr
    pub fn fail(status: i32, stderr: &str) -> Self;        // empty stdout
    pub fn new(status: i32, stdout: &str, stderr: &str) -> Self;
}

pub struct FakeTools { dir: tempfile::TempDir }
impl FakeTools {
    pub fn new() -> Self;                                  // empty dir = "no tools installed"
    pub fn bin_dir(&self) -> &std::path::Path;
    /// Table-driven tool: matches the space-joined argv with every standalone `--` removed.
    pub fn canned(&self, name: &str, replies: &[(&str, FakeReply)], fallback: &FakeReply) -> std::path::PathBuf;
    /// Raw bash body after the logging prelude (e.g. `exec sleep 3600` for timeout tests).
    pub fn script(&self, name: &str, body: &str) -> std::path::PathBuf;
    /// Raw argv (including `--`) of each call of `name`, in call order.
    pub fn invocations(&self, name: &str) -> Vec<Vec<String>>;
    pub fn invocation_count(&self, name: &str) -> usize;
    /// PATH := bin_dir only, until the guard drops. Takes TOOL_PATH_LOCK.
    pub fn isolate_path(&self) -> ToolPathGuard;
}

pub struct ToolPathGuard { _lock: std::sync::MutexGuard<'static, ()>, original: Option<std::ffi::OsString> }
impl Drop for ToolPathGuard { /* restore PATH or remove it */ }
```

Behavior that later waves rely on:
- **Hermetic PATH.** `isolate_path` sets `PATH` to exactly the fake directory, so host `pacman`/`paru`/`yay`/`sudo`/`doas` are invisible. On a host without pacman (the Ubuntu CI runners), the fake tests behave the same as on Arch. For "pacman missing" tests, use `FakeTools::new()` with no tools and call `isolate_path()`: every spawn fails with `NotFound`.
- **Scripts.** Each script starts with `#!/bin/bash` and `export PATH=/usr/bin:/bin`, so it can use `cat`/`sleep` while the test `PATH` contains only the fake directory. Shebangs must be absolute; `/usr/bin/env bash` would fail under the isolated `PATH`. A prelude appends one log line per call to `<dir>/.invocations.log`: the program name, then each argument after a `\x1f` separator. Arguments containing newlines are not supported, and the rustdoc says so.
- **`canned`.** Stores each reply's stdout and stderr in hidden files next to the script, so payloads need no shell quoting. It generates `case "${norm[*]}" in '<args>') cat out; cat err >&2; exit N ;; ... *) <fallback> ;; esac`, quoting patterns with single quotes so glob characters are literal. `norm` drops standalone `--`. As a result, wave 1 (AST-17/SON-08, which adds `--`) does not have to touch wave 0 fixtures; it asserts `--` through `invocations()`.
- **Serialization.** `TOOL_PATH_LOCK` serializes tests within one test binary: the lib unit-test binary, or one integration-test binary (each includes its own copy of the static). Rule for waves 1 to 5: a test that spawns pacman, paru or yay, fake or real, holds a `ToolPathGuard` for its whole duration, including across `.await` in `#[tokio::test]`. The existing `PathGuard` pattern already does this and passes clippy. Lock poisoning is recovered from (`PoisonError::into_inner`) because `Drop` restores `PATH`.
- **No fixed paths.** Every test gets its own `tempfile::TempDir`, removed on drop.

A prototype of exactly this API compiled clean under `cargo clippy --all-targets --all-features -- -D warnings` (with only the three pre-existing lints allowed). It passed as a unit test in `src/index/fetch.rs` and as an integration test under `--no-default-features --features index`, serially and in parallel. The prototype is at `/mnt/SSD_NVME_4TB/Development/Scratch/atk-plan-wave0/repo/src/test_support.rs` and can be copied as the starting point. Before committing it: add `new`/`invocation_count`, drop `ToolPathGuard::empty` (`FakeTools::new().isolate_path()` covers that case), and rename nothing else.

**6b. Replace the tautological unit tests in `src/index/fetch.rs` (`mod tests`).**
- Delete `fetch_via_pacman_parses_output` (`:552`, `x || !x`), `fetch_official_index_fallback` (`:608`, tautology on host state) and `fetch_official_index_async_works` (`:638`). The last one reaches `archlinux.org` through the API fallback with `--all-features` on any host without pacman, including the CI runners.
- `detect_enabled_repos_parses_sections` (`:577`): replace `std::env::temp_dir().join("arch-toolkit-test-pacmanconf")` and `remove_dir_all` with `let dir = tempfile::tempdir()`. The assertions stay as they are.
- Add these `#[cfg(unix)]` tests. Expected values come from the documented `pacman -Sl` line format (`repo name version [installed]`, see `fetch_via_pacman` rustdoc and pacman(8)), not from the code:
  1. `fetch_via_pacman_parses_sl_lines_with_fake_pacman`. Fake `-Sl core` stdout: `"core glibc 2.40-1\ncore zlib 1:1.3.1-2 [installed]\n\ncore lonely\nextra stray 1-1\ncore onlyname\n"` (blank line, a line with no version, a line from another repo). Fake `-Sl extra` stdout: `"extra vim 9.1-1 [installed: 9.0-1]\nextra glibc 2.39-1\n"`. Call `fetch_via_pacman(&["extra", "core"])`. Expect exactly, as `(repo, name, version)`: `[("core","glibc","2.40-1"), ("core","lonely",""), ("core","onlyname",""), ("core","zlib","1:1.3.1-2"), ("extra","glibc","2.39-1"), ("extra","vim","9.1-1")]`, with `arch` and `description` empty, and `find_package_by_name("vim")` returning Some. The `extra stray` line in core's output is dropped by the repo sanity check. The legacy order (sorted by repo, then name) is pinned on purpose: D4 keeps the legacy functions unchanged, and wave 3 tests caller order on its new API.
  2. `fetch_via_pacman_dedups_repo_name_pairs`: `-Sl core` prints `"core a 1-1\ncore a 1-1\n"` → one package.
  3. `fetch_via_pacman_unknown_repo_fails_whole_fetch` (current documented behavior of `fetch_official_index_for_repos`, "a listed repository is unknown to pacman"): replies `("-Sl core", FakeReply::ok("core glibc 2.40-1\n"))`, fallback `FakeReply::fail(1, "error: repository \"nope\" was not found.\n")`, `fetch_via_pacman(&["core", "nope"])` → `Err(ArchToolkitError::Parse(msg))` with `msg` containing `pacman -Sl nope failed` and `was not found`. Also assert the invocations (with `--` filtered out) are `[["-Sl","core"],["-Sl","nope"]]`, so a failure at the first repository cannot satisfy the test.
  4. `fetch_official_index_without_pacman_returns_parse_error`: `FakeTools::new().isolate_path()`, then `fetch_official_index()` → `Err(Parse(msg))` with `msg` containing `Failed to execute pacman -Sl core`. This is the graceful-degradation path.
  5. `fetch_official_index_queries_default_repos_in_order`: canned replies for `-Sl core`, `-Sl extra` and `-Sl multilib`. After `fetch_official_index()`, the invocations with `--` filtered out are `[["-Sl","core"],["-Sl","extra"],["-Sl","multilib"]]`. Filtering out `--` keeps the test valid after wave 1.
  6. `#[cfg(feature = "index")] #[tokio::test] fetch_official_index_async_prefers_pacman_without_network`: same fake as test 5. `fetch_official_index_async().await` is Ok with the three packages, and pacman was called 3 times. Because pacman succeeds, the API fallback is never reached.

**6c. Integration tests in `tests/index_integration.rs` (public paths that Pacsea calls).**
- Add `mod common;` at the top. Delete the local `create_mock_pacman_script`, `PATH_MUTEX` and `PathGuard`, and move the four existing tests (`refresh_installed_cache_populates_cache_from_pacman_output`, the `_async` variant, and the two `refresh_explicit_cache*` tests) to `FakeTools::canned("pacman", &[("-Qq", FakeReply::ok("alpha\nbeta\ngamma\n"))], &FakeReply::fail(1, ""))` (and the `-Qeq`/`-Qetq` equivalents those tests use today; copy their command strings exactly) plus `isolate_path()`. Their assertions stay as they are. This replaces their `temp_dir()`+pid+nanos roots. A binary may have only one PATH lock, so both guards must not coexist in this file.
- Add `fetch_official_index_for_repos_reads_sl_with_fake_pacman`. Fake `-Sl core` prints `"core glibc 2.40-1\n"`; fake `-Sl extra` prints `"extra vim 9.1-1 [installed]\n"`. `fetch_official_index_for_repos(&["core","extra"])` returns two packages with versions `2.40-1` and `9.1-1`.
- Add `fetch_official_index_for_repos_fails_on_unknown_repo` (ported from `repro/sonnet/verify_son.rs` `son02_*`, keeping only the assertion on current documented behavior): `fetch_official_index_for_repos(&["core","extra","notyetapplied"])` is `Err`, with successful canned replies for `-Sl core` and `-Sl extra` and a fallback `FakeReply::fail(1, "error: repository \"notyetapplied\" was not found.\n")`. Assert the error names `notyetapplied` and that pacman was invoked for `core`, `extra`, then `notyetapplied`. Do **not** port the SON-03 order/lookup assertions; they assert the bug that wave 3 fixes through a new API.
- Add `#[cfg(feature = "index")]` `fetch_official_index_for_repos_async_reads_sl_with_fake_pacman`: same as the sync test, through `fetch_official_index_for_repos_async(vec!["core".into(), "extra".into()])`.

**6d. Mutation check (the failing-first proof for SON-16).** On a throwaway local edit, never committed, change `let version = parts.next().unwrap_or("");` in `fetch_via_pacman` to `let version = parts.last().unwrap_or("");`. Tests 6b.1 and 6c (sync) must fail because the version becomes `[installed]`/`9.0-1]`. The deleted tautologies passed under the same mutation. Revert the edit and record the failing output in the PR file.

### Step 7: CHANGELOG, SECURITY.md, module docs (SON-15)

**7a. `CHANGELOG.md`.** Directly below the intro paragraph, insert:

```markdown
## [Unreleased]

### Added

### Changed

### Deprecated

### Removed

### Fixed

### Security

```

Then rename the current `## [Unreleased]` heading (line 8) to `## [0.3.0] - 2026-08-08` (the date of tag `v0.3.0`). Its content (Added/Changed/Fixed/Compatibility and intentional differences) moves unchanged. At the bottom, replace `[Unreleased]: https://github.com/Firstp1ck/arch-toolkit/compare/v0.2.0...HEAD` with:

```markdown
[Unreleased]: https://github.com/Firstp1ck/arch-toolkit/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/Firstp1ck/arch-toolkit/releases/tag/v0.3.0
```

Keep the other link lines. Later waves add their entries under these headings. Release prep renames `[Unreleased]` to `[0.4.0] - <date>` and drops headings that stayed empty. Fill this wave's entries from section 9.

**7b. `SECURITY.md`.** In the table, set `0.4.x` to supported (`:white_check_mark:`) and `< 0.4.0` to not supported (`:x:`). Change the version example `(e.g., 0.1.x)` to `(e.g., 0.4.x)`.

**7c. Module docs.** Replace each ```` ```toml ```` `[dependencies]` snippet with a ```` ```sh ```` block, keeping the prose around it:
- `src/index/mod.rs:16,23,30` → `cargo add arch-toolkit --features index`, `cargo add arch-toolkit --features index,fuzzy-search`, `cargo add arch-toolkit --features index,aur`
- `src/deps/mod.rs:13,20` → `cargo add arch-toolkit --features deps`, `cargo add arch-toolkit --features deps,aur`
- `src/news/mod.rs:22` → `cargo add arch-toolkit --features news`
- `src/sandbox/mod.rs:24` → `cargo add arch-toolkit --features sandbox`
- `src/install/mod.rs:25` (says `0.3`, which drifts at 0.4.0) → `cargo add arch-toolkit --features install`

`sh` blocks are not compiled as doctests. Afterwards, `grep -rn 'version = "0\.' src/` returns nothing.

**7d. Rustdoc guard.** Add `#![doc(test(attr(deny(deprecated))))]` to `src/lib.rs` after the `//!` block, as the first inner attribute (there are none today), with a one-line `//` comment giving the reason: doctests otherwise do not warn on deprecated items. Later waves: a doctest on a deprecated item that shows the old call must either be rewritten to the replacement or carry `# #![allow(deprecated)]`.

### Step 8: PR file

Create `dev/PR/PR_wave00-verification-foundation.md` from `.github/PULL_REQUEST_TEMPLATE.md` (section 9). `dev/PR/` is gitignored, so the file is local.

## 7. Tests

| Finding | Test | Failing-first evidence |
| --- | --- | --- |
| SON-V-01 | `cargo clippy --all-targets --all-features -- -D warnings` on the pinned toolchain | 50 errors before Step 2 (log path in Step 2), exit 0 after |
| SON-V-01 | CI `test` job runs while `lint` fails | Temporarily push a branch with a lint error; `test` still runs (optional, needs maintainer OK to push) |
| SON-05 | semver-checks catches a break | In a scratch copy (`/mnt/SSD_NVME_4TB/Development/Scratch/atk-wave00-semver/`, never on the branch): (a) add `pub extra: bool` to `InstallOptions` → `check-release --release-type minor --all-features` exits non-zero naming `constructible_struct_adds_field` (or the equivalent lint of the pinned version); (b) add a variant to `PrivilegeTool` → `enum_variant_added`; (c) the unmodified tree exits 0. Record all three in the PR file |
| SON-05 | audit gate | Before Step 5: `cargo audit --deny warnings` fails (16 vulnerabilities). After: exits 0 with exactly the two ignored IDs. Removing `RUSTSEC-2026-0441` from `audit.toml` makes it fail again |
| SON-05 | rustdoc deprecated guard | Scratch copy: add `#[deprecated(since = "0.4.0", note = "x")]` to a function whose rustdoc example calls it → `cargo test --doc --all-features` fails with `use of deprecated` |
| SON-06 | MSRV/locked builds and cache tests | `cargo +1.91 check --locked` × 3 feature sets; full test suite (both cases in section 8) |
| SON-16 | 6b.1-6, 6c tests; mutation check 6d | 6d mutation fails the new tests; the deleted tautologies passed under it |
| SON-15 | `grep -rn 'version = "0\.' src/` empty; `grep -n '^## \[' CHANGELOG.md` shows `[Unreleased]`, `[0.3.0] - 2026-08-08`, `[0.2.0]`, ... | n/a (docs) |

Regression pins: the existing tests stay green unchanged apart from the assert rewrites. The six assertions inside the four migrated `refresh_*` tests keep their values.

Hermeticity: no fixed temp paths, no network (6b deletes the test that reached the network), and every PATH change goes through `ToolPathGuard`. Tests pass with `--test-threads=1` and in parallel.

## 8. Verification

Run on the final candidate, in this order, via `flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build ...`:

```bash
rustup show active-toolchain                     # 1.100.0 (from rust-toolchain.toml)
cargo fmt --all -- --check                       # no diff
cargo clippy --all-targets --all-features -- -D warnings   # exit 0
cargo check                                      # exit 0
cargo test -- --test-threads=1                   # all pass
cargo test --all-features -- --test-threads=1    # all pass
cargo test --all-features                        # all pass (parallel determinism)
RUSTDOCFLAGS="-D warnings" cargo doc --all-features --no-deps   # exit 0 (passes today: checked)
cargo test --doc --all-features                  # passes with the deny(deprecated) attribute
bash dev/scripts/complexity_selftest.sh && bash dev/scripts/complexity_report.sh --quiet
# feature matrix: one subshell under the lock; any failing leg exits non-zero, and that status must be checked
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build bash -c '
  set -e
  for f in "" aur deps index install news sandbox fuzzy-search cache-disk index,fuzzy-search aur,cache-disk deps,aur aur,deps,index,install,news,sandbox; do
    cargo test --no-default-features ${f:+--features "$f"} -- --test-threads=1 || exit "$?"
  done
'; echo "feature matrix exit: $?"   # must be 0
cargo +1.91 check --locked --all-features
cargo +1.91 check --locked
cargo +1.91 check --locked --no-default-features --features aur,deps,index,install,news,sandbox
cargo audit --deny warnings                      # 0 vulnerabilities; only the 2 ignored IDs
cargo semver-checks check-release --release-type minor --default-features    # no changes
cargo semver-checks check-release --release-type minor --all-features
cargo semver-checks check-release --release-type minor --only-explicit-features --features aur,deps,index,install,news,sandbox
fish -n dev/scripts/release.fish                 # syntax OK
fish dev/scripts/release.fish --preview          # all gates pass, ends "Preview complete"
```

Tool setup on this host:
- The pinned toolchain installs on first use (`rustup toolchain install` in the repo root).
- `cargo-semver-checks` is **not installed**. Installing it into `~/.cargo/bin` is authorized for this wave: `flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo install --locked cargo-semver-checks`. Record `cargo semver-checks --version` for OPEN-2. If it rejects rustdoc JSON from 1.100, install a newer release.
- `cargo-audit` is installed. It needs network for the advisory DB fetch; `--no-fetch` uses the local DB.
- `cargo semver-checks check-release` downloads the 0.3.0 baseline from crates.io. Offline fallback: `--baseline-rev v0.3.0`, which is the same source because `v0.3.0..HEAD` has no `src`/`Cargo.toml` diff.
- `.github/workflows/rust.yml` YAML check: `python -c 'import yaml,sys; yaml.safe_load(open(sys.argv[1]))' .github/workflows/rust.yml` (or `actionlint` if available).

Expected CI result after the push: all six jobs are green. Pushing and watching CI needs the orchestrator's or maintainer's go-ahead.

## 9. CHANGELOG and PR file

Entries under the new `## [Unreleased]`:

- **Security**
  - Raised the `lru` requirement to `0.18.2` so dependents no longer resolve the unsound `0.16.x` (RUSTSEC-2026-0253). No API change.
  - Refreshed `Cargo.lock`. This clears the rustls, rustls-webpki, h2, url, tokio and quinn advisories for builds from this repository; library consumers resolve their own lockfile.
- **Fixed**
  - Module documentation snippets now use `cargo add arch-toolkit --features <feature>` instead of outdated `0.1.2`/`0.2` version pins.
  - `SECURITY.md` lists the supported release line correctly.
  - The `pacman -Sl` index tests now exercise a fake pacman instead of asserting tautologies, and no longer use a fixed temp path or reach the network.
- **Changed**
  - Development: lint toolchain pinned in `rust-toolchain.toml`. CI runs tests independently of clippy and adds semver-checks (against the published release), RustSec audit and rustdoc `-D warnings` gates. `release.fish` runs the same gates plus MSRV checks.

PR file `dev/PR/PR_wave00-verification-foundation.md`, from `.github/PULL_REQUEST_TEMPLATE.md`:
- Summary: the five findings as bullets, written in the user terms of section 1.
- Type: `chore (build/infra/CI)`, `test`, `docs`, `fix` (lru).
- How to test: the section 8 command list.
- Notes for reviewers: the clippy count (50, not 43), why the toolchain is pinned in a file, the `--release-type minor` reason, the audit ignores (D8), the fake-tool helper contract for waves 1-5, mutation-check output, and the semver throwaway-break output.
- Breaking changes: none. Semver-checks output attached.

## 10. Cross-wave dependencies and file ownership

Files this wave edits: `rust-toolchain.toml` (new), `.cargo/audit.toml` (new), `.github/workflows/rust.yml`, `.github/workflows/doc-rust.yml`, `dev/scripts/release.fish`, `Cargo.toml` (lru line only), `Cargo.lock`, `CHANGELOG.md`, `SECURITY.md`, `src/lib.rs` (inner attribute + `test_support` mod), `src/test_support.rs` (new), `tests/common/mod.rs` (new), `src/index/fetch.rs` (tests only), `tests/index_integration.rs`, `src/deps/pkgbuild.rs:518`, `src/deps/resolve.rs:747-843` (fn tail only), and the assert lines listed in Step 2c (test code in `deps`, `index`, `install`, `news`, `sandbox`, `types`, `tests/*`).

- **Order:** wave 0 merges into `release/0.4.0` before every other wave branches, because it touches test modules in almost every file the later waves edit. Later waves branch from `release/0.4.0` after it merges.
- **Provides:**
  - `crate::test_support::{FakeTools, FakeReply, ToolPathGuard}` and `tests/common::fake_tools`, with the contract in Step 6a. Waves 1 (AST-17/SON-08 `--` assertions through `invocations()`), 2 (`pacman -T`, `-Q`), 3 (`-Sl` per-repo failure, `-Qi` NotFound vs Failed), 4 (none needed) and 5 (`invocation_count` for AST-15; `script(name, "exec sleep 3600")` for AST-16) use it. A wave that needs more (for example a stdin capture) adds it to `src/test_support.rs` without changing the existing signatures.
  - The CHANGELOG `[Unreleased]` skeleton. Every wave adds lines; release prep renames it to `[0.4.0]`.
  - The semver gate, which checks every later wave's additive-API claim.
- **Wave 10:** removes `RUSTSEC-2026-0543` from `.cargo/audit.toml` when chrono goes.
- **Wave 11:** Pacsea's lock dedupes `lru` to 0.18.x after the bump. Nothing to migrate.
- **Waves 1 and 5:** `src/deps/resolve.rs` `fetch_package_conflicts` gets only a one-line tail move here; their rewrites start from that.
- No interfaces of other wave plans are contradicted (no other plans existed when this one was written).

## 11. Risks and rollback

| Risk | Mitigation |
| --- | --- |
| The runner's rustup lacks no-argument `rustup toolchain install` | Fall back to `rustup show` (Step 3 note); visible in the first CI run |
| `cargo update` pulls a crate needing rustc > 1.91 | Resolver v3 MSRV fallback; the `cargo +1.91 check --locked` gates catch it. If one slips through, `cargo update -p <crate> --precise <older>` |
| The lock refresh changes runtime behavior (reqwest/rustls) | Run the full suite on all features and the feature matrix. Wiremock tests cover the HTTP paths |
| A new RustSec advisory appears between planning and implementing | Upgrade if a fix exists. Otherwise add a reasoned ignore and record it in the PR file; do not weaken `--deny warnings` |
| semver-checks reports false positives on 0.3.0 | The source is identical to `v0.3.0`; any report is a tool-version issue. Try a newer release and record it |
| Lib tests that spawn host pacman without the guard see a fake PATH while a fake test runs in parallel | Those tests only accept `if let Ok` / "may be unavailable" outcomes. Waves 1-5 convert the host-dependent tests they touch to the helper |
| The pinned toolchain makes local builds download about 300 MB once | Accepted. The pin is the point |

Rollback: revert the merge commit on `release/0.4.0`. The pieces are independent: dropping `rust-toolchain.toml` returns to floating stable (and to the red clippy), and reverting `Cargo.toml`/`Cargo.lock` restores lru 0.16. Nothing changes stored data or the public API.

## 12. Acceptance criteria

- [ ] `rust-toolchain.toml` pins `1.100.0` with rustfmt and clippy; CI installs from it; the MSRV job derives `1.91` from `Cargo.toml`.
- [ ] `cargo clippy --all-targets --all-features -- -D warnings` exits 0; no new `#[allow]` for the three lints; `needless_bool` and `branches_sharing_code` fixed as in 2a/2b.
- [ ] `rust.yml` has `lint`, `test`, `feature-matrix`, `msrv`, `semver`, `audit` and no `needs:` between them; `test` runs `--all-features` serially and in parallel.
- [ ] `.cargo/audit.toml` ignores only `RUSTSEC-2026-0441` (permanent, reason given) and `RUSTSEC-2026-0543` (marked as removed in wave 10); `cargo audit --deny warnings` exits 0.
- [ ] `cargo semver-checks check-release --release-type minor` passes for all three feature sets; the throwaway break (field + variant) was caught, with output in the PR file; CI pins the same tool version.
- [ ] `release.fish --preview` runs rustdoc `-D warnings`, MSRV ×3, audit and semver ×3, and fails with an install hint when a plugin is missing.
- [ ] `lru = "0.18.2"`; the lock is refreshed; `cargo +1.91 check --locked` passes ×3.
- [ ] `CHANGELOG.md` has an `[Unreleased]` section with Added/Changed/Deprecated/Removed/Fixed/Security, then `[0.3.0] - 2026-08-08` holding the former notes, plus updated link references; this wave's entries are present.
- [ ] `SECURITY.md` lists 0.4.x; `grep -rn 'version = "0\.' src/` is empty.
- [ ] `#![doc(test(attr(deny(deprecated))))]` is present; the scratch check showed a deprecated-call doctest failing.
- [ ] `src/test_support.rs` exists with the Step 6a API and rustdoc; `tests/common/mod.rs` includes it; `tests/index_integration.rs` has a single PATH lock (the helper's).
- [ ] The tautological and network-reaching tests are gone from `fetch.rs`; the six new unit tests and three new integration tests pass serially and in parallel; the mutation check failed them.
- [ ] All section 8 commands pass on the final tree; the PR file exists.

## 13. Branch

`wave00/verification-foundation`, merged into `release/0.4.0`.

## Discovered while planning

- `.gitignore` has no `handoffs/` entry, which the maintainer's global agent policy asks for. It is a one-line chore that can ride along with this wave if the maintainer agrees; it is not a finding.
- `.github/PULL_REQUEST_TEMPLATE.md` still tells contributors to run `cargo test complexity -- --nocapture`. `CHANGELOG` 0.3.0 says that command matched zero tests; the real gates are `dev/scripts/complexity_*.sh`. Out of scope, because the `*.md` edit is not authorized here.
- With `--all-features` on a host without pacman (every CI runner), `fetch_official_index_async` falls back to live `archlinux.org`. This wave removes the only test that reached it. Other tests that can fall back to the network were not audited (verify notes say the upgraded copy avoided them deliberately). Worth a sweep in wave 5, together with the SON-12 URL seam.

## Maintainer addendum (2026-11-30): version bump owned by wave 0

Wave 0 also sets `Cargo.toml` `version = "0.4.0"` and refreshes the `arch-toolkit` entry in `Cargo.lock` (no other lock change), so `release/0.4.0` carries the release version from the start (needed by `release.fish` and by wave 11's local `[patch]`). The CHANGELOG keeps `## [Unreleased]` until release prep dates it. Gates: `cargo semver-checks check-release --release-type minor` ×3 still pass (the baseline stays crates.io 0.3.0), `cargo +1.91 check --locked` ×3, full test suite.
