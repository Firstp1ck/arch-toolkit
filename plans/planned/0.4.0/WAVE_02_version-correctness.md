# Wave 2: version-correct dependency satisfaction

Plan for the arch-toolkit 0.4.0 work. Inputs: `plans/planned/IMPROVEMENT_FINDINGS_2026-11.md` (wave 2, D1, D6, D9), `verify-astra-opus.md` / `verify-sol-fable.md` entries, the repro tests under `/mnt/SSD_NVME_4TB/Development/Reviews/arch-toolkit-improvements-2026-11-29/repro/`, source at `1880a32`, Pacsea at `/mnt/SSD_NVME_4TB/GitHub/pacsea` (pins `=0.3.0`), and the wave 0 and wave 1 plans in this directory.

## 1. Goal

arch-toolkit answers "is this dependency satisfied?" in ways pacman does not agree with. Its version comparator disagrees with `vercmp` on common inputs (`1.0rc2` is treated as newer than `1.0rc10`). Installed versions lose their pkgrel, so `>=1.2-2` passes against an installed `1.2-1`. Virtual dependencies are checked by asking which package owns a *file* of that name, so `true` counts as installed (coreutils owns `/usr/bin/true`) and a real provide such as `rust-nightly` does not. Versioned conflicts (`foo<1`) count as unconditional, contradictory requirements (`bar>=2` and `bar<2`) are merged silently by input order, the sandbox hides foreign packages before their versions are checked, and the official package detail drops the epoch. After this wave, every comparison follows libalpm (`alpm_pkg_vercmp`), satisfaction of installed or provided deps comes from pacman itself (`pacman -T`), versions carry epoch and pkgrel, and contradictions show up as conflicts. Signatures stay as they are; the pkgrel-stripping query functions are deprecated in favor of full-version replacements.

## 2. Scope

| ID | Sev | Change |
| --- | --- | --- |
| AST-03 | high | Port alpm `rpmvercmp` + `parseEVR` into `deps/version.rs`; `compare_versions`/`version_satisfies` fixed in place (D1). |
| AST-04 | high | Add `get_installed_full_version(s)` and `get_available_full_version`; deprecate the three stripping functions; switch `determine_status` and the sandbox to the full versions. |
| AST-02 | high | Replace the `pacman -Qqo` file-owner probe with batched `pacman -T -- <spec>…`; unversioned installed-or-provided deps get `version_satisfied = true`; `determine_status` never reports `Installed` for an unchecked constraint. |
| AST-13 | medium | `DependencyResolver::resolve` compares versioned conflicts with the installed (or root) version; public name-only parsers unchanged. |
| AST-14 | medium | `resolve` keeps every requirement per dependency and reports an empty intersection as `DependencyStatus::Conflict`. |
| AST-11 | medium | D9: remove the foreign-package skip in `sandbox` analysis. |
| SOL-13 | medium | `aur/official.rs`: prefix `{epoch}:` to the version when the API row has a positive epoch. |

**Non-goals**

- No subprocess deadline/output cap (AST-16), no `-Qi` snapshot (AST-15), no repository inference (AST-18), no `include_*` handling (AST-21): wave 5. Wave 2 adds one new subprocess kind (`pacman -T`) using the existing `Command` + `.output()` style; wave 5 moves it into its runner.
- No `-Qi` failure classification (AST-05, wave 3), no PKGBUILD/SRCINFO lexer or split-package projection (wave 4).
- No conflict detection through *provides* of installed packages (alpm also checks those). `resolve` keeps name-based conflict matching plus the new version check. Reason: `pacman -T` would report a package that provides and conflicts the same name (`foo-git` provides+conflicts `foo`) as conflicting with itself on reinstall, and alpm's replace logic is out of scope.
- `parse_srcinfo_conflicts`, `parse_pkgbuild_conflicts`, `parse_pacman_si_conflicts` and `SrcinfoData.conflicts` keep returning names only. `srcinfo.rs:165-213` needs no change: nothing in the crate makes a conflict decision from it (the graph keeps full specs in its private `SrcinfoPackage.conflicts`, `srcinfo.rs:256`, and already checks versions at `graph.rs:940-967`).
- `extract_major_component` and `is_major_version_bump` keep their current behavior (they do not call `compare_versions`); see 6.1.
- No change to `DependencyGraph` code beyond one visibility change (6.6).

## 3. Decisions applied

- **D1 (AST-03), fix in place.** `compare_versions` rustdoc already promises "matching libalpm/pacman dependency semantics" (`version.rs:127-129`). The body is replaced; the two unit tests asserting `1.0 == 1.0.0` and several more (list in 7.1) change to the `vercmp` answer. CHANGELOG "Fixed" with the vercmp pairs.
- **D6.** All deprecations use `since = "0.4.0"`. Pacsea migrates in wave 11.
- **D9 (AST-11).** Foreign packages are evaluated like every other dependency, including version constraints. This overrides the verifier's narrower "keep skipping satisfied foreign entries" suggestion: a foreign entry with a satisfied constraint now appears as a satisfied delta.
- **Ground rule 4.** AST-02/AST-13/AST-14/SOL-13 restore what docs promise (`DependencyDelta` doc at `types/sandbox.rs:16-17`, `DependencyStatus::Conflict` "Conflicts with existing packages", `OfficialPackage.version` full version) and are fixed in place. AST-04 changes documented behavior ("Strips revision suffix", `query.rs:279-281`), so it is additive + deprecation.

Settled here (no maintainer input needed):

- **`determine_status` with an unconfirmed constraint.** When the dependency is present (caller sets or `pacman -T name`) but the constraint is not confirmed by either the installed full version or `pacman -T name<req>`, the result is `ToUpgrade { current: <full installed version, or "installed" when no package of that exact name is installed>, required: <req> }`. It is never `Installed`. `"installed"` is the placeholder the function already uses (`resolve.rs:113,123`), so no new display string is introduced.
- **Provided-only, satisfied.** `Installed { version: "installed" }` stays the placeholder when only a provider satisfies the dep (pacman confirmed it; the provider's version is not the dep's version).
- **Conflict with unknown version stays conservative.** A versioned conflict whose target version cannot be read is still reported, as today.
- **AST-14 `version_req`.** Left exactly as `merge_dependency` computes it (no display churn). The full requirement set goes into the `Conflict` reason.
- **`pacman -T` lives in a new private file** `src/deps/deptest.rs`, so waves 3 and 5 have fewer conflicting hunks in `query.rs`.

OPEN items: none blocking. One judgment call for wave 11 is listed in 5 (Pacsea's "update available" check).

## 4. Public API changes

### 4.1 New functions (`src/deps/query.rs`, feature `deps`)

```rust
/// What: Retrieve the full locally installed version (`[epoch:]pkgver-pkgrel`) of a package.
/// Inputs: `name`: package to query via `pacman -Q -- name`.
/// Output: `Ok(version)` exactly as pacman prints it, e.g. `1:2.0-3`.
/// Details: same errors and guards as the deprecated `get_installed_version`
///   (option-like name → `PackageNotFound` without a subprocess, wave 1); no pkgrel stripping.
/// # Errors
/// - `PackageNotFound` when pacman reports the package as not installed (or the name starts with `-`).
/// - `Parse` when pacman cannot be run or its output has no version.
pub fn get_installed_full_version(name: &str) -> Result<String>;

/// What: Full versions of all installed packages from one `pacman -Q` call.
/// Output: name → `[epoch:]pkgver-pkgrel`; empty map on failure (graceful degradation).
#[must_use]
pub fn get_installed_full_versions() -> HashMap<String, String>;

/// What: Full repository version (`[epoch:]pkgver-pkgrel`) from `pacman -Si -- name`.
/// Output: `Some(version)` or `None` when not found / pacman unavailable / option-like name.
#[must_use]
pub fn get_available_full_version(name: &str) -> Option<String>;
```

Each gets full What/Inputs/Output/Details rustdoc with a `no_run` example. Re-export in `src/deps/mod.rs` inside the existing `pub use query::{…}` list. Not added to `prelude.rs` or `lib.rs` (the old ones are not there either).

### 4.2 Deprecations (exact text)

```rust
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::deps::get_installed_full_version` instead; this function strips the pkgrel, so requirements such as `>=1.2-2` cannot be checked against its result"
)]
pub fn get_installed_version(name: &str) -> Result<String>;

#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::deps::get_installed_full_versions` instead; this function strips the pkgrel, so requirements such as `>=1.2-2` cannot be checked against its values"
)]
pub fn get_installed_versions() -> HashMap<String, String>;

