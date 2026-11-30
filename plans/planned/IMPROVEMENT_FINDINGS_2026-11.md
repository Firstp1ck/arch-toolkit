# arch-toolkit 0.3.0 improvement findings

Input for implementation plans. Every finding below was found by one agent and independently verified by another, mostly with a failing reproduction test. Nothing in `src/` has been changed yet.

- **Audited tree:** `main` at `1880a32` (v0.3.0), 2026-11-29/30.
- **Consumer checked:** Pacsea at `/mnt/SSD_NVME_4TB/GitHub/pacsea`, which pins `arch-toolkit = "=0.3.0"` and runs `cargo clippy --all-targets --all-features -- -D warnings`.
- **Result:** 64 findings: 58 from finders, all confirmed (0 rejected), plus 6 found by verifiers. 8 high, 32 medium, 22 low, 2 nit. SON-V-02 was confirmed afterwards with one live request to archlinux.org (see D7).
- **Release target:** one `0.4.0` containing all waves, with Pacsea updated in the same effort (D6).

## How this was produced

| Area | Finder | Verifier | Findings |
| --- | --- | --- | --- |
| `client.rs`, `http.rs`, `env.rs`, `error.rs`, `health.rs`, `aur/`, `cache/`, `news/` | GPT-6.1 Sol (high) | Claude Fable 5.2 (high) | SOL-01..20, SOL-V-01..03 |
| `deps/`, `sandbox/`, `types/dependency.rs` | GPT-6 Astra (high) | Claude Opus 5.5 (high) | AST-01..21, AST-V-01 |
| `index/`, `install/`, other `types/`, `lib.rs`, `prelude.rs`, CI, dependencies, deprecation readiness | Claude Sonnet 5.5 (high) | Claude Fable 5.2 (high) | SON-01..17, SON-V-01..02 |

Verifiers re-read the code, wrote tests that assert the *correct* behavior (so a failing test reproduces the defect), and compared against independent references: the host's `vercmp`, `pacman -T`, `pacman-conf`, makepkg/.SRCINFO semantics. Fake `pacman`/`paru`/`yay` scripts on `PATH` were used where host state mattered. No test contacted AUR or archlinux.org, and no pacman operation modified the system. The verifier runs were interrupted once by host maintenance and resumed from their saved test output; no finder audit was repeated.

### Evidence

All under `/mnt/SSD_NVME_4TB/Development/Reviews/arch-toolkit-improvements-2026-11-29/`:

- `finder-{sol,astra,sonnet}.md`: original findings with snippets and proposed fixes.
- `verify-{sol-fable,astra-opus,sonnet-fable}.md`: verdicts, corrected severities, test names and observed output, fix soundness, planner notes. **Read the matching verify entry before planning a finding;** this document only summarizes it.
- `repro/sol/verify-sol-tests.diff` (inline `#[cfg(test)]` modules, apply to `1880a32`) and `run1-4.log`.
- `repro/astra/verify_astra_{pure,fake,host}.rs` plus `fakebin/` (fake pacman). `ast01_render_tree_deep_chain_recursion` aborts the test binary with a stack overflow; run it in a child process or skip it.
- `repro/sonnet/verify_son.rs`, `audit.txt`, `tree-classify.log`, `base-clippy.log`, `upd-*.log` (dependency-upgrade checks), `depexp/` (deprecation experiment).

The repro tests are the intended failing-first tests. Before merging each one has to be made hermetic: per-test temp `PATH` directory for fake pacman, no fixed temp paths, `--test-threads=1`.

## Ground rules for every plan

These come from `AGENTS.md` ("Public API Stability") and from what the verifiers observed.

1. **No public API break.** No removed or renamed item, no signature change, no new field on a public struct and no new variant on a public enum. Concretely, `ArchToolkitError`, `CacheError`, `CacheConfig`, `RetryPolicy`, `DependencyGraphConfig`, `ReverseDependencyReport`, `OfficialPackage`, `OfficialIndex` and `InstallOptions` are all exhaustive with public fields. Pacsea builds `OfficialPackage`, `OfficialIndex` and `InstallOptions` (inside a `const fn`) as struct literals. New data therefore goes into **new** `#[non_exhaustive]` types, options structs with builders, or new functions.
2. **Deprecate in the release that adds the replacement.** `#[deprecated(since = "<version>", note = "use `arch_toolkit::path::new_api` instead; <reason>")]`. Observed with rustc/clippy 1.100.0 (`repro/sonnet/depexp.log`):
   - Downstream gets the warning through the original path, every `pub use` re-export and glob imports. `-D warnings` turns it into an error, so **Pacsea's build breaks at the version bump** until each call site migrates. Every deprecation needs a one-line migration hint in `CHANGELOG.md`.
   - A named `pub use` of a deprecated item inside this crate warns and fails our own clippy gate. Put `#[allow(deprecated)]` on that `pub use` line only. The items appear in up to three lists (`<module>/mod.rs`, `prelude.rs`, `lib.rs`/`types/mod.rs`).
   - Internal calls, integration tests and examples warn too; doctests do not, even with `RUSTDOCFLAGS=-D warnings`. Rustdoc examples must be updated by hand.
   - A deprecated *field* is silent for callers using `..Default::default()`. Do not use field deprecation as the only signal.
