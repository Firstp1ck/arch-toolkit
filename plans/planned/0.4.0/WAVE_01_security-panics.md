# Wave 01: security and panics, in place

Status: planned. Base: `main` at `1880a32` (v0.3.0). Target: `release/0.4.0`.

## 1. Goal

Callers of arch-toolkit can today (a) generate a pacman mirrorlist into which one hostile mirror-status row injects `SigLevel = Never` and a new repository section, (b) have a package or repository name such as `--help` parsed by pacman, paru or yay as an option, so `is_installed("--help")` answers `true`, (c) make `check_mirror_health` send its probe to a different host or outside the mirror's base path, and (d) crash the process with a panic from a non-ASCII feed date, a non-ASCII attribute in a news article, a `Duration::MAX` cache TTL, or a huge retry delay. After this wave, hostile mirror URLs are rejected rather than rewritten, every subprocess operand is preceded by `--` and option-shaped names never reach a subprocess, probe URLs provably stay under the mirror base, and the four panics are gone. Every fix is private: no public signature changes, and output for already-valid inputs stays byte-identical.

## 2. Scope

| ID | Sev | One line |
| --- | --- | --- |
| SON-01 | high | `index/mirrors.rs`: reject mirror URLs containing control or whitespace characters, a query, a fragment or userinfo, in `parse_mirror_row` and `valid_mirror_base_url`. |
| AST-17 | medium | `deps/`: add `--` before package operands at every pacman/paru/yay call site and skip the subprocess for names starting with `-`. |
| SON-08 | low | `index/installed.rs`, `index/explicit.rs`, `index/fetch.rs`: same fix for `is_installed`, `is_explicit` and `pacman -Sl`. |
| SOL-04 | medium | `aur/official.rs`: reject probe paths with backslashes or (percent-encoded) dot segments; resolve path-relatively; verify scheme, host, port and base-path prefix after joining. |
| SOL-01 | high | `news/date.rs`: char-boundary-safe time stripping in `normalize_feed_date`. |
| SOL-02 | high | `news/article.rs`: advance by one character, not one byte, in `attribute_value`. |
| SOL-V-01 | medium | `cache/memory.rs`, `cache/disk.rs`: TTL arithmetic that cannot panic or wrap. |
| SOL-07 | low | `client.rs`: saturating retry/backoff arithmetic; fix the wrong "Cap at 2^20" comment. |

**Non-goals**

- No `is_safe_package_name` (or any other name-syntax validation) at the subprocess sites. It accepts lowercase ASCII only (`install/shell.rs:84-90`) and would reject legal uppercase local package names.
- No rejection of "inconsistent" `RetryPolicy` values in `build()` (e.g. `initial_delay_ms > max_delay_ms` keeps working and is capped).
- No URL normalization in mirrorlists (`parsed.as_str()` would change host case, default ports and percent-encoding for valid inputs).
- No subprocess deadlines or output caps (AST-16, wave 5), no `pacman -T` satisfaction (AST-02, wave 2), no `-Qi` failure classification (AST-05, wave 3), no repository inference (AST-18, wave 5), no new index fetch API (wave 3). These waves rewrite some of the same call sites later and must keep this wave's `--` and guard.
- No edits to `install/`: its builders already emit `--` (see 5.3).
- No README, wiki or other `*.md` edits besides `CHANGELOG.md` and the `dev/PR/` file.

## 3. Decisions applied

- **D6:** ships in the single `0.4.0` release; Pacsea migrates in wave 11. This wave deprecates nothing.
- **Ground rule 4 (fix in place):** every fix restores behavior the rustdoc already promises: mirrorlist "generation safe" (`mirrors.rs:353-354`), probes "cannot change mirror authorities or traverse up" (`official.rs:351-355`, `:431-433`), pacman semantics for "is this package installed", and pure functions that do not panic.
- D1-D5, D7-D9 do not apply.

Settled here (not open):

- **Guard semantics (AST-17/SON-08).** A pacman package name cannot start with `-` (makepkg rejects it). An operand starting with `-` is therefore treated exactly as if pacman had reported it "not found": each site takes the branch it already takes when its pacman command fails. The exact result per site is in the table in 6.2. The `cache`-backed paths of `is_installed`/`is_explicit` are unchanged; the guard sits only in front of the subprocess.
- **Batch queries.** `batch_fetch_official_deps` drops option-like names from each chunk instead of returning early. Evidence: `pacman -Si -- glibc --help` exits 1, so one bad name would otherwise fail the whole chunk and, through the existing `break`, every later chunk too.
- **Memory-cache "far future".** Store `expires_at: Option<Instant>` in the private `CacheEntry`; `None` means the TTL could not be represented and the entry never expires. This avoids picking an arbitrary constant and is equivalent to the far-future fallback the findings describe.
- **Probe joining.** Join `"./" + probe_path.trim_start_matches('/')` instead of the bare trimmed path. This forces path-relative resolution so a first segment with a colon (`http:`, `pkg-1:2.0…`) can never be read as a scheme. The post-join check stays as the backstop.
- **Retry delay.** Move the delay computation of `retry_with_policy` into one private pure function so it can be unit-tested with a table and wave 6 can reuse it.

OPEN items: none blocking. One judgment call is recorded as a behavior change (5.4): a caller-built `MirrorInfo` with leading or trailing whitespace in `url` is now omitted from the mirrorlist instead of being emitted with the whitespace. Recommended default: reject (consistent with "reject, do not normalize"); discovery rows keep their existing outer `trim()`.

## 4. Public API changes

None. No public item is added, removed, renamed or changed. New items are crate-private:

```rust
// src/cli_operands.rs (new file), declared in src/lib.rs as:
#[cfg(any(feature = "deps", feature = "index"))]
mod cli_operands;

/// Argument that ends option parsing for pacman, paru and yay.
pub(crate) const END_OF_OPTIONS: &str = "--";

/// What/Inputs/Output/Details rustdoc required.
pub(crate) fn is_option_like(operand: &str) -> bool { operand.starts_with('-') }
```

Plus private helpers named in section 6 (`is_injection_free_mirror_url`, `is_dot_segment`, `ensure_probe_scoped`, `retry_delay_ms`). `install/command.rs` keeps its own private `OPERAND_TERMINATOR`; do not churn it.