#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::deps::get_available_full_version` instead; this function strips the pkgrel, so pkgrel-only updates are invisible"
)]
pub fn get_available_version(name: &str) -> Option<String>;
```

Old bodies delegate to the new functions and then apply the **unchanged** legacy strip `version.split('-').next().unwrap_or(version)` (`query.rs:321,376,491`), so their output stays byte-identical. Keep their rustdoc "Details" and add a line "Deprecated since 0.4.0: …". Replace their rustdoc examples with the replacement call (doctests do not warn, AGENTS.md).

Re-export: in `src/deps/mod.rs` move the three names out of the main `pub use query::{…}` list into

```rust
#[allow(deprecated)]
pub use query::{get_available_version, get_installed_version, get_installed_versions};
```

No other re-export of these exists (`prelude.rs:127-131` and `lib.rs:250-253` do not list them; checked).

### 4.3 Unchanged signatures, changed behavior (in place)

`compare_versions`, `version_satisfies`, `is_package_installed_or_provided`, `determine_status`, `DependencyResolver::resolve`, `sandbox::analyze_dependencies`, `analyze_pkgbuild`, `analyze_srcinfo`, `aur::fetch_arch_package_detail` / `fetch_official_package_detail_from`. See 5.

### 4.4 Crate-private additions

- `src/deps/deptest.rs` (new, `mod deptest;` in `deps/mod.rs`): `pub(crate) struct DepTest`, `pub(crate) fn run_deptest(specs: &[String]) -> DepTest`, `DepTest::satisfied(&self, spec) -> Option<bool>` (6.3). Because `deptest` is a private module, `deps/mod.rs` also adds the internal re-export `pub(crate) use deptest::{DepTest, run_deptest};`. Inside `deps` and in `sandbox/analyze.rs`, import them as `crate::deps::{DepTest, run_deptest}`. This adds nothing to the public API; the standalone `--no-default-features --features sandbox` check in 8 covers the import.
- `src/deps/version.rs`: `pub(super) fn rpmvercmp` (called by `graph::bound_key_cmp`, a sibling module; W02-R2-3) and private `parse_evr`.
- `src/deps/parse.rs`: `pub(crate) fn parse_pacman_si_conflict_specs(text) -> Vec<String>`.
- `src/deps/resolve.rs`: private `fetch_package_conflict_specs`, `conflict_applies`, `mark_incompatible_requirements`.
- `src/deps/graph.rs`: `intersect_requirement` becomes `pub(super)`; private `bound_key_cmp`, `split_release` and a corrected `update_lower`/`update_upper`/`range_is_valid` (6.6 step 1).

The three wave-0 `cargo semver-checks check-release --release-type minor` invocations (8) must report only additions (three functions) and deprecations, no major change.

## 5. Behavior changes without compiler signal

| Change | Who sees it | CHANGELOG |
| --- | --- | --- |
| `compare_versions`/`version_satisfies` follow `vercmp`: `1.0 < 1.0.0`, `1.0rc2 < 1.0rc10`, `1_a == 1.a`, `1.0-1.1 == 1.0`, `1.a < 1.1`, `1..0 > 1.0`, `1.0~rc1 > 1.0`, huge numeric runs and epochs no longer overflow. Also changes graph provider selection and range checks (`graph.rs:370,432,455,478,951,964`). | Pacsea `logic::deps::version_satisfies` (wrapper at `integrations/arch_toolkit/deps.rs:157`); any caller comparing versions. Pacsea's own `logic/preflight/version.rs` and `announcements.rs` comparators are separate and unaffected. | Fixed |
| `is_package_installed_or_provided` asks `pacman -T -- name` instead of `pacman -Qqo -- name`: file names (`true`, `/usr/bin/foo`) no longer count; real provides do. | Pacsea `logic::deps::is_installed_or_provided`, sandbox tab, resolver | Fixed |
| `determine_status` never returns `Installed` for a version requirement it could not confirm; returns `ToUpgrade { current, required }` instead. `Installed{version}`, `ToUpgrade{current, required}` now carry full `[epoch:]pkgver-pkgrel` (`1.2-1`, not `1.2`). | Pacsea preflight deps tab via `DependencyResolver` | Fixed + Changed |
| Sandbox: `DependencyDelta.installed_version` carries the full version; unversioned installed-or-provided deps have `version_satisfied = true` (as the type doc says); provided deps with a constraint are checked by `pacman -T`; foreign installed packages now appear (D9). One fewer subprocess (`-Qqm` dropped), one batched `-T` added. | Pacsea sandbox tab `ui/modals/preflight/tabs/sandbox.rs:523` (✓/⚠ icon): provided deps flip ⚠→✓, foreign deps appear, versions show `-pkgrel`. | Fixed + Changed |
| `resolve`: a conflict `foo<1` with installed `foo 1.2-1` is no longer reported; `foo<2` still is. Same for a root package of known version. | Pacsea preflight conflicts | Fixed |
| `resolve`: two parents requiring `bar>=2` and `bar<2` mark `bar` as `Conflict { reason: "Incompatible version requirements: >=2 (r1), <2 (r2)" }` and add `bar` to `DependencyResolution.conflicts`, independent of input order. | Pacsea preflight | Fixed |
| Official package detail version includes the epoch: `2:1.0-1` instead of `1.0-1`. | Pacsea `sources/details.rs:518-525` copies it into details | Fixed |

**Wave 11 notes (Pacsea call sites to migrate):**

- `src/integrations/arch_toolkit/deps.rs:142` `arch_toolkit::deps::get_installed_version(name)` → `get_installed_full_version(name)` (deprecation error under `-D warnings`).
- That wrapper feeds `logic::deps::get_installed_version` (`src/logic/deps.rs:139`), used at `src/events/install/mod.rs:514`, `src/events/preflight/keys/command_keys.rs:274`, `src/events/search/preflight_helpers.rs:243`. Each compares `item.version.split('-').next()` with the stripped installed version, so a pkgrel-only update (`1.2-1` → `1.2-2`) is not detected. Recommended: compare the full `item.version` with the full installed version (`compare_versions(&item.version, &installed) == Ordering::Greater`, or `!=` to keep the current "any difference" semantics) and drop the local strip. Minimal alternative: keep semantics by stripping in Pacsea. Wave 11 decides; recommended default is the full comparison with `!=`.
- `get_installed_versions` and `get_available_version`: no Pacsea call site found (`grep -rn` over `pacsea/src`).
- Sandbox tab (`ui/modals/preflight/tabs/sandbox.rs:517-536`): check the display with foreign deps, `-pkgrel` versions and provided deps now shown ✓.
- `sources/details.rs:518-525`: versions now contain `epoch:`; check any display/parse there.

## 6. Implementation steps

Order inside the wave: 6.1 (AST-03) → 6.2 (AST-04) → 6.3/6.4 (AST-02) → 6.5 (AST-13) → 6.6 (AST-14) → 6.7 (AST-11, sandbox) → 6.8 (SOL-13). Write each finding's failing test (section 7) before its fix and run it red first (AGENTS.md bug-fix rule). Every new item gets What/Inputs/Output/Details rustdoc; keep each function's cyclomatic and data-flow complexity under 25 and under 150 lines.

### 6.1 AST-03: alpm comparator (`src/deps/version.rs`)

Reference semantics: pacman `lib/libalpm/version.c` (`parseEVR`, `rpmvercmp`, `alpm_pkg_vercmp`), pacman 7.1.0 on this host. The port below was prototyped (`/mnt/SSD_NVME_4TB/Development/Scratch/atk-plan-wave2/port.rs`) and agreed with host `vercmp` on 5,500 pairs (4,000 random strings over `0 1 2 3 9 a b z . _ - : + ~ ä rc alpha beta 00 10` plus 1,500 pairs of real installed versions): `checked=5500 mismatches=0`.

1. Delete `compare_version_components` and its use. Keep `split_epoch`, `split_pkgrel`, `normalize_version` unchanged: they only serve `extract_major_component`/`is_major_version_bump`, which do not compare versions and keep their outputs (their tests at `version.rs:446-482` stay green).
2. Add `fn parse_evr(version: &str) -> (&str, &str, Option<&str>)` (epoch, version, release):
   - Count leading ASCII digits. If the next byte is `:`, epoch = those digits (or `"0"` if none) and the rest follows the `:`; otherwise epoch = `"0"` and the whole string is the rest. Only a colon directly after a run of digits (possibly empty) is an epoch separator: `a:1.0` has epoch 0 and version `a:1.0`; `:1.0` has epoch `"0"`.
   - Release: split the rest at its **last** `-`. `1-2-3` → version `1-2`, release `3`; `1.0-` → release `""` (present, empty); no `-` → `None`.
   - The epoch stays a string and is compared with `rpmvercmp`, so `99999999999999999999:1` works (today `parse::<u64>` fails and the epoch silently becomes 0).
3. Add `pub(super) fn rpmvercmp(a: &[u8], b: &[u8]) -> Ordering` (`pub(super)` so `deps::graph` can compare two releases; not public API), byte-wise with ASCII classes (`is_ascii_alphanumeric`, `is_ascii_digit`, `is_ascii_alphabetic`; C `isalnum` in pacman's locale treats bytes ≥ 0x80 as separators, confirmed by `vercmp 1ä0 1.0 = 1`):
   1. Equal byte strings → `Equal`.
   2. Indices `one`, `two` (segment starts) and `ptr1`, `ptr2` (end of previous segment), all starting at 0. Loop while both have bytes left:
      - Skip non-alphanumeric bytes on each side. If either side is exhausted, break.
      - If the skipped separator lengths differ (`one - ptr1` vs `two - ptr2`), the longer separator wins (`1..0 > 1.0`).
      - If `a[one]` is a digit, take the maximal digit run on both sides; else the maximal alpha run on both sides.
      - If `b`'s run is empty (types differ): numeric side wins, i.e. `Greater` if this segment is numeric, else `Less`.
      - Numeric: strip leading `0`s on both; the longer run wins; then compare bytes. Alpha: compare bytes. Non-equal → return. (No integer parsing, so no overflow.)
      - Advance `one`/`two` to the run ends.
   3. After the loop: both exhausted → `Equal`. Otherwise "final showdown": `Less` if (`a` exhausted and `b`'s next byte is not alphabetic) or `a`'s next byte is alphabetic; else `Greater`. So `1.0rc < 1.0`, `1.0.rc > 1.0`, `1.0 > 1.0rc1`, `1.0+ > 1.0`.
4. `compare_versions(a, b)`: equal strings → `Equal`; parse both; `rpmvercmp(epoch)`, then `rpmvercmp(version)`, then `rpmvercmp(release)` only when **both** releases are `Some`. Update its rustdoc Details: "Port of libalpm `alpm_pkg_vercmp`: epoch, then version, then pkgrel only when both have one; segments compared like `rpmvercmp`, separators collapse but their length counts; numeric beats alpha; leading zeros ignored." Keep the existing doctest lines (both still hold).
5. `version_satisfies`: operator parsing unchanged. An empty version after the operator now compares against `""` like alpm (`pacman -T 'pacman>='` exits 0; `version_satisfies("1.0", ">=")` → `true`, `"<"` → `false`); add a rustdoc line. Update rustdoc Details to say it uses the alpm comparator.
6. Module doc (`version.rs:1-5`): replace "while preserving the resolver's existing pkgver segmentation" with "using a port of libalpm's `rpmvercmp`".
7. Complexity: `rpmvercmp` is the only risk. Split it into `rpmvercmp` (loop) + `fn compare_segment(a_run, b_run, numeric) -> Ordering` + `fn final_showdown(rest_a, rest_b) -> Ordering` to stay well under 25.
8. Examples: `examples/version_example.rs` prints ✓/✗ against hard-coded expectations, several already wrong today. Set every expectation to the `vercmp` result (table in 7.1; for the 14-line comment "Pkgrel is normalized" replace with "pkgrel compared only when both sides have one"): `("1.0","1.0.0")` Less, `("1.2.3-1","1.2.3-2")` Less, `("1.2.3-10","1.2.3-2")` Greater, `("1","1.0")` Less, `("1.0","1.0.0.0")` Less; unchanged: `("1.2.3-1","1.2.3")` Equal, `("2.0.0-1","1.9.9-5")` Greater, `("1.2.3rc1","1.2.3rc2")` Less, `("10.0.0","9.99.99")` Greater, `("0.1.0","0.0.9")` Greater. `examples/deps_example.rs:206` label "(pkgrel normalized)" → "(pkgrel compared)".

Caller drift check (done while planning; implementer re-runs `grep -rn 'compare_versions\|version_satisfies\|is_major_version_bump\|extract_major_component' src tests examples`):

- `src/deps/graph.rs:370` (versioned provides), `:432`, `:455` (`update_lower`/`update_upper`), `:478` (`range_is_valid`), `:951`, `:964` (conflict matching): all intended to follow alpm; they now do.
- `src/deps/resolve.rs:78` (`determine_status`), `src/sandbox/analyze.rs:241`: rewritten in 6.4/6.7.
- `is_major_version_bump` / `extract_major_component`: no caller in `src/` or `tests/`; examples only; behavior unchanged. Pacsea uses its own `logic/preflight/version.rs` copies.
- Pacsea: only `version_satisfies` through `integrations/arch_toolkit/deps.rs:157` → `logic/deps.rs:155`; search for its callers in wave 11 (none outside the wrapper found by `grep -rn 'version_satisfies(' src`).

### 6.2 AST-04: full versions (`src/deps/query.rs`)

1. Add `get_installed_full_version`: the current body of `get_installed_version` (`query.rs:298-329`) including wave 1's `is_option_like` guard and `--`, minus the strip line `:321`. Return `version.trim()` after the first space.
2. `get_installed_version` (deprecated): `get_installed_full_version(name).map(|version| strip_pkgrel_legacy(&version))`, where private `fn strip_pkgrel_legacy(version: &str) -> String { version.split('-').next().unwrap_or(version).to_string() }` reproduces `:321/:376/:491` exactly.
3. Same split for `get_installed_full_versions` (body of `:358-391` minus `:376`) / `get_installed_versions` (maps values through the legacy strip), and `get_available_full_version` (body of `:469-496` minus `:491`, keeps wave 1's guard and `-Si --`) / `get_available_version`.
4. Internal callers switch to the new functions: `resolve.rs:10,76,88,102,105,121` and `sandbox/analyze.rs:7,162`. Nothing in the crate may call the deprecated functions except their own tests (`query.rs:623,633`, mark `#[allow(deprecated)]` on those test fns) and the delegation.
5. Examples `examples/query_example.rs:24,113,136,159-160,264-265,301-302,318-319` and `examples/deps_example.rs:95-96,275,280`: switch to the full-version functions (they compile under `clippy --all-targets -D warnings`, so deprecated calls would fail the gate). Adjust printed labels.
6. Update the module doc (`query.rs:1-5`) to mention `pacman -T` (6.3) and the full-version functions.