3. **Behavior-only fixes give no compiler signal.** Each needs a test and a CHANGELOG entry ("Fixed", "Security" or "Changed").
4. **In-place fix vs additive API.** The verifiers applied this line; the settled decisions below follow it:
   - *Fix in place* when the fix restores what the rustdoc already promises (e.g. "matches pacman", "generation safe", "uses the configured timeout").
   - *Add a new API and deprecate the old one* when the docs describe the current behavior or callers observe the difference in normal use.
5. **Project checks** from `AGENTS.md` for every change: `cargo fmt --all`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo check`, `cargo test -- --test-threads=1`, complexity < 25, What/Inputs/Output/Details rustdoc on new items, `--dry-run` respected, graceful degradation without pacman/paru/yay. Plus `cargo semver-checks check-release` (not installed on this host yet) and a check of each touched feature combination.

## Maintainer decisions (settled 2026-11-30)

Plans must follow these. They override any alternative mentioned in the verify reports.

| # | Question | Decision | Findings |
| --- | --- | --- | --- |
| D1 | `compare_versions` / `version_satisfies` vs `vercmp` | **Fix in place.** The rustdoc promises libalpm semantics. Two existing unit tests (`version.rs:323,325`) assert the wrong answer and change. CHANGELOG "Fixed" with the vercmp pairs. | AST-03 |
| D2 | AUR RPC error envelopes become `Ok([])` | **Return `Err(Parse)` in place.** Real empty results stay `Ok([])`. Pacsea's "check the network" message is adjusted in the same release. | SOL-12 |
| D3 | Reverse-dependency query failure reported as `Ok` with 0 dependents | **Return `Err` in place.** "Package not found" stays a normal skip. | AST-05 |
| D4 | Index fetch leniency, repo order, duplicate precedence, lookup on miss | **New options-based fetch API plus deprecation** of the old fetch functions and `find_package_by_name`; covers SON-02/03/07/08/11. | SON-02, SON-03, SON-11 |
| D5 | PKGBUILD fetch timeout | **Inherit the client timeout** (default clients go from 10 s to 30 s); CHANGELOG entry. | SOL-16 |
| D6 | Release shape | **All waves ship together in one `0.4.0` release, and Pacsea is updated to it in the same effort** (pin bump, deprecation migrations, behavior adjustments). `since = "0.4.0"` on every deprecation. No `0.3.x` patch release. | all |
| D7 | archweb API fallback | Checked live 2026-11-30: `…/packages/search/json/?repo=core&arch=x86_64` returns `{"valid": false, "results": []}`, `repo=Core` returns packages. The fallback has always returned an empty index as `Ok`. **Fix it in place:** capitalized repo names, `valid: false` → `Err`, bounded body, `num_pages` cap. | SON-V-02, SON-12 |
| D8 | `chrono` unmaintained (RUSTSEC-2026-0543) | **Replace `chrono` in 0.4.0** (wave 10). chrono is used only internally (`aur/comments.rs`, `news/date.rs`); no public type exposes it. Only the `pin-utils` advisory (via `futures-util`) is allow-listed in the audit gate, with a reason. | SON-05, SON-06 |
| D9 | Foreign installed deps skipped in `sandbox::analyze_dependencies` | **Remove the skip.** Foreign installed packages are evaluated like any other dependency, including version constraints. Update the rustdoc ("matching Pacsea") and CHANGELOG, and adjust Pacsea's sandbox tab if the new deltas need different display. | AST-11 |

## Summary of all findings

Sev = verified severity. API: **fix** = in-place, no signature change; **add** = new API only; **add+dep** = new API and deprecate the old; **ci/docs** = no Rust API. Pacsea: **direct** = Pacsea calls the affected API; **—** = not called today. Wave refers to the next section.

| ID | Sev | Category | Finding | API | Pacsea | Wave |
| --- | --- | --- | --- | --- | --- | --- |
| SON-01 | high | security | Newline in mirror URL injects `pacman.conf` directives into generated mirrorlist (disabled signature checks observed) | fix | — | 1 |
| SOL-01 | high | robustness | Feed date normalizer slices inside a UTF-8 char and panics; reached from both feed parsers | fix | direct | 1 |
| SOL-02 | high | robustness | Article extractor advances one byte on a non-ASCII attribute name and panics | fix | direct | 1 |
| SOL-12 | high | correctness | AUR RPC error envelopes (e.g. "Too many package results") become `Ok([])` | fix (D2) | direct | 3 |
| AST-02 | high | correctness | "Provided" checked with `pacman -Qqo` (file owner), not provides; version constraint dropped | fix | direct | 2 |
| AST-03 | high | correctness | `compare_versions` disagrees with `vercmp` on 5 of 5 tested pairs (`1.0rc2` ≥ `1.0rc10`) | fix (D1) | direct | 2 |
| AST-04 | high | correctness | Installed versions lose pkgrel, so `>=1.2-2` is satisfied by `1.2-1` | add+dep | direct | 2 |
| AST-05 | high | reliability | Failed `pacman -Qi` in reverse-dep analysis reported as success with 0 dependents | fix (D3) | direct | 3 |
| SON-V-01 | medium | ci | CI `quality` job red on `main` since 2026-11-03 (new stable clippy lints); tests behind it never run | ci | — | 0 |
| SON-05 | medium | ci | No semver-checks, audit or doc gate in CI or `release.fish` | ci | — | 0 |
| SON-02 | medium | reliability | `pacman -Sl` fetch fails entirely if one repo is unknown; default list includes `multilib` | add+dep (D4) | direct | 3 |
| SON-03 | medium | correctness | Repo order lost; duplicate package names resolve to the wrong repo (real case: `dracut`) | add+dep (D4) | direct | 3 |
| SOL-03 | medium | data integrity | Disk-cache filenames collide (`foo bar`/`foo_bar`) and return another key's data | fix | — | 7 |
| SOL-04 | medium | security | Mirror probe path can redirect the request to another host or escape the base path | fix | — | 1 |
| SOL-05 | medium | reliability | `Retry-After` ignored; shared backoff reset before status check and never increased | fix | partial | 6 |
| SOL-10 | medium | reliability | Disk cache never removes expired files of keys not read again; cleanup is dead code | fix | — | 7 |
| SOL-13 | medium | correctness | Official package version drops the epoch (`2:1.0-1` → `1.0-1`) | fix | direct | 2 |
| SOL-16 | medium | reliability | PKGBUILD fetch hard-codes a 10 s timeout, ignoring the client's | fix (D5) | direct | 6 |
| SOL-17 | medium | correctness | `invalidate_cache().package()` leaves info entries cached | fix | — | 7 |
| SOL-V-01 | medium | robustness | Huge cache TTL (e.g. `Duration::MAX`) panics in release (`Instant + ttl`) | fix | — | 1 |
| SOL-V-02 | medium | correctness | Regular comment flagged as pinned when a pinned comment links to it, or by id prefix | fix | direct | 8 |
| AST-01 | medium | performance | `render_tree` output exponential on DAGs; recursion overflows the stack on deep chains | fix | — | 5 |
| AST-06 | medium | performance | `max_nodes` does not bound provider fetches (limit 1 → 101 requests) | fix | — | 5 |
| AST-07 | medium | correctness | Graph resolves the optdepends description (`"printing support"`) instead of the package | fix | — | 4 |
| AST-08 | medium | correctness | Multiline PKGBUILD arrays ignore comments and quoting; deps silently lost | fix | direct | 4 |
| AST-09 | medium | correctness | Multiline `conflicts=` loses its first line | fix | direct | 4 |
| AST-10 | medium | correctness | `depends_x86_64` ignored; SRCINFO aggregates other arches and split outputs | add | direct | 4 |
| AST-11 | medium | correctness | Foreign installed deps skipped before the version check | fix (D9) | direct | 2 |
| AST-12 | medium | security | Apostrophe inside double quotes hides `$(…)` from the PKGBUILD scanner | fix | direct | 4 |
| AST-13 | medium | correctness | Versioned conflicts (`foo<1`) treated as unconditional | fix | direct | 2 |
| AST-14 | medium | correctness | Incompatible requirements (`>=2` and `<2`) merged by order, no conflict reported | fix | direct | 2 |
| AST-15 | medium | performance | One `pacman -Qi` per visited package (≈17 ms each; full snapshot 0.43 s) | fix | direct | 5 |
| AST-16 | medium | reliability | 25 subprocess sites without deadline, output cap or kill | fix | direct | 5 |
| AST-17 | medium | security | Package operands without `--` are parsed as pacman options (`--help` → "installed") | fix | direct | 1 |
| AST-18 | medium | correctness | Repository inferred from a `-Qi` field that does not exist; foreign pkgs reported official | fix | direct | 5 |
| AST-19 | medium | performance | Quadratic SRCINFO dedup in graph building | fix | — | 4 |
| AST-20 | medium | correctness | Real packages (`which`, `at`, `r`) dropped as English words or too short | fix | direct | 4 |
| AST-21 | medium | correctness | `ResolverConfig.include_*` and `max_depth` ignored by `resolve` | fix + docs | direct | 5 |
| AST-V-01 | medium | correctness | Split-package override fields unioned with pkgbase instead of replacing | fix | direct | 4 |
| SOL-06 | low | reliability | Rate-limiter timestamp recorded before the sleep; every second request unthrottled | fix | partial | 6 |
| SOL-07 | low | robustness | Retry delay arithmetic overflows before the cap (debug panic, release wrap to 0) | fix | — | 1 |
| SOL-08 | low | reliability | Shared `.tmp` filename corrupts concurrent disk-cache writes | fix | — | 7 |
| SOL-09 | low | reliability | Disk→memory promotion grants a fresh 5-minute TTL | fix | — | 7 |
| SOL-11 | low | performance | Blocking file I/O in async fns while holding the request permit | fix | — | 7 |
| SOL-14 | low | robustness | Health check reads an unbounded body | fix | — | 6 |
| SOL-15 | low | reliability | Health latency measured before the body; body timeout reported as Degraded | fix | — | 6 |
| SOL-18 | low | reliability | Disk invalidation errors swallowed; entry served again | fix | — | 7 |
| SOL-19 | low | performance | Comment extraction quadratic in comment count | fix | direct | 8 |
| SOL-20 | low | enhancement | Invalid env values indistinguishable from unset (documented) | add | — | 9 |
| SOL-V-03 | low | performance | Unterminated `<!--` makes article scanner quadratic (~2 s at 512 KiB) | fix | direct | 8 |
| SON-04 | low | reliability | `save_to_disk` not atomic; overwrites a good cache with an empty index | fix | direct | 5 |
| SON-06 | low | security | 16 RustSec advisories in lock (7 in compiled crates); `lru = "0.16"` floor holds consumers on an unsound version | fix | indirect | 0 |
| SON-07 | low | api-hygiene | Exhaustive error enum, catch-all `Parse(String)`; "pacman missing" indistinguishable | add | — | 9 |
| SON-08 | low | security | `is_installed`/`is_explicit`/`-Sl` pass names without `--` (same class as AST-17) | fix | — | 1 |
| SON-09 | low | reliability | Failed refresh wipes the caller's cache and returns `Ok` (documented) | add+dep | — | 3 |
| SON-11 | low | performance | `find_package_by_name` scans the whole list on every miss | add+dep (D4) | — | 5 |
| SON-12 | low | robustness | API fallback trusts `num_pages` and reads an unbounded body | fix (D7) | — | 5 |
| SON-13 | low | api-hygiene | Public types lack constructors needed before `#[non_exhaustive]` can ever be added | add | direct | 9 |
| SON-14 | low | robustness | `spawn_index_refresh` panics outside a Tokio runtime | add | — | 3 |
| SON-15 | low | docs | Version drift in `SECURITY.md`, module docs; `CHANGELOG.md` has no `[0.3.0]` section | docs | — | 0 |
| SON-16 | low | test | `-Sl` parser tests are tautologies (`x \|\| !x`), fixed temp path | test | — | 0 |
| SON-10 | nit | performance | Search lowercases the query per package (1.6-2.2x, ~0.5 ms/query) | fix | direct | 5 |
| SON-17 | nit | api-hygiene | `reqwest::Client` in public signatures without a `pub use reqwest` | add | — | 9 |
| SON-V-02 | medium (confirmed live, D7) | correctness | API fallback returns an empty index as `Ok`: archweb rejects lowercase `repo=core` with `valid: false` | fix (D7) | indirect | 5 |