`cargo semver-checks check-release` must report no change.

## 5. Behavior changes without compiler signal

### 5.1 Option-like operands (AST-17, SON-08)

| Call | 0.3.0 | 0.4.0 |
| --- | --- | --- |
| `index::is_installed("--help", None)` | `true` (pacman printed usage, exit 0) | `false`, no subprocess |
| `index::is_explicit("-h", _, None)` | `true` | `false`, no subprocess |
| `index::fetch_official_index_for_repos(&["--help"])` (+ async) | `Ok` with 0 packages | `Err(Parse)` naming the repo |
| `deps::is_package_installed_or_provided("--help", ∅, ∅)` | `true` | `false` |
| `deps::get_installed_version("--help")` | `Ok("pacman {")` | `Err(PackageNotFound)` |
| `deps::get_available_version("--help")` | `Some(..)` garbage | `None` |
| `deps::batch_fetch_official_deps(&["a", "--help", "b"])` | `--help` makes pacman print usage | `--help` dropped, `a` and `b` queried |
| `sandbox::analyze_srcinfo` with `depends = --help` | delta `is_installed: true` | `is_installed: false` |

Who sees it: any caller passing option-shaped names; Pacsea only through untrusted `.SRCINFO`/PKGBUILD-derived dependency names (sandbox tab, dependency resolution). Valid names give identical answers.

### 5.2 Subprocess argv now contains `--`

Real pacman, paru and yay accept it (evidence in 6.2), so this is invisible in production. It is visible to **test doubles that match positional arguments**:

