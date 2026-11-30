# Wave 09: API hygiene for future growth

Base: `main` at `0f3a06f` (docs-only commit on top of `1880a32`, v0.3.0). Line numbers below are from that tree. Waves 3 and 5 edit `src/types/index.rs` and `src/error.rs` before this wave; re-locate lines after they merge into `release/0.4.0`.

## 1. Goal

Callers (Pacsea first) build `OfficialPackage`, `InstallOptions`, `AurPackage` and `SecurityAdvisory` as struct literals, because those types have no constructors. Adding `#[non_exhaustive]` or a field to them later would then break every caller, so the types can never grow without a breaking release and a forced Pacsea edit. This wave adds constructors and `with_*` builder methods (`const fn` for `InstallOptions`, which Pacsea builds inside a `const fn`) so callers can stop using literals before 0.5.0. The `reqwest` re-export (SON-17) is deferred (see section 3), and the wave makes `ArchClientBuilder::with_env` log a warning when an `ARCH_TOOLKIT_*` variable is set but cannot be parsed, instead of ignoring it silently. SON-07 needs no new work here: wave 3's `IndexError` is the additive error type, and `ArchToolkitError` stays unchanged.

## 2. Scope

| ID | Severity | What this wave does |
| --- | --- | --- |
| SON-13 | low | `new` + `with_*` methods on `OfficialPackage`, `InstallOptions` (all `const fn`), `AurPackage`, `SecurityAdvisory`. `OfficialIndex` uses wave 3's `OfficialIndex::from_packages` (no second constructor). New integration test builds every listed type through constructors only, including Pacsea's `const fn install_options` shape. |
| SON-07 | low | No new type. Confirms wave 3's `#[non_exhaustive]` `IndexError` is the replacement for new APIs; `ArchToolkitError` unchanged. Adds one rustdoc paragraph to `ArchToolkitError` telling callers to keep a wildcard arm. |
| SON-17 | nit | **Maintainer decision 2026-11-30: re-export under a module.** A root `pub use reqwest` stays out (W09-R1-1: E0659 for `use arch_toolkit::*; use reqwest::Client;`). Instead the existing private `http` module becomes `pub mod http` containing only `pub use reqwest;` (section 6, step 6). |
| SOL-20 | low | `tracing::warn!` when an `ARCH_TOOLKIT_*` variable is set to a non-empty value that cannot be parsed (or is not UTF-8). Return values stay `None` exactly as today. No new public API, no deprecation. |

**Non-goals**