### 6.3 AST-02 part 1: `pacman -T` helper (`src/deps/deptest.rs`, new)

`pacman -T` contract, verified on this host (pacman 7.1.0, `LC_ALL=C`), matching pacman's `src/pacman/deptest.c` (loops targets through `alpm_find_satisfier` on the local DB, prints each unsatisfied target verbatim, returns 127 if any, else 0):

| Command | Exit | Stdout |
| --- | --- | --- |
| `pacman -T -- pacman` | 0 | empty |
| `pacman -T -- true` | 127 | `true` |
| `pacman -T -- rust-nightly` (provided on this host) | 0 | empty |
| `pacman -T -- 'pacman>=99' glibc true nope-xyz` | 127 | `pacman>=99`, `true`, `nope-xyz` (input order, verbatim) |
| `pacman -T -- 'glibc>=2' 'glibc<2'` | 127 | `glibc<2` |
| `pacman -T -- pacman=7.1.0.r9.g54d9411` (no pkgrel; installed `…-4`) | 0 | empty |
| `pacman -T -- 'pacman>='` | 0 | empty |
| `pacman -T --` / `pacman -T` (no targets) | 0 | empty |
| `pacman -T -- ''` | 127 | one empty line |
| `pacman -T -- --help` | 127 | `--help` |
| `pacman -T --dbpath /nonexistent-xyz -- glibc` | 1 | error on stderr |
| `pacman -T --bogus-flag -- glibc` | 1 | error on stderr |

`-T` reads only the local DB, needs no root and takes no lock. An unversioned provide does not satisfy a versioned dep (alpm), which is what we want.

Implement:

```rust
/// What: Outcome of one batched `pacman -T` run over a set of dependency specs.
pub(crate) struct DepTest { answered: Option<HashSet<String>>, asked: HashSet<String> }

impl DepTest {
    /// `Some(true)` satisfied, `Some(false)` unsatisfied, `None` when the spec was not asked
    /// or pacman could not answer (callers then fall back to local data).
    pub(crate) fn satisfied(&self, spec: &str) -> Option<bool>;
}

/// What: Ask pacman which of `specs` are unsatisfied on the host, in batches.
pub(crate) fn run_deptest(specs: &[String]) -> DepTest;
```

Rules:

1. Build the operand list: dedupe and sort (`BTreeSet`) so argv is deterministic (fake-pacman `canned` keys depend on it). Drop specs that are empty, contain ASCII whitespace or control characters, or whose name part (`parse_dep_spec(spec).name`) is empty or `crate::cli_operands::is_option_like` (wave 1). Dropped specs are not "asked", so `satisfied` returns `None` for them; callers treat `None` per their fallback (6.4, 6.7), which for an option-like name ends as "not installed", matching wave 1's guard semantics.
2. Batch: start a new invocation when the chunk reaches 128 specs or 32 KiB of operand bytes. Linux limits are 2 MiB `ARG_MAX` (`getconf ARG_MAX` = 2097152 here) and 128 KiB per argument; 32 KiB leaves room for the environment. Typical runs are one invocation.
3. Each chunk: `Command::new("pacman").args(["-T", END_OF_OPTIONS]).args(chunk).env("LC_ALL","C").env("LANG","C")` with stdin null and piped stdout/stderr, `.output()` (same style as the other sites; wave 5 wraps it).
4. Exit 0 → nothing unsatisfied in this chunk. Exit 127 → each non-empty stdout line (trim trailing `\r`/whitespace) that equals an asked spec is unsatisfied; ignore other lines with `tracing::debug!`. Exit 127 with no matching line, any other exit code, termination by signal, or a spawn error → the whole `DepTest` is unanswered (`answered = None`). Log spawn `NotFound` at `debug!` ("pacman not available; dependency satisfaction falls back to local data") and other failures at `warn!` with status and stderr. Never panic, never `unwrap`.
5. Empty input → no subprocess, answered with an empty set.