## Proposed waves

Waves group findings that touch the same code or depend on each other. Each wave is sized for one implementation plan and one PR into a `0.4.0` integration branch (not `main`); the release is cut once all waves and the Pacsea migration (wave 11) are done. The order puts unblocking work and security first. Waves 1-10 are mostly independent after wave 0 and can be planned in parallel, but **waves 2, 3 and 5 all edit `src/deps/query.rs`/`resolve.rs`** and must not run as concurrent writers. The same holds for wave 1 with waves 7 and 8 (`cache/memory.rs`, `cache/disk.rs`, `news/article.rs`), and wave 10 with waves 1 and 8 (`news/date.rs`, `aur/comments.rs`).

### Wave 0: make verification trustworthy (prerequisite)

- **SON-V-01** first: pin the lint toolchain (`rust-toolchain.toml` or a fixed version in the `quality` job), fix the current 41 + 2 clippy errors (`base-clippy.log`: mostly `clippy::assert_is_empty` in tests, plus `needless_bool`, `branches_sharing_code`), and move tests into a job that does not depend on clippy. Until then, no CI job has run the `--all-features` tests since August.
- **SON-05**: add `cargo semver-checks check-release`, `cargo audit` (gate on vulnerabilities; allow-list only the `pin-utils` warning with a reason; `chrono` goes away in wave 10 per D8, allow-list it only until then), and rustdoc with `-D warnings` to CI and `dev/scripts/release.fish`. Confirm semver-checks catches a deliberately breaking throwaway change.
- **SON-06**: `lru = "0.18.2"` and a lock refresh. Already verified on a copy: stable check, MSRV 1.91 check (default, all-features, Pacsea's feature set), audit 0 vulnerabilities, cache tests pass. Run the full suite before merging.
- **SON-15**: give the released notes a `## [0.3.0]` heading in `CHANGELOG.md` (deprecation entries need per-version sections), fix `SECURITY.md` supported versions and the `version = "0.2"`/`"0.1.2"` snippets in `index/mod.rs`, `news/mod.rs`, `sandbox/mod.rs`, `deps/mod.rs`. These are explicit `*.md` edits and need the maintainer's go-ahead per `AGENTS.md`.
- **SON-16**: replace the tautological `-Sl` tests with fake-pacman tests and add a shared hermetic fake-pacman test helper. Later waves reuse it.

### Wave 1: security and panics, in place

All fixes are private changes with no signature change. Each must ship with its failing-first test and a CHANGELOG "Security"/"Fixed" entry.

- **SON-01** (`index/mirrors.rs`): reject, don't normalize, mirror URLs containing control or whitespace characters, a query, a fragment or userinfo, in both `parse_mirror_row` and `valid_mirror_base_url`. Valid URLs keep byte-identical output. Property test: every non-comment output line starts with `Server = https://`.
- **AST-17 + SON-08**: insert `--` before package operands at every pacman/paru/yay call site (`deps/query.rs`, `deps/resolve.rs` incl. batch at `:157`, `index/installed.rs:169`, `index/explicit.rs:188`, `index/fetch.rs:333`), and return early for names starting with `-`. Verified: `pacman -Q -- --help` exits 1, `pacman -Sl -- extra` works. Do not apply `is_safe_package_name` here; it rejects legal uppercase names.
- **SOL-04** (`aur/official.rs`): reject probe paths with backslashes or segments that percent-decode to `.`/`..`; after joining, verify scheme, host, port and base-path prefix, else `InvalidInput`.
- **SOL-01** (`news/date.rs:62-64`): guard with `is_char_boundary` / `get`.
- **SOL-02** (`news/article.rs:734-736`): advance by `len_utf8`; add the smart-quote case `<a title=“foo bar” href=…>`.
- **SOL-V-01** (`cache/memory.rs:154`, `cache/disk.rs:154`): `checked_add` with a far-future fallback; `saturating_add` on disk.
- **SOL-07** (`client.rs:148,384,395`): saturating arithmetic; remove the wrong "cap at 2^20" comment. Do not reject inconsistent policies in `build()`.

### Wave 2: version-correct dependency satisfaction

Order matters: AST-03 → AST-04 → AST-13 and AST-02 → AST-14, AST-11. SOL-13 is independent but in the same spirit.

- **AST-03** (`deps/version.rs`): port alpm `rpmvercmp` and `parseEVR` (release split at the last `-`, release compared only when both sides have one; numeric runs compared as strings without leading zeros, so no u64 overflow). Test table from `verify-astra-opus.md` in both operand orders plus every operator through `version_satisfies`. Check `is_major_version_bump` callers for drift. Per D1.
- **AST-04** (`deps/query.rs:296-380,471-495`, `resolve.rs:75`, `sandbox/analyze.rs:160-170`): add `get_installed_full_version(s)` and an available-version counterpart; switch `determine_status` and the sandbox to them; deprecate the stripping functions. `DependencyStatus::Installed{version}` and `DependencyDelta.installed_version` then show `1.2-1`; record as a display change.
- **AST-02** (`deps/query.rs`, `resolve.rs:64-122`, `sandbox/analyze.rs:230-245`): use batched `pacman -T -- <spec>…` for satisfaction (exit 127 = unsatisfied; degrade when pacman is missing). Unversioned installed-or-provided deps get `version_satisfied = true` as the `DependencyDelta` doc says. `determine_status(x, ">=99")` must not return `Installed` with an unknown version.
- **AST-13** (`deps/parse.rs:299`, `srcinfo.rs:186`, `resolve.rs:1141`): parse full conflict specs in a private helper and compare with the installed full version; keep the public name-only parser output.
- **AST-14** (`deps/resolve.rs`): keep all constraints per package internally and report an empty intersection through the existing `Conflict` status; keep `version_req` as the strongest single bound to avoid display churn.
- **AST-11** (`sandbox/analyze.rs:185-186,222-224`): per D9, remove the foreign-package skip; foreign installed packages go through the same installed/version check as every other dependency. Tests: foreign `libfoo 1.0` vs `libfoo>=2.0` is reported unsatisfied; foreign with a satisfied constraint is reported satisfied. Update rustdoc and CHANGELOG ("Changed"), and list the Pacsea sandbox-tab check in wave 11.
- **SOL-13** (`aur/official.rs:290-298`): prefix `{epoch}:` for a positive integer epoch (number or numeric string).

### Wave 3: stop reporting failure as success

- **SOL-12** (`aur/search.rs:202`, `aur/info.rs:167`): `type == "error"` or a non-empty `error` → `Err(Parse(..))` with operation, query and server message; `results` missing or not an array → `Err`; `results: []` with a non-error type stays `Ok([])`. The realistic envelope *contains* `"results": []`, so checking for a missing array is not enough. Per D2.
- **AST-05** (`deps/reverse.rs:95-130,240-262,548-570`): internal typed outcome for `fetch_pkg_info` (Found / NotFound / Failed). Missing package (`error: package 'x' was not found`, exit 1) stays a skip; any other failure, including pacman absent, returns `Err`. Optional `analyze_with_diagnostics` with a new `#[non_exhaustive]` report; do not add fields to `ReverseDependencyReport`. Per D3.
- **SON-02 + SON-03 + SON-07 + SON-08 (fetch part)**, per D4: one new `fetch_official_index_with(repos, IndexFetchOptions)` (sync + async) with a `#[non_exhaustive]` options struct and builder. It preserves caller repo order, dedups first-seen, reports per-repo failures in a `#[non_exhaustive]` result, passes `--`, and returns a new `#[non_exhaustive]` error type with `ToolMissing`, `ToolFailed { status, stderr }`, `Cancelled` plus `From<NewError> for ArchToolkitError`. Add `OfficialIndex::from_packages` (first-wins map). Deprecate `fetch_official_index`, `fetch_official_index_async` and the strict `*_for_repos*` variants with notes naming `detect_enabled_repos` + the new function. Pacsea then switches `fetch_official_packages` (it appends `repos.conf` names that may not be in `pacman.conf` yet, so one unknown repo currently fails its whole refresh).
- **SON-09** (`index/installed.rs`, `index/explicit.rs`, `index/mod.rs`): add `try_refresh_installed_cache` / `try_refresh_explicit_cache` (+ async) that return `Err` and leave the cache untouched; deprecate the four old functions and `index::get_installed_packages` (note can point to `deps::get_installed_packages`). Update the module docs at `index/mod.rs:38-58`.
- **SON-14** (`index/refresh.rs:49`): add `try_spawn_index_refresh` (and optionally `spawn_index_refresh_on(&Handle, ..)`); add a `# Panics` section to the existing function. No deprecation.
- **SON-V-02**: confirmed (D7); fixed together with SON-12 in wave 5.

### Wave 4: PKGBUILD and .SRCINFO parsing

Pacsea calls these parsers directly, so output for already-valid inputs must not change; keep existing tests green and add the repro fixtures.

- **AST-08 + AST-09** (`deps/pkgbuild.rs:190-220,274-280,400-420`): one non-executing lexer that carries quote, escape and comment state across lines, shared by deps, optdepends and conflicts.
- **AST-10 + AST-V-01** (`deps/pkgbuild.rs:164`, `srcinfo.rs:126,210,262-284,303`, `sandbox/analyze.rs:95`, `graph.rs`): add `parse_srcinfo_deps_for(text, pkgname, arch)` and `parse_pkgbuild_deps_for(text, arch)`; use the selected-output projection inside `analyze_srcinfo` (its `package_name` parameter already names the output). Override semantics: a field set in a `pkgname` section replaces the pkgbase value, an empty value clears it; `makedepends`/`checkdepends` are pkgbase-only. Default arch from `std::env::consts::ARCH`. Leave the old aggregate functions unchanged. Do not add fields to `DependencyGraphConfig`.
- **AST-07** (`deps/graph.rs:714-717`): split optdepends on the first `": "`, not `:` (also fixes epoch specs).
- **AST-20** (`deps/parse.rs:23-27,85,100`): on structured `Depends On`/`Conflicts With` fields, drop the English-word and min-length heuristics and validate pacman name syntax instead; keep `.so` filtering.
- **AST-12** (`sandbox/security.rs:65`): track double-quote state; keep `'$(x)'` ignored.
- **AST-19** (`deps/graph.rs`): `HashSet` beside each `Vec` for dedup, order kept.

### Wave 5: subprocesses, performance and index robustness

- **AST-16**: one private command runner with deadline, concurrent capped stdout/stderr drain, kill and reap. Generous defaults (10 s local pacman, 30 s helpers); test-only short deadline. Test with a fake helper running `sleep 3600`: must return in time and leave no child. Pacsea calling sync sandbox functions from async code is a Pacsea-side issue; mention it in the plan only.
- **AST-15** (`deps/reverse.rs:250,551`): one lazy full `pacman -Qi` snapshot per `analyze`, per-package fallback if it fails. Test counts fake-pacman invocations.
- **AST-18**: foreign status from `-Qqm`, repository from the sync DB; keep enum variants.
- **AST-06** (`deps/graph.rs:265,886,1068-1084`): gate admission before queueing and fetching; deterministic frontier (`BTreeSet`/`BinaryHeap`). Check `tests/deps_integration.rs` for diagnostic-count assertions first.
- **AST-01** (`deps/graph.rs` ~1180-1270): iterative render with an "already shown" marker for shared subtrees; build node and adjacency indexes once. Keep the format identical for trees. Optional `render_tree_with_limits`.
- **AST-21** (`deps/resolve.rs`): honor `include_*` in `resolve`; document `max_depth` as `resolve_graph`-only (do not make `resolve` recursive).
- **SON-04** (`index/persist.rs:124-137`): temp file in the same directory plus rename, removed on failure; fall back to a direct write if the temp file cannot be created. Decide symlinked-path behavior. Separate opt-in guard against saving an empty index (Pacsea saves an empty index after only a warning).
- **SON-11** (`types/index.rs:96-100`): per D4, new strict lookup (e.g. `OfficialIndex::get`) that validates the hit by name; deprecate `find_package_by_name`.
- **SON-12 + SON-V-02** (`index/fetch.rs:416,427,454,512-517`, also `health.rs:72`), per D7: query archweb with the capitalized repo names it accepts (`Core`, `Extra`, `Multilib`), treat `"valid": false` as `Err` naming the repo and URL, read through `http::read_bounded_response_text`, and cap `num_pages`. Test with wiremock fixtures of both observed responses (`valid:false` + empty, `valid:true` + results); needs a crate-private URL seam.
- **SON-10** (`index/query.rs:76-77`): hoist the query lowercase; only alongside other work in the file.

### Wave 6: HTTP client, rate limiting and health

- **SOL-05 + SOL-06** (`client.rs`, the four `perform_*_request` helpers in `aur/{search,info,comments,pkgbuild}.rs`): call `reset_archlinux_backoff()` only after a successful status; on 429 (and 503 with header) call `increase_archlinux_backoff(retry_after)`; retry loop sleeps for the larger of policy delay and limiter backoff; record the limiter timestamp after the sleep (same pattern in `aur/pkgbuild.rs:72-101`). Decide which statuses raise backoff and whether jitter applies at base delay, because after the fix Pacsea bursts get noticeably slower. The limiter is a process-global static: tests must reset it.
- **SOL-16** (`aur/pkgbuild.rs:158`): remove the per-request timeout override; per D5.
- **SOL-14 + SOL-15** (`health.rs`): private `check_health_at(client, url, timeout)` seam; bounded body; latency after body; body timeout → `Timeout`.

### Wave 7: cache correctness (opt-in feature, inactive for Pacsea)

Do SOL-03 first; SOL-17's disk half needs its stored key.

- **SOL-03** (`cache/disk.rs`): store the full key in `DiskCacheEntry` (`#[serde(default)] key: Option<String>`; mismatch or missing = miss) and make filenames injective (`_XX` escaping, including `_`). Keep `.json` and the four subdirectories. Existing cache files become misses once; say so in CHANGELOG.
- **SOL-17** (`client.rs:833-837`, `cache/*`): remove single and batched `info:` keys for the package (memory: exact key parse; disk: by stored key, or clear `info/` until SOL-03 lands).
- **SOL-08**: unique temp names via `create_new` (pid + counter/random), keep `.tmp` so `clear()` sweeps leftovers. Do not promote `tempfile` to a normal dependency.
- **SOL-09**: promote with the entry's remaining TTL via a private disk lookup.
- **SOL-10**: reachable cleanup with a cheap mtime pre-check or a sweep every N writes, not a full parse at `build()`. Configurable budget needs a separate options type (`CacheConfig` cannot grow).
- **SOL-18**: propagate disk errors from `CacheWrapper::invalidate`/`clear` (already documented); `NotFound` = success; optional additive `try_*` on the chainable invalidator, no deprecation.
- **SOL-11** (defer): at minimum drop the request permit before the cache write.

### Wave 8: AUR comments and news extraction

- **SOL-V-02 + SOL-19** (`aur/comments.rs:223,321-326,378-397`): decide pinned status from document structure (headers in document order, switch at the "Latest Comments" heading) and collect content divs by id in one pass. Exact-output fixture tests, no wall-clock assertions.
- **SOL-V-03** (`news/article.rs:234-266`): remember that no `-->` remains after the first failed search.

### Wave 9: API hygiene for future growth (0.4.0)

- **SON-13** (`types/index.rs`, `types/install.rs`): constructors and `with_*` methods for `OfficialPackage`, `OfficialIndex`, `InstallOptions`, `AurPackage`, `SecurityAdvisory`; `InstallOptions` ones must be `const fn` (Pacsea builds it in a `const fn`). Compile test building each type through constructors only. `#[non_exhaustive]` itself waits for a breaking release.
- **SON-07**: the new error type from wave 3; `ArchToolkitError` unchanged until a breaking release.
- **SON-17**: `pub use reqwest;` behind `any(feature = "aur", feature = "index", feature = "news")`. Reject trait/closure abstractions.
- **SOL-20**: optional `try_with_env`/`try_from_env`, or just a `tracing::warn!` for set-but-unparsable variables. No deprecation.

### Wave 10: replace `chrono` (D8)

- chrono is used only inside `aur/comments.rs` (`DateTime`, `Local`, `NaiveDate`, `NaiveDateTime`; local-time formatting of comment dates, `%Z` handling near `:499-503`) and `news/date.rs` (RFC 2822, RFC 3339 and several `strftime`-style formats at `:32-92`). No public type or signature exposes it, so the swap is not an API change.
- Pick the replacement in the plan (`jiff` handles local time zones and RFC 2822/3339 directly; `time` needs the `local-offset` feature, which is unsound-prone on multithreaded Unix and returns errors there). Check MSRV 1.91 and that the crate is maintained and pinned in `Cargo.lock`.
- Output must stay identical: build golden tests from the **current** chrono output on a corpus of real feed dates, advisory dates and AUR comment timestamps before switching, and run them with a fixed `TZ`. Include the SOL-01 non-ASCII cases (wave 1 fix must still hold).
- Update the `aur` and `news` feature lists in `Cargo.toml`; then remove the chrono allow-list entry from the audit gate.

### Wave 11: Pacsea migration to 0.4.0 (D6)

Done in the Pacsea repository, in the same effort as the release. It is the end-to-end check that the deprecations and behavior changes are usable.

- Bump `arch-toolkit = "=0.4.0"` and fix every deprecation error under Pacsea's `cargo clippy --all-targets --all-features -- -D warnings`; replace calls, do not `allow` them. Known sites: see the deprecation inventory below.
- Behavior changes Pacsea must handle:
  - D2: AUR "too many results" and other RPC errors now arrive as `Err`; replace the "check the network" message (`integrations/arch_toolkit/aur.rs:37`) with the server's message.
  - D3: reverse-dependency analysis can now return `Err` instead of "0 dependents"; make the UI show "could not determine" rather than "safe to remove".
  - D4: switch the index refresh (`integrations/arch_toolkit/index.rs:39-46`) to the new fetch API so `repos.conf` entries not yet in `pacman.conf` no longer fail the whole refresh; check that result order now follows `pacman.conf`.
  - D9 and AST-02/04: the sandbox tab (`ui/modals/preflight/tabs/sandbox.rs:523`) will show foreign deps and full `pkgver-pkgrel` versions, and provided deps without constraint as satisfied; adjust display if needed.
  - AST-03: version answers change where Pacsea uses `version_satisfies`.
  - SON-13: replace struct literals with the new constructors (`InstallOptions` inside a `const fn`).
- Run Pacsea's full local check suite before the release is tagged.

## Deprecation inventory

New public items the waves introduce and the items they deprecate. `since = "0.4.0"` (D6). Wave 11 migrates every listed Pacsea site. Each deprecated item needs `#[allow(deprecated)]` on its named `pub use` lines and a CHANGELOG migration hint.

| Wave | New API | Deprecates | Pacsea call sites to migrate |
| --- | --- | --- | --- |
| 2 | `deps::get_installed_full_version`, `get_installed_full_versions`, available-version counterpart | pkgrel-stripping `get_installed_version(s)` and counterpart | `integrations/arch_toolkit/deps.rs` |
| 3 | `index::fetch_official_index_with` (+ async), `IndexFetchOptions`, result type, new error type, `OfficialIndex::from_packages` | `fetch_official_index(_async)`, `fetch_official_index_for_repos(_async)` | `integrations/arch_toolkit/index.rs:39-46` |
| 3 | `index::try_refresh_installed_cache`, `try_refresh_explicit_cache` (+ async) | the four `refresh_*_cache` functions, `index::get_installed_packages` | none found |
| 3 | `index::try_spawn_index_refresh` (opt. `spawn_index_refresh_on`) | nothing | none |
| 3 (opt.) | `ReverseDependencyAnalyzer::analyze_with_diagnostics` | nothing | none |
| 4 | `deps::parse_srcinfo_deps_for`, `parse_pkgbuild_deps_for` | nothing (aggregate parsers stay) | optional switch |
| 5 | `OfficialIndex::get` (strict lookup) | `find_package_by_name` | none found |
| 5 (opt.) | `DependencyGraph::render_tree_with_limits` | nothing | none |
| 9 | constructors / `const fn` builders on public structs | nothing yet | struct literals in `integrations/arch_toolkit/index.rs:182,220`, `install.rs:151`, `sources/details.rs:503`, tests in `aur.rs:243`, `news.rs:160` |
| 9 (opt.) | `ArchClientBuilder::try_with_env` | nothing | none |

## What was checked and found sound

So plans do not re-audit these (details in each finder file's "checked, no issue found" list and the verify files):

- Byte slicing in `news/arch.rs`, `news/advisories.rs`, `aur/comments.rs` uses `find`/`rfind` offsets and is char-boundary safe; SOL-01 and SOL-02 are the only instances of that bug class in scope.
- `is_archlinux_url` (`client.rs:205-207`) is a substring test but only applied to hard-coded URLs inside the crate; a weak public helper, not a reachable defect.
- `reqwest` is already part of the public API through `ArchToolkitError::Network(reqwest::Error)`, so a reqwest major bump is breaking regardless of SON-17.
- 9 of the 16 lock advisories are in crates never compiled on Linux (`quinn-*` via reqwest's unused `http3`, `webpki-root-certs` wasm32-only, `chacha20`); `rustix` is dev-only.