- No `#[non_exhaustive]` on any existing type or enum (breaks Pacsea's literals; waits for a breaking release).
- No deprecation of struct-literal construction or of any field (verify note: `..Default::default()` callers would not see a field deprecation; nothing is deprecated in this wave).
- No constructors for other public types (`AurPackageDetails`, `MirrorDiscoveryLimits`, `MetadataFetchLimits`, `CommandSpec` already has `new`, `CacheConfig`, `RetryPolicy`, `PackageRef`, ...). The findings scope names five types; the rest can follow the same pattern later.
- No migration of the crate's own 46 internal struct literals (`grep -rn "OfficialPackage {\|InstallOptions {\|AurPackage {\|SecurityAdvisory {" src tests examples`). Internal literals are not affected by a future `#[non_exhaustive]`.
- No `ErrorKind`/`kind()` on `ArchToolkitError` (verify note: cannot tell "pacman missing" from "bad output" without string matching).
- No trait or closure abstraction over `reqwest::Client` (rejected in the SON-17 verify note).
- No `try_with_env` / `try_from_env` (OPEN-1; default not added).
- No getters: fields stay `pub`, so reading keeps working after a future `#[non_exhaustive]`.

## 3. Decisions applied

- **D6:** everything ships in 0.4.0. Nothing is deprecated, so no `since` attribute is needed. Pacsea migrates the literals in wave 11.
- **Ground rule 1:** only new inherent methods and one new re-export. No field, variant or signature change.
- **Ground rule 3:** SOL-20 is a behavior-only change (new log output). It gets a test and a CHANGELOG "Changed" line.
- **Constructor shape (settled here):** `new(<identifying key>)` sets every other field to its empty value (`String::new()`, `None`, `false`, `Vec::new()`, `AdvisorySeverity::Unknown`). Every other field gets `with_<field>`. Reason: a five-`String` positional `new` invites swapped arguments, and adding a field later only needs a new `with_*` method, never a new constructor. `Option` fields take `Option<T>` in `with_*` so callers can map optional source data without branching. `InstallOptions` has no key; its `new()` equals today's `Default` (`true, true, true`).
- **SON-17 deferred (exception to the findings document's wave 9 scope, W09-R1-1).** An isolated rustc reproduction by the reviewer (two distinct crates named `reqwest`, one re-exported by `arch_toolkit`) shows `use arch_toolkit::*; use reqwest::Client;` failing with `error[E0659]: reqwest is ambiguous`, while it compiles before the re-export. Keeping it out of `prelude` does not protect root-glob users. Adding it in 0.4.0 would therefore break a currently compiling downstream crate, which the API stability rule forbids. The maintainer chose the non-colliding path on 2026-11-30: `arch_toolkit::http::reqwest`. A glob `use arch_toolkit::*` brings in the module name `http`, not `reqwest`, so the E0659 case above does not arise. It can collide only with a caller's own item named `http` imported by a second glob, which the semver gate does not count and which is the normal cost of any new public module; record it in the PR file.
- **SOL-20 (settled here):** warning only, per the verify note ("cheaper alternative with no API"). Empty or unset values stay silent (an empty value is how shells unset a variable, and `env_user_agent` already treats empty as unset). Values are not trimmed (trimming would change which values parse).

**OPEN items (each has a default; the implementer is not blocked):**

- **OPEN-1, checked env API.** `ArchClientBuilder::try_with_env(self) -> Result<Self>` / `try_from_env() -> Result<Self>` returning `ArchToolkitError::InvalidInput` that names the variable. No caller has asked for it (Pacsea never calls `with_env`; `grep -rn "with_env\|ARCH_TOOLKIT_" pacsea/src` finds only `tracing_subscriber`'s unrelated `with_env_filter`). **Default: not added in 0.4.0.** The private parse helpers in step 4 return a three-state result, so the checked API is a small additive follow-up if requested.
- **OPEN-2, Pacsea `toolkit_index` duplicate precedence (owned by wave 11).** `pacsea/src/integrations/arch_toolkit/index.rs:182-187` builds `OfficialIndex { pkgs, name_to_idx: HashMap::new() }` and then calls `rebuild_name_index()` (last-wins for duplicate names). `OfficialIndex::from_packages` (wave 3) is first-wins. **Default for wave 11:** keep Pacsea's behavior exactly with `let mut converted = arch_toolkit::OfficialIndex::default(); converted.pkgs = …; converted.rebuild_name_index();` (field assignment stays legal under a future `#[non_exhaustive]`). Switching to `from_packages` is a deliberate behavior change wave 11 may choose, with a test of a duplicate name.

## 4. Public API changes

All items are inherent methods on existing types or a re-export. They are reachable through the existing `lib.rs`, `prelude.rs` and `types/mod.rs` re-exports of the types; no new re-export line is needed. Every new method gets What/Inputs/Output/Details rustdoc and `#[must_use]` (clippy `must_use_candidate` / `return_self_not_must_use` under `pedantic = deny`).

### 4.1 `OfficialPackage` (`src/types/index.rs`, feature `index`)

```rust
impl OfficialPackage {
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self; // repo/arch/version/description = ""
    #[must_use]
    pub fn with_repo(self, repo: impl Into<String>) -> Self;
    #[must_use]
    pub fn with_arch(self, arch: impl Into<String>) -> Self;
    #[must_use]
    pub fn with_version(self, version: impl Into<String>) -> Self;
    #[must_use]
    pub fn with_description(self, description: impl Into<String>) -> Self;
}
```

Put this `impl` block directly after the struct, before `impl OfficialIndex`. Rustdoc `Details` of `new`: empty non-name fields serialize as absent (existing `skip_serializing_if`), matching how `pacman -Sl` rows start before enrichment.

### 4.2 `OfficialIndex` (`src/types/index.rs`, feature `index`)

Nothing new. The constructor is wave 3's `pub fn from_packages(pkgs: Vec<OfficialPackage>) -> Self` (first-wins name map), plus the existing `Default` and `rebuild_name_index`. Lookup is wave 5's `OfficialIndex::get`. Wave 9 adds no second constructor and no lookup (wave 3 §10, wave 5 §10).

### 4.3 `InstallOptions` (`src/types/install.rs`, feature `install`)

```rust
impl InstallOptions {
    /// Same values as `Default`: needed, noconfirm and aur_only all `true`.
    #[must_use]
    pub const fn new() -> Self;
    #[must_use]
    pub const fn with_needed(self, needed: bool) -> Self;
    #[must_use]
    pub const fn with_noconfirm(self, noconfirm: bool) -> Self;
    #[must_use]
    pub const fn with_aur_only(self, aur_only: bool) -> Self;
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self::new() // body moves into `new`; values unchanged
    }
}
```

Bodies: `Self { needed, ..self }` and so on (all fields are `bool`, so `const fn` is allowed at MSRV 1.91). Clippy `new_without_default` does not fire because `Default` exists. Rustdoc example on `new` (doctest) that compiles Pacsea's shape:

```rust
use arch_toolkit::InstallOptions;
const fn install_options(reinstall: bool) -> InstallOptions {
    InstallOptions::new().with_needed(!reinstall).with_noconfirm(true).with_aur_only(true)
}
assert!(!install_options(true).needed);
```

### 4.4 `AurPackage` (`src/types/package.rs`, no feature gate)

```rust
impl AurPackage {
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self; // version/description "", popularity/out_of_date/maintainer None, orphaned false
    #[must_use]
    pub fn with_version(self, version: impl Into<String>) -> Self;
    #[must_use]
    pub fn with_description(self, description: impl Into<String>) -> Self;
    #[must_use]
    pub const fn with_popularity(self, popularity: Option<f64>) -> Self;
    #[must_use]
    pub const fn with_out_of_date(self, out_of_date: Option<u64>) -> Self;
    #[must_use]
    pub const fn with_orphaned(self, orphaned: bool) -> Self;
    #[must_use]
    pub fn with_maintainer(self, maintainer: Option<String>) -> Self;
}
```

`const` exactly where clippy's `missing_const_for_fn` (nursery, denied) asks for it: the `Copy`-typed setters can be `const`; setters that overwrite a `String`/`Option<String>` cannot (dropping the old value is not allowed in `const fn`). If rustc or clippy disagrees with the marking above, follow the compiler; the marking is not a contract callers depend on except for `InstallOptions`.

### 4.5 `SecurityAdvisory` (`src/types/news.rs`, feature `news`)

```rust
impl SecurityAdvisory {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self; // date/title "", summary/url None, severity Unknown, packages empty
    #[must_use]
    pub fn with_date(self, date: impl Into<String>) -> Self;
    #[must_use]
    pub fn with_title(self, title: impl Into<String>) -> Self;
    #[must_use]
    pub fn with_summary(self, summary: Option<String>) -> Self;
    #[must_use]
    pub fn with_url(self, url: Option<String>) -> Self;
    #[must_use]
    pub const fn with_severity(self, severity: AdvisorySeverity) -> Self;
    #[must_use]
    pub fn with_packages(self, packages: impl IntoIterator<Item = impl Into<String>>) -> Self;
}
```

`with_packages` follows `CommandSpec::new`'s `IntoIterator<Item = impl Into<String>>` pattern (`src/types/install.rs`) and replaces the list. Rustdoc `Details` of `with_date`: the value is stored as given; the feed parser normalizes to `YYYY-MM-DD`, a caller-built advisory is not normalized.

### 4.6 `reqwest` re-export: deferred

No `pub use reqwest` in 0.4.0 (section 3). `src/lib.rs` is not edited by this wave.

### 4.7 `ArchToolkitError` (`src/error.rs`)

No code change. Rustdoc `Details` gains one paragraph: "Matching: this enum is exhaustive today, but its `aur`-only variants appear when any crate in the build enables `aur`, and a future breaking release will mark it `#[non_exhaustive]`. Keep a wildcard arm. The index APIs added in 0.4.0 return the typed `index::IndexError`, which converts into this type with `?`."

### 4.8 Deprecations

None.

### 4.9 SemVer classification

The Cargo reference (`cargo/reference/semver.html`, rustup stable docs, read 2026-11-30) lists "Minor: adding new public items" and "Possibly-breaking change: adding any inherent items", the latter conventionally treated as minor (it only breaks a caller whose own trait on the same type has a method of the same name). Pacsea implements no trait on any of these types (`grep -rn "impl.* for arch_toolkit::" pacsea/src` is empty). cargo-semver-checks lints removals and changes of existing items (e.g. `function_missing`, `constructible_struct_adds_field`, `enum_variant_added`); adding inherent methods or a `pub use` is not a violation. cargo-semver-checks is not installed on this host yet (wave 0 installs and pins it), so the implementer confirms with `cargo semver-checks --list | grep -i added` and the three `check-release --release-type minor` runs in §8.

## 5. Behavior changes without compiler signal

| Change | Who sees it | CHANGELOG |
| --- | --- | --- |
| `ArchClientBuilder::with_env`, `from_env`, `from_env_chain` emit one `WARN` event per `ARCH_TOOLKIT_*` variable that is set, non-empty and unparsable (or not valid UTF-8). The builder result is unchanged: the variable is still ignored. | Callers with a `tracing` subscriber that set a bad value. Pacsea: none (does not call `with_env`). `examples/env_config.rs` users. | Changed: "`ArchClientBuilder::with_env`/`from_env` now log a warning naming the variable when an `ARCH_TOOLKIT_*` value is set but cannot be parsed. The value is still ignored, as before." |

Constructors are additions with no behavior effect.

## 6. Implementation steps

Order: after waves 3 and 5 are merged into `release/0.4.0` (needs `from_packages`; `src/types/index.rs` and `src/error.rs` must be stable). Rebase onto `release/0.4.0` first.

1. **`InstallOptions` (`src/types/install.rs`, struct near line 287).** Add the `impl` from 4.3 after the struct. Move the three `true` values from `Default::default` into `new` and make `default()` call `Self::new()`. Rustdoc on each method, including the doctest in 4.3 (gate nothing: the type only exists with `install`, and doctests run with the enabled features; if `cargo test --doc` without `install` complains, wrap it in the crate's existing `# #[cfg(feature = "install")] mod wrap {` pattern as in `src/lib.rs:21`).
2. **`OfficialPackage` (`src/types/index.rs:19-35`).** Add the `impl` from 4.1. `new` sets name and empty strings; each `with_*` is `Self { field: v.into(), ..self }`.
3. **`AurPackage` (`src/types/package.rs:10-29`) and `SecurityAdvisory` (`src/types/news.rs:122-137`).** Add the `impl` blocks from 4.4/4.5. Run clippy after this step and adjust `const` marking per its `missing_const_for_fn` output.
4. **SOL-20 (`src/env.rs`, private module, `src/lib.rs:156`).** Add private helpers with rustdoc:
   ```rust
   /// Outcome of reading one configuration variable.
   enum EnvValue<T> { Unset, Valid(T), Invalid }

   fn read_raw(name: &'static str) -> Option<String>;            // None when unset or empty; warns and returns None when not UTF-8
   fn parse_env<T: std::str::FromStr>(name: &'static str, expected: &'static str) -> EnvValue<T>;
   fn parse_flag(name: &'static str) -> EnvValue<bool>;          // same accepted words as today
   fn warn_unparsable(name: &'static str, raw: &str, expected: &'static str);
   ```
   `warn_unparsable` emits `tracing::warn!(variable = name, value = raw, expected, "ignoring unparsable environment variable")`. `expected` strings: `"whole seconds (u64)"`, `"non-negative integer (u32)"`, `"milliseconds (u64)"`, `"non-negative integer (usize)"`, `"true/false, 1/0, yes/no, on/off"`. Rewrite each existing reader (`env_timeout` at `:22`, `env_health_check_timeout` `:60`, `env_max_retries` `:80`, `env_retry_enabled` `:99`, `env_retry_initial_delay_ms` `:126`, `env_retry_max_delay_ms` `:145`, `env_validation_strict` `:164`, `env_cache_size` `:186`) as `match parse_env::<…>(NAME, EXPECTED) { EnvValue::Valid(v) => Some(v), _ => None }` (plus `Duration::from_secs` where it applies). The two boolean readers share `parse_flag`, removing the duplicated `match`. `env_user_agent` keeps its logic (no parsing) but uses `read_raw` so a non-UTF-8 value warns. Signatures, `#[must_use]` and return values stay identical. Update each reader's rustdoc line "Invalid values are silently ignored" → "Invalid values are ignored and logged with `tracing::warn!`". Every new function stays far below complexity 25.
5. **`src/client.rs` rustdoc only** (`from_env` ~`:910-925`, `from_env_chain` ~`:928-943`, `with_env` ~`:945-960`): replace "Invalid environment variables are silently ignored" / "Falls back to defaults for missing or invalid" wording with "invalid values are ignored and logged as a warning". No code change. Waves 1 and 6 edit other parts of `client.rs`; resolve conflicts by keeping their code.
6. **SON-17: `arch_toolkit::http::reqwest`.** `src/lib.rs:161-162`: change `#[cfg(feature = "aur")] mod http;` to `#[cfg(any(feature = "aur", feature = "news"))] pub mod http;` (both features pull in `dep:reqwest`). In `src/http.rs`: add module rustdoc (What: the HTTP client crate this crate is built against, re-exported so callers can name `reqwest::Client`/`reqwest::Error` at the exact version arch-toolkit uses; Details: use it when building or inspecting values that cross the API boundary, e.g. `ArchClientBuilder` client options; the version follows arch-toolkit's `reqwest` requirement, so a `reqwest` major bump here is a breaking change of this module); add `pub use reqwest;`; change `read_bounded_response_text` from `pub` to `pub(crate)` and gate it `#[cfg(feature = "aur")]` (its only callers are AUR code; this keeps it out of the public API and avoids dead code under `news` alone). Nothing goes into `prelude`. Tests: a doctest `use arch_toolkit::http::reqwest; let _ = reqwest::Client::new();` (gated on `aur`), and a compile test in `tests/` that `use arch_toolkit::*; use reqwest::Client;` still compiles (the W09-R1-1 E0659 case; `reqwest` is already a dev-dependency or add it as one with the same requirement). CHANGELOG `Added`: "`arch_toolkit::http::reqwest` re-exports the `reqwest` crate arch-toolkit is built with (features `aur`/`news`)." semver-checks must report only additions.
7. **SON-07 (`src/error.rs`).** Add the rustdoc paragraph from 4.7 to the `ArchToolkitError` doc comment. Do not touch variants or wave 3's `IndexError`.
8. **Tests** (§7), CHANGELOG and PR file (§9).

## 7. Tests

These are additions, not bug fixes, so "failing first" means: the test does not compile on the baseline (the methods do not exist). Expected values come from the struct definitions and Pacsea's current literals, not from the new code.

### 7.1 New file `tests/public_constructors.rs` (SON-13)

A downstream-style test: it uses only `arch_toolkit::` public paths and never a struct literal of the listed types. Each test is gated with the type's feature. No env, PATH or network use, so no guards are needed.

- `install_options_const_fn_matches_pacsea_shape` (`install`): copy Pacsea's `const fn install_options(reinstall: bool)` (`pacsea/src/integrations/arch_toolkit/install.rs:150-156`) rewritten with `InstallOptions::new().with_needed(!reinstall).with_noconfirm(true).with_aur_only(true)`, plus `const FRESH: InstallOptions = install_options(false);`. Assert `install_options(true)` has `needed == false, noconfirm == true, aur_only == true`, and `FRESH == InstallOptions::default()`.
- `install_options_new_equals_default` (`install`): `InstallOptions::new() == InstallOptions::default()`, and each `with_*` flips only its field (`InstallOptions::new().with_noconfirm(false)` → `(true, false, true)`).
- `official_package_builder_sets_every_field` (`index`): mirror Pacsea's `toolkit_package` (`index.rs:219-227`): `OfficialPackage::new("ripgrep").with_repo("extra").with_arch("x86_64").with_version("14.1.1-1").with_description("grep")`; assert each public field. `OfficialPackage::new("x")` has the four other fields `""`, and `serde_json::to_string` gives `{"name":"x"}` (existing `skip_serializing_if`; pins that an unset field stays absent). `serde_json` is a normal dependency, usable from integration tests.
- `official_index_from_packages_only` (`index`): `OfficialIndex::from_packages(vec![OfficialPackage::new("a").with_repo("core"), OfficialPackage::new("b")])`; `pkgs.len() == 2`, `get("A")` (wave 5) returns repo `core`. Uses no `OfficialIndex { .. }` literal.
- `aur_package_builder_matches_pacsea_test_row` (no feature gate): mirror `pacsea/src/integrations/arch_toolkit/aur.rs:243-251`: `AurPackage::new("paru").with_version("2.0").with_description("helper").with_popularity(Some(3.5)).with_out_of_date(Some(42)).with_orphaned(true).with_maintainer(None)`; assert all seven fields. `AurPackage::new("x")` defaults: `""`, `""`, `None`, `None`, `false`, `None`.
- `security_advisory_builder_matches_pacsea_test_row` (`news`): mirror `pacsea/src/integrations/arch_toolkit/news.rs:160-168` (`ASA-1`, `2026-01-01`, `openssl issue`, summary `None`, url `Some(...)`, `AdvisorySeverity::High`, packages `["openssl"]`); assert all fields. `SecurityAdvisory::new("x")` defaults include `severity == AdvisorySeverity::Unknown` and empty `packages`.

Register the file in `Cargo.toml` only if a `[[test]]` entry is required (it is not: tests without `required-features` are auto-discovered, and per-test `#[cfg]` handles features). Under `--no-default-features` only the `AurPackage` test compiles; that is intended.

### 7.2 Unit tests in `src/env.rs` (SOL-20)

Use the existing `test_support::lock_env()` guard (`src/env.rs:205-…`) for every test that sets a variable.

- Test-only `WarnCounter`: a minimal `tracing::Subscriber` (implement `enabled` → true, `new_span` → `span::Id::from_u64(1)`, `record`, `record_follows_from`, `enter`, `exit` as no-ops, and `event` that increments an `Arc<AtomicUsize>` when `*event.metadata().level() == tracing::Level::WARN`). Run the code under `tracing::subscriber::with_default(counter, || …)`. No new dev-dependency.
- `invalid_timeout_warns_once_and_is_ignored`: `ARCH_TOOLKIT_TIMEOUT=500ms` → `env_timeout() == None` and exactly 1 warn. Fails on baseline (0 warns).
- `invalid_retry_flag_warns`: `ARCH_TOOLKIT_RETRY_ENABLED=flase` (the finder's example) → `None`, 1 warn.
- `valid_and_unset_values_do_not_warn`: `ARCH_TOOLKIT_TIMEOUT=30` → `Some(30 s)`, 0 warns; unset `ARCH_TOOLKIT_MAX_RETRIES` → `None`, 0 warns; `ARCH_TOOLKIT_CACHE_SIZE=""` → `None`, 0 warns.
- `with_env_ignores_invalid_values_with_one_warning_each` (in `src/client.rs` tests, next to `test_arch_client_builder_from_env_*` at `:1449+`): set `ARCH_TOOLKIT_TIMEOUT=abc` and `ARCH_TOOLKIT_MAX_RETRIES=-1`; `ArchClientBuilder::new().timeout(Duration::from_secs(60)).with_env()` keeps the 60 s timeout and the default retry policy, and the counter is 2.
- Non-UTF-8 (`#[cfg(unix)]`): set `ARCH_TOOLKIT_USER_AGENT` to `OsStr::from_bytes(b"\xff")` via the guard (extend `EnvGuard::set` with an `OsStr` variant if needed) → `env_user_agent() == None`, 1 warn.
- **Regression pins stay unchanged:** the existing `test_env_timeout_invalid` (`:360`), `test_env_max_retries_invalid` (`:413`), `test_env_retry_enabled_invalid` (`:448`), `test_env_cache_size_invalid` (`:526`) and every valid-value test must still pass without edits. They pin that invalid values still yield `None`.

### 7.3 Unit tests in `src/types/install.rs`

The existing `install_options_default` test (`needed/noconfirm/aur_only` all `true`) stays and now also covers `new()` through `Default`. Add nothing else there; 7.1 covers the public path.

## 8. Verification

Run on the wave branch, serial heavy Rust jobs, through the launcher:

```bash
flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build bash -c '
  cargo fmt --all -- --check &&
  cargo clippy --all-targets --all-features -- -D warnings &&
  cargo check &&
  cargo test --all-features -- --test-threads=1 &&
  cargo test -- --test-threads=1 &&
  cargo check --no-default-features && cargo test --no-default-features --test public_constructors -- --test-threads=1 &&
  for f in aur index install news; do cargo clippy --no-default-features --features $f --all-targets -- -D warnings || exit 1; done &&
  cargo test --no-default-features --features aur,deps,index,install,news,sandbox -- --test-threads=1 &&
  RUSTDOCFLAGS="-D warnings" cargo doc --all-features --no-deps &&
  cargo test --doc --all-features &&
  cargo semver-checks check-release --release-type minor --default-features &&
  cargo semver-checks check-release --release-type minor --all-features &&
  cargo semver-checks check-release --release-type minor --only-explicit-features --features aur,deps,index,install,news,sandbox &&
  bash dev/scripts/complexity_selftest.sh &&
  bash dev/scripts/complexity_report.sh --quiet --threshold 25 src tests/public_constructors.rs
'
cargo semver-checks --list | grep -i added        # metadata only; expect no lint for added inherent methods
```

Expected: everything exits 0; semver-checks reports no violations (flag spelling per wave 0's pinned version). No dependency changes, so no MSRV rerun is needed beyond wave 0's CI `msrv` job; if `const fn` with struct update on `f64`-bearing structs is rejected at 1.91, run `flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo +1.91 check --all-features` and drop that `const`. Grep checks: `git diff release/0.4.0 -- src | grep -E '^\+.*(non_exhaustive|deprecated)'` is empty; `git diff release/0.4.0 -- src/error.rs` touches only doc comments.

## 9. CHANGELOG and PR file

Under the 0.4.0 section (wave 0's `[Unreleased]` skeleton, renamed `## [0.4.0]` at release):

**Added**
- Constructors and `with_*` builder methods for `OfficialPackage`, `AurPackage` and `SecurityAdvisory`, and `const fn` `InstallOptions::new`/`with_needed`/`with_noconfirm`/`with_aur_only` (usable in `const fn`). Build these types through them instead of struct literals: a later breaking release will mark them `#[non_exhaustive]`, and struct literals will stop compiling then. Migration hint: `InstallOptions { needed: x, noconfirm: true, aur_only: true }` → `InstallOptions::new().with_needed(x)`; `OfficialPackage { name, repo, .. }` → `OfficialPackage::new(name).with_repo(repo)…`; build `OfficialIndex` with `OfficialIndex::from_packages`.

**Changed**
- `ArchClientBuilder::with_env`/`from_env` log a warning naming the variable when an `ARCH_TOOLKIT_*` value is set but cannot be parsed. The value is still ignored.

**Deprecated / Fixed / Security:** nothing from this wave.

PR file: `dev/PR/PR_wave09-api-hygiene.md` from `.github/PULL_REQUEST_TEMPLATE.md`. Summary lists the four findings as in §2, type `feat`, "How to test" = the §8 commands, and a "Pacsea follow-up (wave 11)" note with the call sites in §10. State: no deprecations, no `#[non_exhaustive]` added, semver-checks result.

## 10. Cross-wave dependencies and file ownership

**Files this wave edits:** `src/types/index.rs` (one new `impl OfficialPackage` block only), `src/types/install.rs`, `src/types/package.rs`, `src/types/news.rs`, `src/env.rs`, `src/client.rs` (rustdoc of `from_env`/`from_env_chain`/`with_env` and one test), `src/error.rs` (rustdoc paragraph only), `tests/public_constructors.rs` (new), `CHANGELOG.md`, `dev/PR/PR_wave09-api-hygiene.md`.

**Needs (must merge first):**
- Wave 3: `OfficialIndex::from_packages` (owner wave 3; wave 9 adds no second constructor) and `IndexError` in `src/error.rs` (SON-07 is satisfied by it).
- Wave 5: `OfficialIndex::get` (used in 7.1) and its edits to `src/types/index.rs`/`src/error.rs`. Wave 9 adds no lookup.
- Wave 0: pinned cargo-semver-checks, `#![doc(test(attr(deny(deprecated))))]`, CHANGELOG skeleton.

**Overlap without ordering constraints:** waves 1 and 6 edit `src/client.rs` code (retry/backoff); wave 9 edits only rustdoc and adds a test there. Waves 1, 3, 4, 5 add lines to `src/lib.rs`; wave 9 adds one re-export. Wave 4's `PackageDependencies` already follows this wave's rule (`#[non_exhaustive]`, `const fn new`); wave 3's `IndexFetchOptions`, `RepoFetchFailure`, `IndexFetchReport` too. Nothing to change there. Wave 10 (chrono) does not touch these files.

**Provides to wave 11 (Pacsea migration).** Pacsea literal sites of arch-toolkit types (`/mnt/SSD_NVME_4TB/GitHub/pacsea`, pin `=0.3.0`):

| Pacsea site | Literal | Replacement |
| --- | --- | --- |
| `src/integrations/arch_toolkit/index.rs:182` (`toolkit_index`) | `arch_toolkit::OfficialIndex { pkgs, name_to_idx: HashMap::new() }` + `rebuild_name_index()` | OPEN-2 default: `OfficialIndex::default()`, assign `pkgs`, `rebuild_name_index()` (keeps last-wins); or `from_packages` (first-wins, deliberate change) |
| `src/integrations/arch_toolkit/index.rs:220` (`toolkit_package`) | `arch_toolkit::OfficialPackage { .. }` | `OfficialPackage::new(p.name).with_repo(p.repo).with_arch(p.arch).with_version(p.version).with_description(p.description)` |
| `src/sources/details.rs:503` | `arch_toolkit::OfficialPackage { .. }` (selector) | same builder |
| `src/integrations/arch_toolkit/install.rs:151` (inside `const fn install_options`) | `arch_toolkit::InstallOptions { .. }` | `InstallOptions::new().with_needed(!reinstall).with_noconfirm(true).with_aur_only(true)` (const) |
| `src/integrations/arch_toolkit/aur.rs:243` (test) | `arch_toolkit::AurPackage { .. }` | `AurPackage::new("paru").with_version(..)…` |
| `src/integrations/arch_toolkit/news.rs:160` (test) | `arch_toolkit::SecurityAdvisory { .. }` | `SecurityAdvisory::new("ASA-1").with_date(..)…` |

Nothing is deprecated, so Pacsea's `-D warnings` build does not force these edits; wave 11 makes them anyway (findings wave 11 list). Pacsea's own `OfficialIndex { .. }` literals (`src/index/mod.rs:106,241`, `src/lib.rs:102`, `index.rs:201,290,325`) are Pacsea's type and out of scope. Pacsea keeps its own `reqwest = "0.13.2"` dependency; no `reqwest` re-export is added.

## 11. Risks and rollback

| Risk | Mitigation |
| --- | --- |
| R1: a new inherent method name collides with a downstream trait method on the same type | Possibly-breaking per the Cargo reference; Pacsea has no such trait impl (grep in §4.9). Names follow the common `new`/`with_*` convention. |
| R3: SOL-20 warnings become noisy (one per builder call) | Only fires for set, non-empty, invalid values, i.e. a real misconfiguration; level `WARN` per AGENTS "avoid noisy logs at info level" only applies to normal paths. |
| R4: logging the raw value leaks something sensitive | Values are numeric/boolean settings; `ARCH_TOOLKIT_USER_AGENT` is never parsed, so it only warns for non-UTF-8 and the warning omits the value in that case. |
| R5: `const fn` marking differs from what clippy/rustc accept at MSRV | Follow the compiler (step 3); only `InstallOptions` const-ness is a contract, and it holds (`bool` fields). |
| R6: callers read "no `#[non_exhaustive]` yet" as permission to keep literals | CHANGELOG "Added" states the future break and the migration hint. |

Rollback: revert the wave's merge commit on `release/0.4.0`. All changes are additive; no other wave depends on them except wave 11's Pacsea edits, which then fall back to struct literals (still compiling against 0.4.0).

## 12. Acceptance criteria

- [ ] `OfficialPackage`, `AurPackage`, `SecurityAdvisory` have `new` + `with_*` for every field; `InstallOptions` has `const fn new/with_needed/with_noconfirm/with_aur_only`; `InstallOptions::default()` delegates to `new()` with unchanged values.
- [ ] No second `OfficialIndex` constructor and no new lookup; `from_packages` (wave 3) is used in the test.
- [ ] `tests/public_constructors.rs` builds every listed type without struct literals and includes the `const fn install_options` shape; passes under `--all-features`, the Pacsea projection and `--no-default-features`.
- [ ] Invalid `ARCH_TOOLKIT_*` values emit exactly one `WARN` each and are still ignored; valid, unset and empty values emit none; existing `*_invalid` env tests pass unchanged.
- [ ] `ArchToolkitError` and `IndexError` have no code change from this wave (diff of `src/error.rs` is doc-only).
- [ ] No `#[non_exhaustive]` or `#[deprecated]` added by this wave.
- [ ] New items have What/Inputs/Output/Details rustdoc and `#[must_use]`; the complexity report (cyclomatic and data-flow) shows 0 violations for `src` and `tests/public_constructors.rs`.
- [ ] `arch_toolkit::http::reqwest` exists under `aur` and under `news` alone; no root or `prelude` re-export; `read_bounded_response_text` is not public; the root-glob + `use reqwest::Client` compile test passes.
- [ ] §8 commands all exit 0, including the three `cargo semver-checks check-release --release-type minor` runs.
- [ ] CHANGELOG Added/Changed entries with migration hints; `dev/PR/PR_wave09-api-hygiene.md` lists the wave 11 Pacsea sites.

## 13. Branch

`wave09/api-hygiene`, branched from and merged into `release/0.4.0` after waves 3 and 5.