### 6.4 AST-02 part 2: callers in `deps`

1. `is_package_installed_or_provided` (`query.rs:255-266`): keep the caller-set fast path. Replace `check_if_provided(name, installed)` with `run_deptest(&[name.to_string()]).satisfied(name).unwrap_or(false)`. Delete the private `check_if_provided` (`query.rs:188-227`, including wave 1's `-Qqo --` edit to it). Update the rustdoc: "Then asks `pacman -T` whether an installed package is named `name` or provides it (alpm dependency semantics). `pacman -Qqo` (file ownership) is no longer used." Keep the `installed` parameter unused-name style for the `S` hasher.
2. `get_provided_packages` stays as is (returns empty; doc unchanged).
3. `determine_status` (`resolve.rs:58-127`), new flow, split into helpers to stay under the complexity limit:
   ```text
   in_sets           = installed.contains(name) || provided.contains(name)
   installed_version = get_installed_full_version(name).ok()       // pacman -Q -- name, always first
   spec              = format!("{name}{version_req}")              // only when version_req non-empty
   local_ok          = version_req.is_empty()
                       || installed_version.is_some_and(|v| version_satisfies(v, version_req))
   ask               = [name if !in_sets && installed_version.is_none()]
                     + [spec if !local_ok]                         // a failing local version still asks -T:
                                                                   // another provider may satisfy the spec
   deptest           = run_deptest(&ask)                           // no subprocess when ask is empty
   present = in_sets || installed_version.is_some() || deptest.satisfied(name) == Some(true)
   if !present → ToInstall
   if !local_ok && deptest.satisfied(&spec) != Some(true)
       → ToUpgrade { current: installed_version.unwrap_or("installed"), required: version_req }
   if upgradable.contains(name) → ToUpgrade { current: installed_version.unwrap_or("installed"),
                                              required: get_available_full_version(name).unwrap_or("newer") }
   Installed { version: installed_version.unwrap_or("installed") }
   ```
   This keeps every existing outcome for already-correct inputs (installed, satisfied, upgradable), removes the drop-through to `Installed{"installed"}` for an unchecked constraint, and adds at most one `pacman -T` call. There is no `-T` call when local data already decides: an installed dep without a constraint, or an installed version that satisfies the constraint (test 7.2 regression asserts this). Note `spec` uses `parse_dep_spec`'s `version_req`, which already includes the operator (`">=1.2"`). Update the rustdoc Details to name `pacman -T` and the full-version functions.
4. `merge_dependency` (`resolve.rs:875-955`) calls `determine_status` and needs no further change.

### 6.5 AST-13: versioned conflicts (`src/deps/parse.rs`, `src/deps/resolve.rs`)

1. `parse.rs`: extract the field-locating part of `parse_pacman_si_conflicts` (`:268-312`, everything up to the "None" check) into private `fn conflicts_field_value(text: &str) -> Option<String>`. Add `pub(crate) fn parse_pacman_si_conflict_specs(text: &str) -> Vec<String>`: split the value on whitespace, keep `is_valid_package_token` tokens, dedupe by the full spec, keep order. Rewrite `parse_pacman_si_conflicts` as: specs → `parse_dep_spec(s).name` → dedupe by name, keep order. Same output for every input (existing tests `parse.rs:495-545` and doctest stay green; add the regression test in 7.4).
2. `resolve.rs`: rename the body of `fetch_package_conflicts` into private `fn fetch_package_conflict_specs(name, source) -> Vec<String>` that calls `parse_pacman_si_conflict_specs` at the four parse sites (`:763,781,803,823`), keeping wave 0's tail edit and wave 1's guard and `--`. Public `fetch_package_conflicts` = specs mapped to names, deduped in order (identical output).
3. In `DependencyResolver::resolve` (`resolve.rs:1141-1170`), iterate specs instead of names. For each `spec` → `parse_dep_spec` → `(conflict_name, conflict_req)`:
   ```rust
   /// Whether a parsed conflict applies to an installed package or a root of the transaction.
   fn conflict_applies(conflict_name, conflict_req, installed, roots: &[PackageRef]) -> bool
   ```
   - Installed: `installed.contains(conflict_name)` and (`conflict_req` empty, or `get_installed_full_version(conflict_name)` is `Err` (unknown → conservative true), or `version_satisfies(&v, conflict_req)`).
   - Root: some root `r.name == conflict_name` and (`conflict_req` empty, or `r.version` empty (unknown → true), or `version_satisfies(&r.version, conflict_req)`).
   The rest of the loop (push name into `conflicts`, synthetic `Dependency` with `version_req: String::new()` and reason `"Conflicts with {package.name}"`) is unchanged, so unversioned conflicts behave exactly as before.

### 6.6 AST-14: incompatible requirements (`src/deps/resolve.rs`, `src/deps/graph.rs`)

1. **Correct the interval algebra in `graph.rs` first** (W02-R1-1), then change `fn intersect_requirement` to `pub(super)`. Today `update_lower`/`update_upper` (`graph.rs:425-466`) break equal-bound ties by string equality, and `range_is_valid` (`:478`) treats a comparator-equal pair as one point. Both are wrong under alpm dependency semantics, where a requirement without pkgrel constrains only `[epoch:]pkgver` (`=1.0` is satisfied by `1.0-1` and `1.0-2`). Fix, without changing any public type (`DependencyVersionBound`/`DependencyConstraintRange` keep their fields):
   - Model each bound as a key in the totally ordered space of full versions `(epoch:pkgver, rel)`, where `rel` is the bound's pkgrel if the version string has one, and otherwise a sentinel derived from the bound's side and inclusiveness: lower inclusive (`>=p`, lower half of `=p`) → `-inf`; lower exclusive (`>p`) → `+inf`; upper inclusive (`<=p`, upper half of `=p`) → `+inf`; upper exclusive (`<p`) → `-inf`. So `>=p` means `x >= (p,-inf)`, `>p` means `x > (p,+inf)`, `<p` means `x < (p,-inf)`, `<=p` means `x <= (p,+inf)`, which is exactly alpm's pkgver-only comparison.
   - Private `fn split_release(version: &str) -> (&str, Option<&str>)`: split on the last `-` after the epoch, as the 6.1 port's `parse_evr` does (reuse it if it returns borrowed parts).
   - Private `fn bound_key_cmp(a: &DependencyVersionBound, a_lower: bool, b: &DependencyVersionBound, b_lower: bool) -> Ordering`: compare the `epoch:pkgver` parts with the 6.1 comparator (with no release on either side, so pkgrel cannot leak in); if not `Equal`, return it. Otherwise compare `rel` with order `-inf < Some(r) < +inf`, two `Some` values through the 6.1 `rpmvercmp`.
   - `update_lower`: replace when `bound_key_cmp(candidate, existing) == Greater`, or `Equal` with candidate exclusive and existing inclusive. `update_upper`: the same with `Less`. No string equality anywhere.
   - `range_is_valid`: `bound_key_cmp(lower, upper)`: `Less` → true, `Greater` → false, `Equal` → `lower.inclusive && upper.inclusive`.
   - Equal spellings (`1.001` vs `1.1`) compare `Equal`, so the result no longer depends on input order or spelling. This is a correctness fix that also affects `resolve_graph` range merging for those edge cases only; the existing graph tests must stay green unchanged (run them before and after; any change is a stop-and-report).
   - Keep each function under complexity 25 and give `split_release`/`bound_key_cmp` What/Inputs/Output/Details rustdoc.
2. In `resolve()`, add `let mut requirements: BTreeMap<String, Vec<(String, String)>>` (dep name → `(version_req, parent)`). In the `for dep in resolved_deps` loop (`:1250-1268`), push `(dep.version_req.clone(), package.name.clone())` when `version_req` is non-empty, before `merge_dependency`.
3. After the loop, before sorting, call private `fn mark_incompatible_requirements(deps: &mut HashMap<String, Dependency>, requirements: &BTreeMap<…>, conflicts: &mut Vec<String>)`:
   - For each dep with ≥ 2 distinct requirements: sort `(req, parent)` by parent then req; fold from `DependencyConstraintRange::default()` with `intersect_requirement`. A requirement that is malformed on its own (`intersect_requirement(&default, req)` is `None`) is skipped with `tracing::debug!`, so a garbage string cannot create a conflict.
   - **Release-less provides (W02-R2-1).** An empty full-version fold is not yet proof of a conflict: a versioned provide without pkgrel (`provides=bar=1.0`, compared as declared at `graph.rs:367`) satisfies `bar>=1.0-2` and `bar<=1.0-1` at once, because alpm ignores pkgrel when either operand lacks one (host: `v4l-utils` provides `libv4l=1.32.0`; `pacman -T -- 'libv4l>=1.32.0-2' 'libv4l<=1.32.0-1'` exits 0). So when the full fold hits `None`, run a second fold over the **release-less projection**: each requirement with its pkgrel stripped (`>=1.0-2` → `>=1.0`, operator kept), folded with the same `intersect_requirement`. A release-less candidate `p` satisfies `op q-r` exactly when it satisfies `op q`, so this second fold is the feasible set for release-less provides. Report a conflict only when **both** folds are empty. This never produces a false conflict; it can miss a conflict between full-release requirements on a name that no release-less provide actually satisfies, which is the conservative direction (the dependency is then reported as today).
   - If both folds are empty: unless the entry is already `Conflict`, set `status = Conflict { reason: format!("Incompatible version requirements: {}", list) }` with `list` = `">=2 (r1), <2 (r2)"` (sorted as above), and push the name to `conflicts` if absent. `version_req` stays as merged.
   - Iterating a `BTreeMap` keeps the order of `conflicts` deterministic.
4. Non-conflicting merges are untouched (no display churn).

### 6.7 AST-02 sandbox half + AST-11 (`src/sandbox/analyze.rs`)

1. `HostState` (`:148-166`): replace `foreign` with `deptest: DepTest`; `versions` now from `get_installed_full_versions()`. `fn query<S: BuildHasher>(categories: &[&[String]], installed, provided) -> Self` first reads `versions` (one `pacman -Q`), then collects, over all categories, (a) each name that is neither in the caller sets nor in `versions` and (b) each spec with a non-empty `version_req` that the local full version does not already satisfy (a failing local version is still queued, because another provider can satisfy it). It then runs `run_deptest` once on that shared set: zero subprocesses when the set is empty, otherwise one call per bounded chunk (6.3: 128 specs / 32 KiB), shared across categories. `build_info` passes the four arrays; `analyze_dependencies` passes its one array.
2. `analyze_with_host` per dep (`:217-250`):
   - `spec_only` = text before `": "` (as now, `:235-237`), `parsed = parse_dep_spec(spec_only)`, `pkg_name = extract_package_name(dep_spec)` (unchanged public helper).
   - `is_installed = installed.contains(&pkg_name) || provided.contains(&pkg_name) || host.versions.contains_key(&pkg_name) || host.deptest.satisfied(&pkg_name) == Some(true)` (the `-Q` snapshot proves presence, matching `determine_status`'s `installed_version.is_some()` branch; W02-R2-2).
   - **Remove** the foreign skip (`:222-225`, D9). Remove the `get_foreign_packages` import if unused.
   - `installed_version = is_installed.then(|| host.versions.get(&pkg_name).cloned()).flatten()` (full version).
   - `version_satisfied`: `false` if not installed; `true` if `version_req` is empty; else `installed_version.is_some_and(|v| version_satisfies(v, req)) || host.deptest.satisfied(&format!("{}{}", parsed.name, parsed.version_req)) == Some(true)`.
   - The `filter_map` becomes `map` (every spec yields a delta); `name` stays the full declared spec.
3. Rustdoc: `analyze_dependencies` (`:168-189`) Output "One `DependencyDelta` per spec"; replace the "Installed local packages are filtered out, matching Pacsea" bullet with "Foreign (AUR/local) installed packages are evaluated like any other dependency"; replace the `pacman -Qqo` and "two batched invocations" wording with "`pacman -Q` for versions and one batched `pacman -T` for provides and versioned constraints". Same for `analyze_with_host` (`:198-210`) and `HostState` docs ("revision suffix stripped" → full version).
4. The existing tests `membership` and `provided_counts_as_installed` (`:304-338`) keep passing: they use caller sets; make them hermetic in 7.6.

### 6.8 SOL-13: epoch in official package detail (`src/aur/official.rs:288-306`)

Add private `fn epoch_prefix(row: &serde_json::Value) -> String`: `row["epoch"]` as `u64` (JSON number) or as a string of ASCII digits parsed to `u64`; if the value is `> 0` return `"{epoch}:"`, else (0, absent, null, negative, float, other) `""`. Build `version` as today, then prefix it when `pkgver` is non-empty. An empty `pkgver` stays an empty version (no lone `2:`).

## 7. Tests

Hermetic rules (wave 0 contract, `src/test_support.rs` / `tests/common::fake_tools`): `FakeTools::canned(name, replies, fallback)` matches the space-joined argv **with standalone `--` removed**; `isolate_path()` sets `PATH` to the fake dir only and holds the per-binary lock; `invocations(name)` returns raw argv including `--`. Every test that spawns pacman (fake or real) holds the guard. No fixed temp paths, no network, run with `--test-threads=1`. The `pacman -T` fake replies with `FakeReply::new(127, "<unsatisfied specs, one per line>\n", "")` or `FakeReply::ok("")`. Keys for `-T` are the sorted, deduped spec list (6.3 rule 1), e.g. `"-T bar<2 bar>=2"`. Port the review repros from `repro/astra/verify_astra_{pure,fake,host}.rs` by replacing their global `fakebin` on `PATH` (and `fake_active()` checks) with per-test `FakeTools`.

Expected values come from host `vercmp`/`pacman -T` (recorded below and in 6.3), not from the new code.

### 7.1 AST-03 (unit, `src/deps/version.rs` tests)

Reference outputs, recorded 2026-11-30 with `vercmp` from pacman 7.1.0.r9.g54d9411-4 (`for p in …; do set -- $p; echo "$1 $2 $(vercmp "$1" "$2")"; done`):

```text
1.0 1.0.0 -1              1.0rc2 1.0rc10 -1          1_a 1.a 0
1.0-1.1 1.0 0             1.a 1.1 -1                 1.0a 1.0 -1
2.0rc1 2.0 -1             1.2-1 1.2-2 -1             1.2 1.2-2 0
1:1.0 2.0 1               1:1.0-1 1.0-99 1           2:1.0-1 1:99.0-9 1
0:1.0 1.0 0               1.2.3 1.2.3alpha 1         1.2.3alpha 1.2.3beta -1
1.2.3-10 1.2.4-1 -1       10.0.0 9.9.9 1             1.10.0 1.9.9 1
0 0.0.0 -1                1 1.0.0 -1                 1.2 1.2.0 -1
1.0~rc1 1.0 1             1.001 1.1 0                1.0.0001 1.0.1 0
00001 1 0                 1.0+git 1.0 1              1..0 1.0 1
1.0. 1.0 1                1.0alpha 1.0.a -1          1.0-1 1.0-1.1 -1
1.0 1.0-1 0               r100.abc r99.def 1         1:1.0 1:1.0-1 0
:1.0 1.0 0                a:1.0 1.0 -1               1.0-rc1 1.0 0
x.1 1.1 -1                1.0_1 1.0.1 0              2.0 1:1.0 -1
"" "" 0                   "" 1 -1                    1 "" 1
1.0.a 1.0 1               1.0rc 1.0 -1               1.0.rc 1.0 1
1.0 1.0rc1 1              1.0+ 1.0 1                 1: 1 1
1:1.0- 1:1.0 0            1.0- 1.0-1 -1              -1 1 -1
1-2-3 1-2-4 -1            1-2-3 1-3-3 -1             1.2-2 1.2 0
1:2 1:10 -1               01:1 1:1 0                 1.0-1 1.0-01 0
1.0-1.5 1.0-1.10 -1       1ä0 1.0 1                  1.0ä 1.0 1
99999999999999999999:1 1:1 1
123456789012345678901234567890 123456789012345678901234567891 -1
1.2.3-1 1.2.3-2 -1        1.2.3-10 1.2.3-2 1         1 1.0 -1
1.0 1.0.0.0 -1            0.1.0 0.0.9 1              10.0.0 9.99.99 1
```

Tests:

- `ast03_compare_versions_matches_vercmp_table`: the table above as a `const` slice; assert `compare_versions(a,b)` and `compare_versions(b,a) == reverse`. Port of `verify_astra_pure.rs::ast03_compare_versions_vs_host_vercmp`, made pure.
- `ast03_version_satisfies_operators`: for `("1.0rc2","1.0rc10")`: `>=` false, `>` false, `<` true, `<=` true, `=` false; for `("1.2-1","1.2")`: `=` true, `>=` true, `<` false; `("1.2-1", ">=1.2-2")` false; `("1.0", ">=")` true and `("1.0", "<")` false (alpm, `pacman -T 'pacman>='` exit 0).
- `ast03_no_overflow_on_long_numbers`: the 30-digit pair and the 20-digit epoch from the table.
- Optional, `#[ignore]`d host test `ast03_matches_host_vercmp_random` that runs `/usr/bin/vercmp` when present on a seeded random corpus (documents how the 5,500-pair check was done); not part of the default run.

Existing tests that assert old answers and must change (the scratch run in 8 confirms the full list): `test_compare_versions_missing_segments` (`version.rs:321-327`: `1.0` vs `1.0.0` → Less, `1.2` vs `1.2.0` → Less, `1` vs `1.0.0` → Less; `1.2 < 1.2.1` unchanged), `test_compare_versions_edge_cases` (`:383`: `0` vs `0.0.0` → Less; `""` vs `""` Equal unchanged), `test_version_satisfies_equal` (`:417`: `version_satisfies("1.5.0", "=1.5")` → `false`, vercmp `1.5.0 1.5` = 1). Rewrite each assertion to the vercmp value with a comment citing the table; do not delete them.

### 7.2 AST-04 (`tests/deps_integration.rs`, fake pacman)

- `ast04_full_version_keeps_pkgrel`: fake `-Q foo` → `foo 1.2-1`, `-Q` → `foo 1.2-1\nbar 1:2.0-3\n`, `-Si foo` → `…Version         : 1:1.3-2\n…`. Expect `get_installed_full_version("foo") == Ok("1.2-1")`, `get_installed_full_versions()["bar"] == "1:2.0-3"`, `get_available_full_version("foo") == Some("1:1.3-2")`; argv include `--` (`["-Q","--","foo"]`).
- `ast04_deprecated_functions_unchanged` (`#[allow(deprecated)]`): same fake; `get_installed_version("foo") == Ok("1.2")`, `get_installed_versions()["bar"] == "1:2.0"`, `get_available_version("foo") == Some("1:1.3")` (0.3.0 output, regression pin).
- `ast04_determine_status_enforces_pkgrel`: port of `verify_astra_fake.rs::ast04_pkgrel_stripped`. Installed set `{foo}`, fake `-Q foo` → `foo 1.2-1`, `-T foo>=1.2-2` → 127 `foo>=1.2-2`, `-Qu` empty. `determine_status("foo", ">=1.2-2", …) == ToUpgrade { current: "1.2-1", required: ">=1.2-2" }` (vercmp `1.2-1 1.2-2` = -1). Fails on 0.3.0 (`Installed{"1.2"}`).
- Regression: `determine_status("foo", ">=1.2", …) == Installed { version: "1.2-1" }`; argv log shows no `-T` call (local check sufficed).

### 7.3 AST-02

Unit tests in `src/deps/deptest.rs` (fake via `crate::test_support`):

- `deptest_parses_unsatisfied_lines`: specs `["glibc","true","pacman>=99"]`, fake key `"-T glibc pacman>=99 true"` → 127, stdout `"pacman>=99\ntrue\n"`. `satisfied("glibc") == Some(true)`, `satisfied("true") == Some(false)`, `satisfied("pacman>=99") == Some(false)`, `satisfied("other") == None`; argv `["-T","--","glibc","pacman>=99","true"]` (from the host table in 6.3).
- `deptest_exit_zero_all_satisfied`, `deptest_unexpected_exit_is_unanswered` (exit 1, stderr text → every `satisfied` is `None`), `deptest_missing_pacman_is_unanswered` (`FakeTools::new().isolate_path()`), `deptest_127_without_matching_line_is_unanswered`.
- `deptest_skips_invalid_specs`: `["--help", "", "a b", "foo"]` → only `foo` is sent; `satisfied("--help") == None`.
- `deptest_batches_large_input`: 300 specs `pkg000…pkg299` → 3 invocations (128/128/44) via `invocation_count("pacman")`; a 40 KiB set of long specs splits on the byte budget.
- `deptest_empty_input_spawns_nothing`.

Integration (`tests/deps_integration.rs`):

- `ast02_provides_not_file_ownership`: port of `verify_astra_host.rs::ast02_file_ownership_vs_provides`, hermetic. Fake `-T rust-nightly` → exit 0; `-T true` → 127 `true`; fallback for `-Qqo` prints `coreutils` (so a regression to `-Qqo` would flip the answer). Empty sets. Expect `is_package_installed_or_provided("rust-nightly", …) == true`, `("true", …) == false`, and no `-Qqo` invocation.
- `ast02_determine_status_unknown_version_not_installed`: empty sets, fake `-T true true>=99` → 127 `true\ntrue>=99`. `determine_status("true", ">=99", …) == ToInstall`. Second case: installed set `{virt}` (caller-injected), `-Q virt` fails (`error: package 'virt' was not found`, exit 1), `-T virt>=99` → 127. Result `ToUpgrade { current: "installed", required: ">=99" }`, never `Installed` (0.3.0 returns `Installed{"installed"}`).
- `ast02_determine_status_provider_satisfies`: empty sets; `-T rust rust>=1.80` → 0; `-Q rust` not found. `Installed { version: "installed" }`.
- `ast02_pacman_missing_degrades`: no tools; `is_package_installed_or_provided("x", ∅, ∅) == false`; `determine_status("glibc", "", {glibc}, …) == Installed { version: "installed" }`; no panic.

### 7.4 AST-13

- Unit `parse.rs`: `parse_pacman_si_conflict_specs("Conflicts With : foo<1 bar baz>=2 foo<1\n") == ["foo<1","bar","baz>=2"]`; regression: `parse_pacman_si_conflicts` on the same text `== ["foo","bar","baz"]`, and on the existing fixtures unchanged.
- Integration `ast13_versioned_conflict_respects_installed_version` (port of `verify_astra_fake.rs::ast13_versioned_conflict_unconditional`): fake `-Qq` → `foo\nroot\n`, `-Qu` → exit 1, `-Si root` → `Repository : extra\nName : root\nVersion : 1.0-1\nDepends On : None\nConflicts With : foo<1\n`, `-Q foo` → `foo 1.2-1`, `-Q` and `-Qqm` canned. `resolve(&[official("root")])` → `conflicts.is_empty()` (vercmp `1.2-1 1` = 1, so `foo<1` does not hold). Same fixture with `Conflicts With : foo<2` → `conflicts == ["foo"]` and `foo` has status `Conflict { reason: "Conflicts with root" }`. Unversioned `foo` → `["foo"]` (regression).
- `ast13_conflict_with_root_version`: roots `root` (conflicts `bar>=2`) and `bar` with `PackageRef.version = "1.0-1"` → no conflict; `version = ""` → conflict (conservative).

### 7.5 AST-14

- Integration `ast14_incompatible_requirements_conflict_both_orders` (port of `verify_astra_fake.rs::ast14_incompatible_requirements_merged_silently`, which only printed): fake `-Si r1 r2` and `-Si r2 r1` as in `repro/astra/fakebin/pacman`; `bar` not installed (`-T bar bar<2 bar>=2` etc. → 127 for all; use the fallback reply `FakeReply::new(127, …)` keyed per call, or answer all `-T` with exit 127 listing every operand via `script` if easier). For both orders: `bar.status == Conflict { reason: "Incompatible version requirements: >=2 (r1), <2 (r2)" }` and `conflicts.contains("bar")`. Fails on 0.3.0 (no conflict).
- `ast14_compatible_requirements_unchanged` (regression): `bar>=1` and `bar<3` → no conflict, status as today.
- Unit for `mark_incompatible_requirements`: a malformed requirement (`"~1"`) next to `>=2` causes no conflict; `=1.0` with `>=1.0-1` → no conflict (vercmp `1.0 1.0-1` = 0, inclusive).
- Reviewer cases (W02-R1-1), each as a `graph.rs` unit test on `intersect_requirement` folds and as a `resolve()` integration test, run with both root input orders and both assignments of the requirements to parent names (r1/r2/r3 permuted):
  - `bar>=1.001` (r1), `bar>1.1` (r2), `bar<=1.1` (r3) → `Conflict` (`>1.1` and `<=1.1` contradict; host `vercmp 1.001 1.1` = 0). Fails on 0.3.0's string-equality fold.
  - `bar>1.0-1` (r1), `bar=1.0` (r2) → **no** conflict: `1.0-2` satisfies both (host vercmp `1.0-2 1.0-1` = 1, `1.0-2 1.0` = 0). Swapping the parents must give the same answer.
  - `bar>=1.0` + `bar<=1.0-1` → no conflict (`1.0-1` satisfies both); `bar>=1.001` + `bar<1.1` → conflict (empty).
  - `bar>=1.0-2` (r1) + `bar<=1.0-1` (r2), where the only candidate is a provider with `provides = bar=1.0` (fake `-Si`/`-T`: `pacman -T -- 'bar>=1.0-2' 'bar<=1.0-1'` → exit 0) → **no** conflict, in both root orders and both parent assignments (W02-R2-1; host evidence with `libv4l=1.32.0` and `libtool-multilib` above). Genuine contradictions (`>1.1`/`<=1.1`, `>=2`/`<2`) still conflict because their release-less projections are empty too.
  Expected values come from host `vercmp`, `pacman -T` and alpm's pkgver-only rule, not from the new code.

### 7.6 AST-11 and sandbox (`src/sandbox/analyze.rs` tests, `tests/sandbox_integration.rs`)

- `ast11_foreign_unmet_constraint_reported` (port of `verify_astra_fake.rs::ast11_foreign_unmet_constraint_hidden`): installed set `{libfoo}`, fake `-Q` → `libfoo 1.0-1\n`, `-Qqm` → `libfoo` (would trigger the old skip), `-T libfoo>=2.0` → 127. `analyze_dependencies(["libfoo>=2.0"])` == one delta `{ name: "libfoo>=2.0", is_installed: true, installed_version: Some("1.0-1"), version_satisfied: false }`. Fails on 0.3.0 (empty).
- `ast11_foreign_satisfied_constraint_reported` (D9): `libfoo>=0.5` → delta with `version_satisfied: true`, no `-T` call needed.
- `ast02_sandbox_provided_unversioned_satisfied` (port of `ast02_sandbox_provided_unversioned_unsatisfied`): provided set `{rust}` → `is_installed: true`, `installed_version: None`, `version_satisfied: true`.
- `ast02_sandbox_provided_versioned_uses_deptest`: empty sets; `-T rust rust>=1.80` → 0 → `{is_installed: true, installed_version: None, version_satisfied: true}`; `-T` → 127 `rust>=1.80` → `version_satisfied: false`.
- `sandbox_snapshot_proves_presence` (W02-R2-2): empty caller sets, fake `-Q` → `foo 1.2-1\n`. Specs `foo` and `foo>=1.2` both give `is_installed: true`, `installed_version: Some("1.2-1")`, `version_satisfied: true`, and zero `-T` invocations.
- `ast04_sandbox_full_version`: `glibc 2.40-1` installed, spec `glibc>=2.40-2` → `installed_version: Some("2.40-1")`, `version_satisfied: false` (vercmp -1).
- `sandbox_one_deptest_per_report`: `analyze_pkgbuild` with 6 deps across 3 categories, none in caller sets and none listed by the fake `-Q` → exactly one `pacman -T` invocation (one chunk) and one `pacman -Q`, no `-Qqm`, no `-Qqo`. Second case: all 6 deps listed by `-Q` with versions that satisfy their constraints → zero `-T` invocations.
- Wrap the existing `membership`, `provided_counts_as_installed`, `pkgbuild_analysis`, `srcinfo_analysis`, `empty_input` (`analyze.rs:304-425`) and `tests/sandbox_integration.rs` in `FakeTools` with `isolate_path()` (fake answering `-Q`, `-T` for their names) so host packages cannot change their results. Their assertions stay as they are.

### 7.7 SOL-13 (`src/aur/official.rs` tests, features `aur,index`)

Port `verify-sol-tests.diff::sol13_epoch_is_part_of_version`: call `parse_official_package` on JSON rows: `{"pkgname":"x","pkgver":"1.0","pkgrel":"1","epoch":2}` → `"2:1.0-1"`; `"epoch":"3"` → `"3:1.0-1"`; `"epoch":0` → `"1.0-1"`; absent → `"1.0-1"`; `"epoch":"abc"` / `-1` / `1.5` → `"1.0-1"`; missing `pkgver` with epoch 2 → `""`. Expected format follows pacman's `[epoch:]pkgver-pkgrel` and the archweb API (epoch is a number).

## 8. Verification

```bash
cd <wave worktree>
t3-build cargo fmt --all -- --check
t3-build cargo clippy --all-targets --all-features -- -D warnings
t3-build cargo check
t3-build cargo check --no-default-features --features deps
t3-build cargo check --no-default-features --features sandbox
t3-build cargo check --no-default-features --features aur,index
t3-build cargo clippy --no-default-features --features deps,sandbox --all-targets -- -D warnings
t3-build cargo test --all-features -- --test-threads=1
t3-build cargo test --no-default-features --features deps,sandbox -- --test-threads=1
RUSTDOCFLAGS="-D warnings" t3-build cargo doc --all-features --no-deps
t3-build cargo semver-checks check-release --release-type minor --default-features    # wave 0 installs it
t3-build cargo semver-checks check-release --release-type minor --all-features
t3-build cargo semver-checks check-release --release-type minor --only-explicit-features --features aur,deps,index,install,news,sandbox
grep -rn "Qqo" src                               # expect: no match
grep -rn "get_installed_version\b\|get_installed_versions\b\|get_available_version\b" src examples tests
#   expect: only the definitions, the #[allow(deprecated)] re-export, the delegations and #[allow(deprecated)] tests
```

Run heavy commands one at a time under `flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock`. Expected: all clean; semver-checks reports three added functions and three deprecations, no major change. No dependency changes, so no MSRV run (only `std` slices, `BTreeSet`, `is_ascii_*`, all far below 1.91). Complexity: run the project's complexity script (wave 0) and confirm `rpmvercmp`, `determine_status`, `analyze_with_host`, `mark_incompatible_requirements` are < 25.

Before merging, run the AST-03 prototype check once more against the final code: build a tiny `#[ignore]` test or example that reads `pairs_exp.txt` (regenerate with the loop in 7.1) and reports 0 mismatches.

Scratch evidence gathered while planning: see "Scratch run" at the end of this file.

## 9. CHANGELOG and PR file

Add under the `[Unreleased]` section that wave 0 creates (renamed `[0.4.0]` at release):

**Added**
- `deps::get_installed_full_version`, `deps::get_installed_full_versions` and `deps::get_available_full_version`, which return `[epoch:]pkgver-pkgrel` exactly as pacman prints it.

**Changed**
- `DependencyStatus::Installed { version }`, `ToUpgrade { current, required }` and `DependencyDelta.installed_version` now carry the full version including pkgrel (`1.2-1` instead of `1.2`).
- `sandbox` analysis now reports foreign (AUR/local) installed dependencies like every other dependency, including their version constraints. Before, they were left out of the result.

**Deprecated**
- `deps::get_installed_version` → use `deps::get_installed_full_version`; the old function strips the pkgrel, so `>=1.2-2` cannot be checked. Migration: `get_installed_version(name)` → `get_installed_full_version(name)`.
- `deps::get_installed_versions` → `deps::get_installed_full_versions`. Migration: `get_installed_versions()` → `get_installed_full_versions()`.
- `deps::get_available_version` → `deps::get_available_full_version`. Migration: `get_available_version(name)` → `get_available_full_version(name)`.

**Fixed**
- `deps::compare_versions` and `deps::version_satisfies` now follow libalpm `vercmp` exactly. Examples of changed answers (vercmp result): `1.0` < `1.0.0`, `1.0rc2` < `1.0rc10`, `1_a` = `1.a`, `1.0-1.1` = `1.0`, `1.a` < `1.1`, `1.5.0` no longer satisfies `=1.5`. Very long numeric segments and epochs no longer overflow.
- Installed-or-provided checks use `pacman -T`, so virtual dependencies are recognized through `provides` and file names such as `true` no longer count as installed. Provided dependencies without a version constraint are now reported as satisfied in sandbox analysis.
- `determine_status` no longer reports `Installed` when a version requirement could not be checked, and enforces pkgrel in requirements such as `>=1.2-2`.
- Dependency resolution checks versioned conflicts (`foo<1`) against the installed version instead of treating them as unconditional.
- Dependency resolution reports contradictory requirements from different packages (`bar>=2` and `bar<2`) as a conflict, independent of input order.
- Official package details include the epoch in `version` (`2:1.0-1`).

PR file: create `dev/PR/PR_wave02-version-correctness.md` from `.github/PULL_REQUEST_TEMPLATE.md`. Summary: one line per finding ID; type `fix` + `feat` (new functions); "How to test": the section 8 commands; a "Deprecated" section copying the three migration hints; a "Behavior changes" section copying the table in 5 including the wave 11 Pacsea notes. Document the final state relative to `release/0.4.0` only.

## 10. Cross-wave dependencies and file ownership

Files edited: `src/deps/version.rs`, `src/deps/query.rs`, `src/deps/deptest.rs` (new), `src/deps/mod.rs` (mod line + re-exports), `src/deps/parse.rs`, `src/deps/resolve.rs`, `src/deps/graph.rs` (`intersect_requirement` visibility plus the bound-key fix in 6.6 step 1: `update_lower`, `update_upper`, `range_is_valid`, two new private helpers), `src/sandbox/analyze.rs`, `src/aur/official.rs` (`parse_official_package` + tests), `examples/{version_example,query_example,deps_example}.rs`, `tests/{deps,sandbox}_integration.rs`, `CHANGELOG.md`, `dev/PR/PR_wave02-version-correctness.md`.

- **Needs wave 0:** `src/test_support.rs` (`FakeTools`, `FakeReply`, `ToolPathGuard`, `canned` that strips `--`, `invocations`, `invocation_count`, `isolate_path`) and `tests/common/mod.rs`; the `[Unreleased]` CHANGELOG skeleton; the semver gate; green clippy. Wave 0 also edits the tail of `fetch_package_conflicts` (`resolve.rs:747-843`); 6.5 renames that body and must keep the edit.
- **Needs wave 1:** `crate::cli_operands::{END_OF_OPTIONS, is_option_like}`, `--` and guards at the `query.rs`/`resolve.rs` sites. This wave deletes wave 1's row 1 (`check_if_provided`, `-Qqo --`) and replaces it with `pacman -T --` plus `is_option_like` on the name part, as wave 1's plan section 10 asks. Wave 1's test `ast17_installed_or_provided_passes_end_of_options` (fake `-Qqo -- libfoo.so`) must be rewritten here to assert `["-T","--","libfoo.so"]`; `ast17_get_installed_version_option_like_is_not_found` keeps passing through the deprecated delegate (add `#[allow(deprecated)]`). `ast17_srcinfo_option_like_depend_is_not_installed` must assert no `-T` operand `--help` instead of no `-Qqo`.
- **Order:** wave 0 → wave 1 → **wave 2** → wave 3 → wave 5 for `src/deps/query.rs` and `src/deps/resolve.rs` (findings document: no concurrent writers). Wave 2 owns `determine_status`, `is_package_installed_or_provided`, the query version functions, `fetch_package_conflict(s/_specs)`, the conflict loop and the new requirement pass in `resolve()`, and `HostState`/`analyze_with_host` in `sandbox/analyze.rs`.
- **Provides to wave 3:** nothing it must call; AST-05 edits `deps/reverse.rs` only (no overlap) but rebases on this wave's `query.rs`.
- **Provides to wave 4:** `sandbox/analyze.rs` is restructured here (`HostState::query` takes category slices). Wave 4 (AST-10) changes only what `analyze_srcinfo`/`analyze_pkgbuild` feed into `build_info` and must keep the single batched `-T`. Wave 4 edits `graph.rs` and `parse.rs` (AST-07, AST-20, AST-19); this wave touches `graph.rs` only in the interval helpers (`intersect_requirement`, `update_lower`, `update_upper`, `range_is_valid`) and `parse.rs` around `parse_pacman_si_conflicts`. Waves 4 and 5 must not edit those four functions. AST-20 (drop English-word filter in `is_valid_package_token`) automatically applies to the new `parse_pacman_si_conflict_specs`.
- **Provides to wave 5:** `deps::deptest::run_deptest` is a new subprocess site; AST-16's runner must wrap it (keep `--`, the guard and the 127 handling). AST-15/AST-18 rewrite other `query.rs`/`resolve.rs` sites; AST-21 touches `resolve()` near the new `requirements` map. `graph.rs` AST-01/AST-06 edits do not touch the interval helpers; the bound-tie defect the planning note gave to wave 5 is fixed here instead.
- **Provides to wave 11:** the Pacsea list in 5.

## 11. Risks and rollback

| Risk | Mitigation |
| --- | --- |
| Port differs from libalpm on an input not in the table | 5,500-pair differential check (0 mismatches) plus the recorded table; keep the `#[ignore]` host differential test for future checks. |
| Changed answers surprise callers (`1.0` vs `1.0.0`, `=1.5` vs `1.5.0`) | D1 accepted; CHANGELOG lists concrete pairs; Pacsea checked in wave 11. |
| `pacman -T` absent, failing or slow | Unanswered `DepTest` → local data only (caller sets + full versions); no panic; one batched call per sandbox report, at most one per `determine_status`. Wave 5 adds deadlines. |
| Exit 127 confused with "command not found" | We spawn pacman directly (no shell); 127 without a matching stdout line counts as unanswered. |
| Spec strings with whitespace or option-like names reach pacman | Filtered before argv (6.3 rule 1); `--` always precedes operands. |
| New conflicts reported (AST-14) or old conflicts disappear (AST-13) and change Pacsea preflight | Both are pacman-correct; tests pin unversioned behavior; CHANGELOG "Fixed". |
| Foreign deps now visible in Pacsea's sandbox tab (D9) | Recorded for wave 11 display check. |
| Host packages leak into unit tests | All touched tests use `isolate_path()`. |

Rollback: the wave is one PR into `release/0.4.0`; revert its merge commit. The three new functions disappear with it; nothing else depends on them before wave 11.

## 12. Acceptance criteria

- [ ] `compare_versions` matches every row of the 7.1 table in both orders; scratch/host differential check reports 0 mismatches.
- [ ] The three existing tests in 7.1 assert vercmp values (not deleted); `extract_major_component`/`is_major_version_bump` tests unchanged and green.
- [ ] `get_installed_full_version(s)` and `get_available_full_version` exist with full rustdoc; the three old functions carry the exact `#[deprecated]` notes from 4.2, keep 0.3.0 output (test 7.2), and are re-exported only through one `#[allow(deprecated)] pub use` line.
- [ ] No internal call to a deprecated function outside its delegation and `#[allow(deprecated)]` tests; examples migrated.
- [ ] `grep -rn Qqo src` is empty; `deptest.rs` handles exit 0/127/other/spawn failure as in 6.3, filters invalid specs, batches at 128 specs / 32 KiB, and always passes `--`.
- [ ] `determine_status` never returns `Installed` for a non-empty requirement it did not confirm (7.3); full versions in statuses (7.2).
- [ ] Sandbox: unversioned provided dep `version_satisfied == true`; foreign deps reported (D9) with constraints checked; one `-Q` per report and `-T` only for unresolved specs (zero when none, else one per bounded chunk), no `-Qqm`/`-Qqo` (7.6); `determine_status` makes no `-T` call when the local full version decides (7.2).
- [ ] `resolve`: `foo<1` vs installed `1.2-1` gives no conflict, `foo<2` does (7.4); `bar>=2`/`bar<2` gives `Conflict` in both orders (7.5); public conflict parsers' output unchanged.
- [ ] Official detail version has the epoch (7.7).
- [ ] Every new test fails on the wave's base and passes after; all section 8 commands pass; all three `--release-type minor` semver-checks projections (default, all features, Pacsea projection) show no major change.
- [ ] CHANGELOG entries (9) and `dev/PR/PR_wave02-version-correctness.md` present; wave 11 notes recorded.

## 13. Branch

`wave02/version-correctness`, branched from `release/0.4.0` after waves 0 and 1 have merged.

## Scratch run

Evidence for the "tests that must change" list (7.1). A `git archive HEAD` copy at `/mnt/SSD_NVME_4TB/Development/Scratch/atk-plan-wave2/repo` had only `compare_versions` replaced by the 6.1 port (no other wave 2 change). It was run with `flock …t3-heavy-rust.lock t3-build env CARGO_TARGET_DIR=…/target RUSTFLAGS="-A dead_code" cargo test --all-features --no-fail-fast -- --test-threads=1` on 2026-11-30:

- lib unit tests: `333 passed; 3 failed; 6 ignored`. The failures are exactly `deps::version::tests::test_compare_versions_edge_cases`, `test_compare_versions_missing_segments` and `test_version_satisfies_equal`, the three listed in 7.1.
- Every integration test binary (`cache`, `compatibility_contract`, `deps`, `index`, `install`, `metadata`, `news`, `sandbox`) and the doctests (`98 passed`) are green. The graph tests and the `compare_versions` doctest do not depend on the old wrong answers.

So the AST-03 comparator change alone breaks no test outside `version.rs`. Host-dependent tests (`#[ignore]`d or using the host pacman) were not exercised by this run.

## Discovered while planning

- **Pacsea misses pkgrel-only updates (wave 11).** `src/events/install/mod.rs:514`, `src/events/preflight/keys/command_keys.rs:274` and `src/events/search/preflight_helpers.rs:243` compare `item.version.split('-').next()` with the stripped installed version using `!=`. Updates such as `1.2-1` → `1.2-2` never show as "update" or "reinstall". This is independent of arch-toolkit; it is caused by Pacsea's own strip plus `get_installed_version`. The fix is in 5 (wave 11 notes).
- **Epoch overflow silently becomes 0 (covered by AST-03).** `split_epoch` parses the epoch with `parse::<u64>()` and falls back to 0. An epoch of `99999999999999999999` compares as 0 today. The port compares epochs as strings, so this is fixed in 6.1. It is recorded here because the findings document does not mention it.
- **`examples/version_example.rs` hard-codes wrong expectations already in 0.3.0.** Several of its pairs expect answers that differ from `vercmp` (6.1 step 8 lists them), so the example documents non-alpm behavior. Fixed in 6.1 step 8.
- **`graph.rs` inclusive ties used string equality.** Moved into scope by review W02-R1-1 and fixed in 6.6 step 1, because AST-14 reuses this algebra.
- **`get_provided_packages` is a stub that always returns an empty set** (`query.rs`), but its name and rustdoc suggest a provider list. Not a wave 2 change (signature contract); recorded for the maintainer as a possible later deprecation in favor of `pacman -T` based checks.