- Pacsea `src/index/update.rs:171-185` (`update_merges_preserving_enriched_fields_and_notifies_on_name_changes`): its fake pacman reads `repo="$2"` for `-Sl`. With `pacman -Sl -- core` `$2` is `--`, the fake prints nothing, the index is empty and the test fails. **Wave 11 must change the fake to use the last argument** (`repo="${@: -1}"`) or skip a leading `--`. No other Pacsea fake reads an operand position: `index/installed.rs:138` (`-Qq`), `index/explicit.rs:191,277` (`-Qetq`/`-Qeq`) and `index/enrich.rs:278` (`$1 == "-Si"`, Pacsea's own call) are unaffected.
- arch-toolkit's own `tests/index_integration.rs:31` (`"$*" == "{command}"`) is used only with operand-free commands (`-Qq`, `-Qeq`, `-Qetq`); unaffected.
- The review repro fake `repro/astra/fakebin/pacman` matches `"$*"` strings such as `"-Q foo"` and `"-Si r1 r2"`. Waves 2, 3 and 5 that port those fixtures must write `"-Q -- foo"`, `"-Si -- r1 r2"` etc.

### 5.3 Install command output: unchanged

`install/command.rs` already pushes `--` before operands (`OPERAND_TERMINATOR`, `:27`, `push_operands` `:200-203`, shell fallback `:370-372`); 0.3.0's CHANGELOG already records it. No string a user sees or Pacsea asserts changes. Pacsea tests that assert exact install strings need no update from this wave.

### 5.4 Mirrorlist and mirror discovery (SON-01)

- `fetch_mirrors_from` / `parse_mirrors_from_json` drop rows whose (outer-trimmed) URL contains any `char::is_control` or `char::is_whitespace` character, or parses with a query (including an empty `?`), a fragment, a username or a password.
- `generate_mirrorlist` omits caller-built `MirrorInfo` failing the same check, including URLs with leading or trailing whitespace (previously emitted inside the `Server =` line).
- Every other URL produces byte-identical output (e.g. `https://Mirror.Example:443/arch/` still yields `Server = https://Mirror.Example:443/arch/$repo/os/$arch`).

### 5.5 Mirror health probes (SOL-04)

- `check_mirror_health` returns `Err(InvalidInput)` for probe paths containing `\` or a segment equal to `.`/`..` after case-insensitive `%2e` decoding (`/%2e%2e/x`, `/.%2E/x`, `/./x`).
- A probe path whose first segment contains `:` (e.g. `/http://127.0.0.1:8080/private`, `/pkg-1:2.0-1.pkg.tar.zst`) is now requested under the mirror base (`https://mirror/arch/http://127.0.0.1:8080/private`) instead of at another URL.
- If a joined URL ever leaves the base (scheme, host, port or path prefix differ), that mirror gets an `Invalid` health record.

### 5.6 Panics removed (SOL-01, SOL-02, SOL-V-01, SOL-07)

- `news::normalize_feed_date` (and `parse_arch_news_rss`, `parse_advisories_atom`) return a string instead of panicking for inputs whose 8th-from-last byte is inside a multi-byte character. Pacsea calls these directly.
- `news::extract_article_text` no longer panics on a non-ASCII character at an attribute-name position in `<a>` tags, e.g. typographic quotes.
- Memory cache: a TTL that overflows `Instant` (e.g. `Duration::MAX`) now means "never expires" instead of a panic in debug **and** release. Disk cache: `cached_at + ttl_seconds` saturates; in release builds such entries previously wrapped and looked expired immediately, now they stay valid. Caching is opt-in and inactive for Pacsea.
- `retry_with_policy`: with `initial_delay_ms ≥ 2^44` or a huge `Retry-After`, the delay saturates and is capped at `max_delay_ms` instead of panicking (debug) or wrapping to ~0 ms and retrying immediately (release). `increase_archlinux_backoff(Some(u64::MAX))` caps at 60 s instead of panicking (debug).

## 6. Implementation steps

Do the steps in this order; each is independently testable. Write the failing tests of section 7 first for each step.

### 6.1 Shared operand guard

1. Create `src/cli_operands.rs` with `END_OF_OPTIONS` and `is_option_like` (section 4), module rustdoc saying why: pacman/paru/yay use getopt-style parsing, so operands must follow `--`, and no valid package or repository name starts with `-`. Add unit tests in the file (`"-x"`, `"--help"`, `"-"` → true; `"foo"`, `""`, `"Foo-Bar"`, `"a-"` → false).
2. Declare it in `src/lib.rs` beside the other private modules, gated `#[cfg(any(feature = "deps", feature = "index"))]`. Check `--no-default-features --features deps` and `--features index` each compile without `dead_code` warnings.

### 6.2 Every operand-taking subprocess site

Exhaustive list. `grep -rn 'Command::new' src` at `1880a32` gives 25 `Command::new` expressions: 17 operand-taking command expressions pass caller- or data-derived operands, represented by the 16 rows below, plus 8 unchanged command expressions (listed after the table).

Rule for each row: change `.args([FLAG, name])` to `.args([FLAG, END_OF_OPTIONS, name])` and, immediately before building the `Command`, add `if is_option_like(name) { <result>; }` with a `tracing::debug!` naming the skipped operand. Keep all existing log text.

| # | File:line (Command / args) | Function (public entry) | argv after | Guard result for `-name` (= existing failure branch) |
| --- | --- | --- | --- | --- |
| 1 | `src/deps/query.rs:207/208` | `check_if_provided` (← `is_package_installed_or_provided`) | `pacman -Qqo -- name` | `None` |
| 2 | `src/deps/query.rs:299/300` | `get_installed_version` | `pacman -Q -- name` | `Err(PackageNotFound { package })` |
| 3 | `src/deps/query.rs:470/471` | `get_available_version` | `pacman -Si -- name` | `None` |
| 4 | `src/deps/source.rs:46/47` | `determine_dependency_source`, not-installed branch | `pacman -Si -- name` | fall through to the existing `(DependencySource::Aur, false)` return |
| 5 | `src/deps/source.rs:96/97` | `determine_dependency_source`, installed branch | `pacman -Qi -- name` | skip to the existing default heuristic (as the `_ =>` arm) |
| 6 | `src/deps/reverse.rs:550/551` | `fetch_pkg_info` (← `ReverseDependencyAnalyzer`, `has_installed_required_by`, `get_installed_required_by`) | `pacman -Qi -- name` | `Err(Parse("pacman -Qi {name} skipped: operand starts with '-'"))` |
| 7 | `src/deps/resolve.rs:157-160` | `batch_fetch_official_deps` | `pacman -Si -- n1 n2 …` | filter option-like names out of each chunk; `continue` if the chunk is then empty |
| 8 | `src/deps/resolve.rs:351/352` | `resolve_local_package_deps` (← `DependencyResolver::resolve`) | `pacman -Qi -- name` | `Ok(Vec::new())` |
| 9 | `src/deps/resolve.rs:411/412` | `resolve_official_package_deps` (← `resolve`) | `pacman -Si -- name` | `Err(Parse("pacman -Si failed for {name}: operand starts with '-'"))` |
| 10 | `src/deps/resolve.rs:473/474` | `try_helper_resolution` (paru/yay, ← `resolve`) | `<helper> -Si -- name` | `None` |
| 11 | `src/deps/resolve.rs:752/753` | `fetch_package_conflicts`, local | `pacman -Qi -- name` | `Vec::new()` |
| 12 | `src/deps/resolve.rs:770/771` | `fetch_package_conflicts`, official | `pacman -Si -- name` | `Vec::new()` |
| 13 | `src/deps/resolve.rs:792/793`, `:812/813` | `fetch_package_conflicts`, AUR via paru, yay | `paru -Si -- name`, `yay -Si -- name` | one guard at the top of `fetch_package_conflicts` returning `Vec::new()` covers 11-13 |
| 14 | `src/index/installed.rs:169/170` | `is_installed` (no-cache path) | `pacman -Q -- name` | `false` |
| 15 | `src/index/explicit.rs:188-195` | `is_explicit` (no-cache path) | `pacman -Qet -- name` / `pacman -Qe -- name` | `false` |
| 16 | `src/index/fetch.rs:333/334` | `fetch_via_pacman` (← `fetch_official_index*`) | `pacman -Sl -- repo` | `Err(Parse("pacman -Sl {repo} skipped: repository name starts with '-'"))` |

(Row 13 covers two `Command` expressions, so the 16 rows represent 17 operand-taking command expressions. The single top-level guard in `fetch_package_conflicts` covers four of them: rows 11, 12 and both expressions of row 13.)

Notes per row:

- Row 2: the guard result matches the `!status.success()` branch at `query.rs:308-312`.
- Row 6: the guard returns the same variant as the existing failure branch (`reverse.rs:560-565`), so every caller (`reverse.rs:254-262`, `:684-692`, `:725-733`) keeps its handling. Wave 3 (AST-05) must classify this guard as `NotFound` (a skip), not as `Failed`.
- Row 9: `resolve_official_package_deps` errors on pacman failure today; keep that.
- Row 15: `args` is a `&[&str]` match; add `END_OF_OPTIONS` inside both arms. The existing `tracing::debug!("Running: pacman {:?}", args)` will now show `--`; that is fine.
- Row 16: put the guard inside the `for repo in repos` loop before the `Command`. Do not touch the strict all-or-nothing behavior (SON-02 is wave 3).
- Keep `tracing` at `debug!` for guard hits (no `info!` noise).

Non-operand sites (no change): `query.rs:41` (`-Qq`), `:111` (`-Qu`), `:360` (`-Q`), `:418` (`-Qqm`); `installed.rs:41` (`-Qq`); `explicit.rs:52` (`-Qetq`/`-Qeq`); `resolve.rs:222` (`is_command_available`: fixed program names `paru`/`yay`, fixed arg `--version`); `types/install.rs:226` (`CommandSpec::to_command` runs a caller-built spec; the crate's builders already emit `--`). `sandbox/` and `install/` spawn nothing themselves; `sandbox::analyze_*` reach row 1 via `is_package_installed_or_provided`.

Evidence that each tool honors `--` for each subcommand used (host: pacman 7.1.0.r9.g54d9411-4, yay 13.1.0-1; `LC_ALL=C`, read-only):

| Command | Result |
| --- | --- |
| `pacman -Q -- --help` | `error: package '--help' was not found`, exit 1 (without `--`: usage, exit 0) |
| `pacman -Qi -- --help` | not found, exit 1 (without `--`: exit 0) |
| `pacman -Qe -- <explicit pkg>` / `pacman -Qet -- <leaf pkg>` | exit 0 with the package line (without `--`, `-Qe --help` exits 0) |
| `pacman -Qqo -- /usr/bin/pacman` | `pacman`, exit 0; `pacman -Qqo -- --help` exit 1 |
| `pacman -Si -- glibc`; `pacman -Si -- glibc bash` | normal output, 2 `Name` blocks (without `--`, `-Si --help` exits 0) |
| `pacman -Si -- glibc --help` | exit 1 (one unknown name fails the batch: why row 7 filters) |
| `pacman -Sl -- core`; `pacman -Sl -- --help` | rows; exit 1 |
| `yay -Qi -- yay`; `yay -Qi -- --help` | normal; `error: package '--help' was not found` |
| `yay --repo -Si -- glibc`; `yay --aururl http://127.0.0.1:9 --aurrpcurl http://127.0.0.1:9/rpc -Si -- glibc` | normal `-Si` output, exit 0 |
| same AUR-disabled `yay … -Si -- --help` | yay queries AUR for the literal target `--help` (`arg[]=--help`), exit 1; without `--`, `yay … -Si --help` prints pacman's usage, exit 0 |
| paru (not installed on this host) | Source evidence: `Morganamilo/paru` `src/command_line.rs` `parse_arg` (master `df7d6d7831`, release v2.2.1): `if arg == "--" { *end_of_ops = true; … }` and every later argument is pushed to `targets`. |

No helper needs an alternative guard. The `is_option_like` early return is defense in depth for any helper version that mishandles `--`.

### 6.3 SON-01: mirror URL rejection (`src/index/mirrors.rs`)

1. Add one private helper (What/Inputs/Output/Details rustdoc, complexity trivially < 25):

   ```rust
   fn is_injection_free_mirror_url(raw: &str, parsed: &reqwest::Url) -> bool {
       !raw.chars().any(|c| c.is_control() || c.is_whitespace())
           && parsed.query().is_none()
           && parsed.fragment().is_none()
           && parsed.username().is_empty()
           && parsed.password().is_none()
   }
   ```

   Why the raw string: `Url::parse` silently removes tabs and newlines (verified with `url 2.5.7`: `"https://a.example/a\tb/"` parses to `/ab/`, `"…/x\nServer = …"` parses OK), while the crate emits the raw string.
2. `parse_mirror_row` (`:274-302`): after the existing scheme check, `if !is_injection_free_mirror_url(raw_url, &parsed_url) { return None; }`. Keep the existing outer `.trim()` and the stored value `raw_url.trim_end_matches('/')`.
3. `valid_mirror_base_url` (`:357-365`): same check on `url` (the `trim_end_matches('/')` value) after the scheme check. Still return `url.to_string()` (no normalization).
4. Update both rustdoc `Details` to state the rejected classes and that accepted URLs are emitted verbatim.

### 6.4 SOL-04: probe URL scoping (`src/aur/official.rs`)

1. Add `fn is_dot_segment(segment: &str) -> bool`: replace every ASCII-case-insensitive `%2e` with `.`, then compare with `"."` or `".."` (this matches the WHATWG single-/double-dot segment definition; no new dependency).
2. `validate_probe_request` (`:356-374`): replace the literal `".."` test with `probe_path.contains('\\') || probe_path.split('/').any(is_dot_segment)`. Keep the leading-`/`, `?`, `#` and `max_mirrors` checks and the existing error text, extended to "…without query, fragment, backslash, or dot segments".
3. `mirror_probe_url` (`:434-451`): join `format!("./{}", probe_path.trim_start_matches('/'))`. Verified with `url 2.5.7` against base `https://mirror.example/arch/`: `"./core/os/x86_64/core.db"` gives the same URL as today; `"./http://127.0.0.1:8080/private"` gives `https://mirror.example/arch/http://127.0.0.1:8080/private` (bare: `http://127.0.0.1:8080/private`); `"./pkg-1:2.0-1.pkg.tar.zst"` stays under `/arch/` (bare: parsed as scheme `pkg-1`); `%2e%2e`, `.%2E` and a single `\` still escape the base even with `./` (`https://mirror.example/private`, `/x`, `/evil.example/x`), which is why step 2 rejects them.
4. Add `fn ensure_probe_scoped(base: &Url, joined: &Url) -> Result<()>`: `Err(InvalidInput("mirror health probe URL left the mirror base: {joined}"))` unless `scheme`, `host_str`, `port_or_known_default` are equal and `joined.path().starts_with(base.path())`. Call it on the join result. Errors become the existing per-mirror `Invalid` record via `invalid_mirror_health` (`:508`).
5. Update the rustdoc of `check_mirror_health` `# Errors` and both helpers.

### 6.5 SOL-01: `src/news/date.rs:62-71`

Replace `let time_part = &t[n - 8..n];` with `if let Some(time_part) = t.get(n - 8..) { … }` around the existing `looks_time` block. If byte `n-8` is not a char boundary, the last 8 bytes cannot be the ASCII `HH:MM:SS`, so skipping the strip is the correct result. `t.as_bytes()[n - 9]` and `truncate(n - 9)` stay safe: they run only when `time_part` is 8 ASCII chars, so byte `n-9` is checked to be ASCII space. Add a one-line comment saying this. Wave 10 (chrono replacement) must keep this guard.

### 6.6 SOL-02: `src/news/article.rs:734-736`

Replace `remaining = &remaining[1..];` with

```rust
let skip = remaining.chars().next().map_or(1, char::len_utf8);
remaining = &remaining[skip..];
```

(`remaining` is non-empty inside the loop, so `skip` is always a char boundary.)

### 6.7 SOL-V-01: cache TTL (`src/cache/memory.rs`, `src/cache/disk.rs`)

1. `memory.rs:19-24`: `expires_at: Option<Instant>` with doc "`None` = TTL beyond `Instant`'s range; never expires".
2. `memory.rs:154`: `let expires_at = Instant::now().checked_add(ttl);`.
3. `memory.rs:123` (`get`) and `:84` (`cleanup_expired`): `entry.expires_at.is_some_and(|at| at < now)`.
4. `disk.rs:154`: `entry.cached_at.saturating_add(entry.ttl_seconds) < now`.

### 6.8 SOL-07: retry arithmetic (`src/client.rs`)

1. Extract from `retry_with_policy` (`:380-395`) a private pure function with full rustdoc:

   ```rust
   fn retry_delay_ms(policy: &RetryPolicy, attempt: u32, retry_after_seconds: Option<u64>, jitter_ms: u64) -> u64
   ```

   Body: `retry_after.saturating_mul(1000).min(policy.max_delay_ms)` when `Some`, else `policy.initial_delay_ms.saturating_mul(1u64 << attempt.min(20)).min(policy.max_delay_ms)`; return `base.saturating_add(jitter_ms)`. Replace the comment at `:384` with a correct one: the exponent is capped at 20 so the shift cannot overflow, and the multiplication saturates. `retry_with_policy` keeps drawing jitter with `random_range(0..=policy.jitter_max_ms)` and logs `base_delay_ms`/`jitter_ms` as before (log `retry_delay_ms(policy, attempt, ra, 0)` as base).
2. `increase_archlinux_backoff` (`:138-165`): `retry_after.saturating_mul(1000)`, `limiter.current_backoff_ms.saturating_mul(2)`, `limiter.consecutive_failures.saturating_add(1)`.
3. Do not touch `RetryPolicy`, its builder or `ArchClientBuilder::build()`.

### 6.9 Final

Run section 8, write CHANGELOG and PR file (section 9).

## 7. Tests

Tests fall into three evidence classes, and each test name below belongs to exactly one:

1. **Reproduction:** at least one per finding, through an existing public or crate entry point. It must be observed to fail (wrong answer, or panic in the debug build) on `1880a32` before the fix, and pass after it. Record the observed failure in the PR file.
2. **Compatibility (marked "regression"):** valid-input behavior. It passes before and after the fix.
3. **New-helper unit tests** (for example `is_option_like`, `ensure_probe_scoped`, `retry_delay_ms`): they pass once the helper exists. They do not exist on the baseline and claim no baseline failure.

Expected values come from the real tools on this host, the WHATWG URL rules, or captured 0.3.0 output, not from the new code.

### 7.1 Fake-tool tests (AST-17, SON-08)

Hermetic rules: use the wave-0 helper exactly as specified in `WAVE_00_verification-foundation.md` step 6a (`src/test_support.rs`, included in integration tests as `tests/common/mod.rs` → `common::fake_tools`). Each test creates its own `FakeTools::new()` (a `tempfile::TempDir`, never a fixed path) and holds `isolate_path()`'s `ToolPathGuard` for its whole duration, including across `.await`. `isolate_path` sets `PATH` to the fake directory only, so the host's real `pacman`/`paru`/`yay` are never reached; there is no prepend mode and none is needed. Within one test binary, `TOOL_PATH_LOCK` is the only PATH lock: when a test file gains `mod common;`, remove any local `PATH_MUTEX`/`PathGuard` from that file. Run with `--test-threads=1`. Fakes are built with `canned(name, replies, fallback)`, whose patterns match the argv with every standalone `--` removed (so `("-Q foo", …)` answers both `-Q foo` and `-Q -- foo`); the `--` itself is asserted through `invocations(name)`, which returns the raw argv in call order. The fallback for unknown operands is `FakeReply::fail(1, "error: package 'X' was not found\n")`. Where a test needs the host evidence contract from 6.2 (an `-h`, `--help` or `--version` argument before the first `--` prints usage and exits 0), build that tool with `script(name, body)`, a bash body after the logging prelude. Assertions about "no call" mean no operand-taking invocation (`-Q`, `-Qi`, `-Qqo`, `-Si`, `-Qe*`, `-Sl` with an operand) for the option-like name; operand-free calls such as `-Qq` that the entry point already makes before the guarded site are allowed and must be answered by the fake.

In `tests/index_integration.rs` (feature `index`):

- `son08_is_installed_option_like_name_is_false_without_subprocess`: `is_installed("--help", None) == false`, pacman argv log empty.
- `son08_is_installed_passes_end_of_options`: fake knows `foo`; `is_installed("foo", None) == true`; argv `["-Q", "--", "foo"]`.
- `son08_is_explicit_passes_end_of_options`: `LeafOnly` → `["-Qet", "--", "foo"]`, `AllExplicit` → `["-Qe", "--", "foo"]`; `is_explicit("-h", AllExplicit, None) == false` with no call.
- `son08_fetch_repos_option_like_repo_is_err`: `fetch_official_index_for_repos(&["--help"])` is `Err`; no call.
- `son08_fetch_repos_passes_end_of_options` (regression for output): fake `-Sl -- core` prints `core acl 2.4.0-1 [installed]`; result has `acl` in repo `core`; argv `["-Sl", "--", "core"]`.
- Regression: the existing `-Qq`/`-Qeq`/`-Qetq` tests stay green unchanged.

In `tests/deps_integration.rs` (feature `deps`, plus `aur` where noted):

- `ast17_installed_or_provided_option_like_is_false`: `is_package_installed_or_provided("--help", ∅, ∅) == false`, no call. Port of `repro/astra/verify_astra_host.rs::ast17_option_operand_injection`, made hermetic with the fake.
- `ast17_installed_or_provided_passes_end_of_options`: fake `-Qqo -- libfoo.so` prints `libfoo`; result `true`; argv `["-Qqo", "--", "libfoo.so"]`.
- `ast17_get_installed_version_option_like_is_not_found`: `Err(ArchToolkitError::PackageNotFound { .. })` for `"--help"`; `get_installed_version("foo")` with fake `foo 1.2-1` → `Ok("1.2")` (regression: current pkgrel stripping kept; wave 2 changes it) and argv `["-Q", "--", "foo"]`.
- `ast17_get_available_version_passes_end_of_options`: `None` for `"-x"`; argv `["-Si", "--", "foo"]` for a valid name.
- `ast17_dependency_source_option_like_has_no_subprocess`: `determine_dependency_source("--help", &∅) == (DependencySource::Aur, false)`, no call; installed `foo` → argv `["-Qi", "--", "foo"]`.
- `ast17_required_by_option_like`: both public wrappers first run operand-free `pacman -Qq` (`src/deps/reverse.rs:679`, `:720` → `src/deps/query.rs:41`), so the fake answers `-Qq` with a deterministic set `"root\nlib\n"`. For `"--help"`: `has_installed_required_by("--help") == false`, `get_installed_required_by("--help")` is empty, and `invocations("pacman")` contains `-Qq` calls but no `-Qi` call. For the valid name `lib`: the fake answers `-Qi lib` with a fixture containing `Name            : lib` and `Required By     : root`; `has_installed_required_by("lib") == true`, `get_installed_required_by("lib") == ["root"]`, and the log contains `["-Qi", "--", "lib"]`. Keep the guard at the command boundary (row 6); do not add wrapper guards.
- `ast17_batch_official_deps_filters_option_like`: `batch_fetch_official_deps(&["r1", "--help", "r2"])` gives entries for `r1` and `r2`; argv `["-Si", "--", "r1", "r2"]`. `&["--help"]` alone → empty map, no call.
- `ast17_conflicts_pass_end_of_options`: `Official { repo: "local" }` → `["-Qi", "--", "x"]`; `Official { repo: "extra" }` → `["-Si", "--", "x"]`; `Aur` with fake `paru` and `yay` (paru prints no conflicts) → `paru` argv contains `["-Si", "--", "x"]` and `yay` likewise (ignore the `--version` probe lines from `is_command_available`); `"-x"` → empty, no `-Si` call recorded.
- `ast17_resolver_passes_end_of_options`: `DependencyResolver::resolve` on `PackageRef`s with sources local, `extra` and AUR (fake `paru`) records `["-Qi", "--", …]`, `["-Si", "--", …]` and `paru ["-Si", "--", …]`. The fake also answers the operand-free calls `resolve` makes (`-Qq`, `-Qu`, `-Q`, `-Qqm`).

In `tests/sandbox_integration.rs` (feature `sandbox`):

- `ast17_srcinfo_option_like_depend_is_not_installed`: `.SRCINFO` with `depends = --help`; the delta for `--help` has `is_installed == false`; the fake records no `-Qqo` for it.

### 7.2 SON-01 (`src/index/mirrors.rs` tests and `tests/index_integration.rs`)

- Port `repro/sonnet/verify_son.rs::son01_caller_built_mirrorinfo_newline_reaches_server_line` with the assertion inverted: for the newline URL `generate_mirrorlist` output is exactly the two header lines.
- Port `son01_discovery_json_newline_reaches_server_line` (wiremock on loopback, hermetic): all seven hostile rows (`\n`, `\t`, `\r`, `?q`, `#frag`, `user:pw@`, literal space) are absent from `fetch_mirrors_from` results; add one valid row that must remain.
- `son01_every_server_line_is_well_formed` (property-style loop, no new dependency): for each bad character in `['\n', '\r', '\t', '\u{b}', '\u{c}', '\u{0}', '\u{85}', '\u{a0}', '\u{2028}', ' ']` at each of three positions (host, path middle, end) of `https://m.example/arch`, plus `?`, `?q`, `#f`, `u@`, `u:p@`: every non-comment line of `generate_mirrorlist` starts with `Server = https://` and ends with `/$repo/os/$arch`, and the line count equals accepted mirrors + 2.
- Regression `son01_valid_urls_are_byte_identical`: corpus `https://a.example/arch`, `https://Mirror.Example:443/arch/`, `https://b.example/pub/archlinux/`, `https://c.example/%7Euser/arch`. The expected text is captured by running 0.3.0 (`git stash` or a `1880a32` worktree) before the change and pasted as literals.
- Keep the existing mirrors tests green. Do not port `son01_emit_mirrorlist_with_injected_section_for_pacman_conf`; it needs `pacman-conf` and an env var.

### 7.3 SOL-04 (`src/aur/official.rs` tests, features `aur,index`)

- Port `repro/sol/verify-sol-tests.diff::sol04_probe_paths_cannot_leave_mirror_authority_or_base` and add the single-backslash probe `"/\\evil.example/x"` plus `"/.%2E/x"` and `"/./x"`. Expected: `validate_probe_request` is `Err` for the backslash and dot cases; `/http://127.0.0.1:8080/private` is accepted and resolves to `https://mirror.example/arch/http://127.0.0.1:8080/private`.
- Port `sol04_probe_path_sends_request_to_other_server` (two loopback wiremock servers): `other` receives 0 requests.
- `sol04_join_escape_is_invalid_record`: call `ensure_probe_scoped` directly with a base and a joined URL on another host/port/path prefix → `Err(InvalidInput)`.
- Regression: `/core/os/x86_64/core.db` against bases `https://mirror.example/arch/` and `https://mirror.example/arch` → `https://mirror.example/arch/core/os/x86_64/core.db`; `/pkg-1:2.0-1.pkg.tar.zst` stays on `mirror.example` under `/arch/`. The existing `rejects_invalid_probe_requests` stays green.

### 7.4 Panics

- SOL-01 (`src/news/date.rs` tests): port `sol01_non_ascii_date_does_not_panic`, asserting `normalize_feed_date("é1234567") == "é1234567"` (nothing to strip: no ` +` and no time suffix); port `sol01_rss_parser_survives_non_ascii_pubdate` and `fable_atom_parser_survives_boundary_splitting_updated` (`items.len() == 1`, date `"é1234567"`). Regression: existing date tests, plus `"Thu, 21 Aug 2025 12:34:56 +0000"` → `"2025-08-21"` and the side variant `"21 août 2025 à 12h"` unchanged versus 0.3.0 output.
- SOL-02 (`src/news/article.rs` tests): port `sol02_non_ascii_attribute_name_does_not_panic` (`"<a é='x' href='/ok'>text</a>"` → `"[text](https://archlinux.org/ok)"`, as the verifier wrote it). Add `sol02_smart_quotes_before_href`: `<a title=“foo bar” href="/x">text</a>` → `"[text](https://archlinux.org/x)"`. Reference: HTML tokenization ends an unquoted value at whitespace, so `href` is still a separate attribute. Add a unit test that `attribute_value("é='x' href='/ok'", "href") == Some("/ok")`.
- SOL-V-01: port `solv_huge_ttl_does_not_panic` into `src/cache/memory.rs` tests (`set` with `Duration::MAX`, then `get` returns the value; `cleanup_expired` keeps it). Add `disk_huge_ttl_is_not_expired` in `src/cache/disk.rs` tests (feature `cache-disk`): `DiskCache::is_expired(&DiskCacheEntry { data: "x".into(), cached_at: <now>, ttl_seconds: u64::MAX }) == false`, and `cached_at: 0, ttl_seconds: 1` is expired (regression).
- SOL-07 (`src/client.rs` tests, feature `aur`): table test for `retry_delay_ms`: `(initial 1000, attempt 0..3, max 30000)` → 1000, 2000, 4000, 8000 (regression, matches today); `(initial 1<<63, attempt 3, max 1)` → 1; `(retry_after Some(u64::MAX), max 30000)` → 30000; `(base saturated, jitter u64::MAX)` → `u64::MAX`, no panic. Port `sol07_increase_backoff_with_huge_retry_after`: after `increase_archlinux_backoff(Some(u64::MAX))` the limiter's `current_backoff_ms == ARCHLINUX_MAX_BACKOFF_MS`; always call `reset_archlinux_backoff()` at the end (the limiter is a process-global static). Reproduction `sol07_retry_with_huge_initial_delay_and_tiny_cap` (replaces the verifier's fixed-port `127.0.0.1:1` version, which a stray listener could satisfy without reaching the overflow): start an ephemeral loopback `wiremock::MockServer` that answers every request with 503. Build a `reqwest::Client` with `.no_proxy()` and `.timeout(Duration::from_secs(2))`. The retried operation sends one GET, applies `error_for_status()`, and maps the error into the existing retryable variant that `retry_with_policy` retries for HTTP 5xx (`src/client.rs:239-255`). Policy: `max_retries = 3`, `initial_delay_ms = 1 << 63`, `max_delay_ms = 1`, `jitter_max_ms = 0`. Before the fix, the debug build panics with an arithmetic overflow at the delay multiplication on a later attempt (`src/client.rs:384`); record that. After the fix: the result is `Err`, and the server's `received_requests()` count and an `AtomicUsize` operation counter are both exactly 4. The pure `retry_delay_ms` table above stays as a separate new-helper test. These overflows panic only in debug, so run them in the normal debug `cargo test`.

## 8. Verification

Run through the host launcher (one heavy Rust job at a time, at most 4 jobs):

```bash
t3-build cargo fmt --all -- --check
t3-build cargo clippy --all-targets --all-features -- -D warnings
t3-build cargo check
t3-build cargo test -- --test-threads=1
t3-build cargo test --all-features -- --test-threads=1
for f in deps index sandbox news aur "aur,index" "aur,cache-disk" "aur,deps,index,install,news,sandbox"; do
  t3-build cargo clippy --no-default-features --features "$f" --all-targets -- -D warnings
  t3-build cargo test --no-default-features --features "$f" -- --test-threads=1
done
t3-build cargo test --no-default-features -- --test-threads=1
RUSTDOCFLAGS="-D warnings" t3-build cargo doc --all-features --no-deps
t3-build cargo semver-checks check-release   # installed by wave 0; expect "no semver update required"
```

Expected: all clean and green; semver-checks reports no API change. No dependency changes, so no MSRV run is required (only `str::get`, `saturating_*`, `checked_add`, `Option::is_some_and`, all far below 1.91). Grep check: `grep -rn 'Command::new' src` still lists 25 sites, and every operand-taking one in 6.2 has `END_OF_OPTIONS` in its args.

Pacsea check (read-only, local): with a path override to this branch, `cargo test` in Pacsea fails only `index::update::tests::update_merges_preserving_enriched_fields_and_notifies_on_name_changes` (5.2); record it for wave 11, do not change Pacsea in this wave.

## 9. CHANGELOG and PR file

Add under the 0.4.0 section of `CHANGELOG.md` (`## [Unreleased]` until the release is cut; wave 0 adds the `[0.3.0]` heading):

```markdown
### Security

- Mirrorlist generation and mirror discovery now reject mirror URLs containing control or whitespace characters, a query, a fragment or user credentials. Previously one crafted row could inject `pacman.conf` directives such as `SigLevel = Never` or a new repository section. Accepted URLs are emitted unchanged.
- Package and repository names are now passed to pacman, paru and yay after `--`, and names starting with `-` are never passed to them. Previously a name such as `--help` was parsed as an option, so `is_installed("--help")` and `is_package_installed_or_provided("--help", ..)` returned `true` and `fetch_official_index_for_repos(&["--help"])` returned an empty index.
- `check_mirror_health` rejects probe paths containing backslashes or dot segments (including percent-encoded `%2e%2e`) and checks that every probe URL stays on the mirror's scheme, host, port and base path.

### Fixed

- `normalize_feed_date`, `parse_arch_news_rss` and `parse_advisories_atom` no longer panic on dates with multi-byte characters near the end.
- `extract_article_text` no longer panics on non-ASCII characters (for example typographic quotes) between attributes of a link.
- A cache TTL too large for `Instant` (for example `Duration::MAX`) now means "never expires" instead of panicking; disk-cache expiry no longer overflows.
- Retry and backoff delays saturate and are capped instead of overflowing; huge `initial_delay_ms` or `Retry-After` values no longer panic in debug builds or wrap to an immediate retry in release builds.
- Mirror probe paths whose first segment contains `:` are now requested under the mirror base URL.

### Changed

- Option-like names now give "not found" answers: `deps::get_installed_version` returns `PackageNotFound`, `get_available_version` returns `None`, and `batch_fetch_official_deps` skips them. Test doubles for pacman that read operands by position must expect `--` before them (for example `pacman -Sl -- core`).
```

No "Deprecated" or "Added" entries; no migration hints are needed.

PR file: create `dev/PR/PR_wave01-security-panics.md` from `.github/PULL_REQUEST_TEMPLATE.md`. Summary lists the eight finding IDs with one line each; type: `fix`; "How to test" lists the section 8 commands; checklist ticked from evidence; a "Behavior changes" note copying 5.1, 5.2 (Pacsea fake) and 5.4. No "Deprecated" section.

## 10. Cross-wave dependencies and file ownership

Files edited: `src/lib.rs` (one `mod` line), `src/cli_operands.rs` (new), `src/deps/query.rs`, `src/deps/source.rs`, `src/deps/reverse.rs`, `src/deps/resolve.rs`, `src/index/installed.rs`, `src/index/explicit.rs`, `src/index/fetch.rs`, `src/index/mirrors.rs`, `src/aur/official.rs`, `src/news/date.rs`, `src/news/article.rs`, `src/cache/memory.rs`, `src/cache/disk.rs`, `src/client.rs`, `tests/{deps,index,sandbox}_integration.rs`, `CHANGELOG.md`, `dev/PR/PR_wave01-security-panics.md`.

Needs from wave 0 (contract checked against `WAVE_00_verification-foundation.md` step 6a):

- `src/test_support.rs` (`pub(crate) mod test_support`, `cfg(all(test, unix))`) and `tests/common/mod.rs` exposing it as `common::fake_tools`. API used here: `FakeTools::{new, canned, script, invocations, invocation_count, isolate_path}`, `FakeReply::{ok, fail, new}`, `ToolPathGuard`.
- `isolate_path` replaces `PATH` with the fake directory only (the replacement mode these tests need); scripts are `#!/bin/bash` with `export PATH=/usr/bin:/bin` and log raw argv to `<dir>/.invocations.log`.
- `canned` matches argv with standalone `--` removed, so wave-0 fixtures (including the SON-16 `-Sl core` fakes) keep working after this wave adds `--`; this wave does not edit them and asserts `--` only through `invocations`.
- One `TOOL_PATH_LOCK` per test binary. When this wave adds `mod common;` to `tests/deps_integration.rs` or `tests/sandbox_integration.rs`, any local PATH mutex in that file is removed so the binary keeps one lock. `tests/index_integration.rs` is already migrated by wave 0.
- `cargo semver-checks` available (wave 0, SON-05); clippy gate green (SON-V-01).

Provides to later waves:

- `crate::cli_operands::{END_OF_OPTIONS, is_option_like}` as the single guard. Wave 5 (AST-16 command runner) should move it into the runner or call it there, keeping both `--` and the early return at all 17 operand-taking command expressions.
- Wave 2 (AST-02, `pacman -T -- <spec>…`) replaces row 1 and must keep `--`; specs such as `foo>=1` never start with `-`, but apply `is_option_like` to the name part.
- Wave 3: the new `fetch_official_index_with` must reuse `fetch_via_pacman`'s guard and `--`; AST-05 must classify row 6's guard as `NotFound`.
- Wave 6 (SOL-05/06) edits `client.rs` around `increase_archlinux_backoff` and the retry loop; it builds on `retry_delay_ms`.
- Wave 7 edits `cache/memory.rs`/`disk.rs` (SOL-09 promotion with remaining TTL must handle `expires_at: None`).
- Wave 8 edits `news/article.rs` (SOL-V-03); wave 10 rewrites `news/date.rs` and must keep the SOL-01 inputs in its golden tests.
- Wave 11 (Pacsea): fix the `repo="$2"` fake in `src/index/update.rs:174`.

Order: wave 0 → wave 1 → waves 2, 3, 5, 6, 7, 8, 10 for the shared files above. Wave 1 must not run as a concurrent writer with waves 2, 3, 5 (`deps/`, `index/fetch.rs`), 6 (`client.rs`), 7 (`cache/`), 8 (`news/article.rs`) or 10 (`news/date.rs`).

## 11. Risks and rollback

| Risk | Mitigation |
| --- | --- |
| An exotic AUR helper version mishandles `--` | `is_option_like` keeps option-shaped names away regardless; paru and yay verified (6.2). Only paru/yay are spawned. |
| Downstream test doubles break on `--` (Pacsea `update.rs:174`) | Documented in 5.2 and CHANGELOG; wave 11 fixes Pacsea in the same release. |
| A real mirror URL with a query string or credentials disappears from generated mirrorlists | Correct for a pacman `Server` base URL; CHANGELOG "Security" explains it. |
| A legitimate probe path with `%2e` segments is now rejected | Only exact dot segments are rejected, not `%2e` inside a longer segment; documented. |
| Memory-cache `Option<Instant>` misses a comparison site | Only three uses exist (`memory.rs:84,123,154`); the compiler flags each. |
| Retry refactor changes delays for normal policies | Table test pins today's values for default-scale inputs. |

Rollback: each finding is a separate commit (suggested order 6.1/6.2, 6.3, 6.4, 6.5, 6.6, 6.7, 6.8), so `git revert <commit>` on the wave branch or `release/0.4.0` removes one fix without touching the others. No data format or public API changes, so a revert needs no migration.

## 12. Acceptance criteria

- [ ] Every test in section 7 exists and passes on the branch. Each finding has at least one reproduction observed failing on `1880a32` through an existing entry point (panic or wrong answer, noted in the PR file); every compatibility ("regression") test passes both before and after the fix; new-helper unit tests pass once the helper exists, with no baseline-failure claim.
- [ ] All 17 operand-taking command expressions of 6.2 (16 rows) pass `END_OF_OPTIONS` before operands and have the guard with the listed result; `grep -rn 'Command::new' src` shows no new unguarded operand site.
- [ ] `is_safe_package_name` is not called from `deps/` or `index/`.
- [ ] Mirrorlist output for the 0.3.0 regression corpus is byte-identical.
- [ ] No public signature, field or variant changed; `cargo semver-checks check-release` clean.
- [ ] Section 8 commands all pass, including each listed feature combination.
- [ ] New private items have What/Inputs/Output/Details rustdoc; no `unwrap`/`expect` outside tests; complexity < 25 (`retry_with_policy` gets simpler).
- [ ] CHANGELOG entries from section 9 present; `dev/PR/PR_wave01-security-panics.md` created.
- [ ] Pacsea breakage limited to the one fake-pacman test named in 5.2, recorded for wave 11.

## 13. Branch

`wave01/security-panics`, merged into `release/0.4.0`.

## Discovered while planning

Not in scope; listed with evidence for the maintainer.

1. **`batch_fetch_official_deps` loses every later chunk after one unknown name.** `pacman -Si -- glibc <unknown>` exits 1, and `resolve.rs:201-205` `break`s on any failed chunk, so one missing package in the first 50 drops results for all remaining names. This wave only removes option-like names from the batch. Candidate for wave 5.
2. **Pacsea's own pacman calls lack `--`.** `pacsea/src/logic/preflight/metadata.rs:105` (`runner.run("pacman", &["-Qi", name])`) and `pacsea/src/logic/preflight/batch.rs:92` (`vec!["-Qi"]` + names) have the same option-injection class in Pacsea's code. Candidate for wave 11 or a Pacsea issue.
3. **A single backslash also escapes the mirror base.** `url 2.5.7`: base `https://mirror.example/arch/` joined with `\evil.example/x` gives `https://mirror.example/evil.example/x` (path leaves `/arch/`). The verify report listed only the double-backslash authority change. Covered by this wave's backslash rejection and test.
