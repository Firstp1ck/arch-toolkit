# Wave 5: subprocesses, performance and index robustness

Base: `release/0.4.0` after waves 0, 1, 2, 3 and 4 have merged (source baseline for line numbers below: `main` at `0f3a06f`, identical to `v0.3.0` in `src/`). Branch `wave05/subprocess-perf-index`, merged into `release/0.4.0`.

## 1. Goal

Every `pacman`, `paru` and `yay` call in the crate runs without a deadline or an output limit. A stalled AUR helper makes `DependencyResolver::resolve` hang forever, and nothing can cancel it. Reverse-dependency analysis starts one `pacman -Qi` per visited package (about 17 ms each, so about 34 s for 2,000 packages, against 0.43 s for one full query). Installed packages get a repository that `pacman -Qi` never reports, so a foreign AUR package shows as "official extra" and every reverse dependent shows as "Local". The graph resolver fetches metadata for nodes it then rejects (`max_nodes = 1` made 101 requests), `render_tree` output grows exponentially on shared subgraphs and overflows the stack on deep chains, and `resolve` ignores `include_*`. On the index side, `save_to_disk` is not atomic, the archweb API fallback has always returned an empty index as `Ok` (D7), and `find_package_by_name` scans the whole list on every miss. After this wave every subprocess runs through one private runner with a deadline, a capped concurrent drain and kill-and-reap. Reverse analysis switches to one full snapshot once a run gets large. Package origin comes from the sync DB. The graph bounds its fetches and renders in linear size without recursion. `resolve` honors `include_*`, index saves are atomic, the API fallback works or fails loudly, and a strict `OfficialIndex::get` replaces `find_package_by_name`.

## 2. Scope

| ID | Summary |
| --- | --- |
| AST-16 | New private runner `crate::process::ToolCommand`: deadline (10 s local pacman, 30 s helpers and the full `-Qi` snapshot), concurrent capped stdout/stderr drain, kill and reap. Every `Command::new(..).output()` site in `src/deps` and `src/index` moves to it. |
| AST-15 | `ReverseDependencyAnalyzer::analyze` uses one lazy full `pacman -Qi` snapshot once a run needs more than 8 lookups. If the snapshot fails, it falls back to per-package queries. |
| AST-18 | Forward: the installed branch of `determine_dependency_source` asks `pacman -Si -- name` (sync DB). "Not found" means foreign, which maps to `Local`. Reverse: one `pacman -Sl` per analysis maps dependents to their sync repository. Enum variants stay as they are. |
| AST-06 | Graph resolver: admission is checked before queueing and before fetching, batches are capped by the remaining node capacity, and a deterministic ordered frontier replaces sort plus `remove(0)`. |
| AST-01 | `render_tree`: iterative, node/adjacency indexes built once, a shared subtree is expanded once and later occurrences get ` (*)`. Output for trees and cycles is byte-identical. `render_tree_with_limits` is not added. |
| AST-21 | `resolve` honors `include_optdepends`/`include_makedepends`/`include_checkdepends` wherever the source provides that field. `ResolverConfig.max_depth` documented as unused by both resolvers. |
| SON-04 | `save_to_disk`: same-directory temp file + `sync_all` + rename, temp removed on failure, direct-write fallback when the temp file cannot be created, symlinks written through, permissions kept. New opt-in `save_to_disk_if_nonempty`. |
| SON-11 | D4: new strict `OfficialIndex::get`; deprecate `OfficialIndex::find_package_by_name`. |
| SON-12 + SON-V-02 | D7: archweb fallback queries `repo=Core/Extra/Multilib`; `valid: false` returns `Err` naming repo and URL; body read via `http::read_bounded_response_text`; `num_pages` capped; crate-private URL seam; wiremock fixtures. |
| SON-10 | Hoist the query lowercase out of the loop in `index/query.rs`. |
| W1-D1 (from wave 1 "Discovered") | `batch_fetch_official_deps` `break`s on the first failed chunk and drops all later chunks. Use `continue` (the caller already falls back per package). Same function is restructured for AST-21. |

**Non-goals**

- No overall time budget for `resolve`/`analyze`; deadlines are per subprocess. No async or cancellable variants.
- No configurable deadlines in the public API (test-only override only). One new direct dependency on Unix, `rustix` (process-group kill, see OPEN-2); no `unsafe`.
- `types/install.rs` `CommandSpec::to_command` builds a `Command` for the caller and runs nothing in the crate. It stays untouched.
- No `-Qi` snapshot for the forward resolver; no change to `is_system` in reverse reports (see "Discovered while planning").
- `health.rs:72` unbounded body: wave 6 (SOL-14) owns `health.rs`.
- No `render_tree_with_limits`, no public archweb fetch function (OPEN-1 of wave 3 settled below), no async twin of `save_to_disk_if_nonempty`.
- Making `resolve` recursive (`max_depth`): explicitly not done.
- Pacsea changes: wave 11 (section 10.3).

## 3. Decisions applied

- **D4 (SON-11):** new strict `OfficialIndex::get` plus deprecation of `find_package_by_name`, both in 0.4.0.
- **D6:** every deprecation `since = "0.4.0"`; Pacsea migrates in wave 11.
- **D7 (SON-12, SON-V-02):** fixed in place inside `fetch_via_api` (reached only from the deprecated `fetch_official_index_async`).
- **D3 / wave 3 AST-05:** the snapshot must keep wave 3's `Found` / `NotFound` / `Err` classification. A name missing from a loaded snapshot is `NotFound` (not installed). When the snapshot fails, per-package lookups run, and a per-package failure stays `Err`.
- **Ground rule 4:** AST-16, AST-15, AST-18, AST-06, SON-04 and SON-12 restore documented or plainly intended behavior and are fixed in place. AST-01 changes output that the rustdoc describes ("shared subgraphs are shown under each parent"). It is still fixed in place: output exponential in graph size is not a usable contract, no consumer calls it (no Pacsea call site), and the findings document settles the iterative render for this wave. The rustdoc and CHANGELOG ("Changed") say so.

Settled here (interfaces other plans left open):

- **Wave 3 OPEN-1 (archweb fallback in the new fetch):** `fetch_official_index_with(_async)` stays pacman-only. No public API fallback function is added: it would cover only core/extra/multilib, it has never returned data in any release, and no consumer uses it (Pacsea uses the pacman-only `fetch_official_index_for_repos_async`). The deprecation note on `fetch_official_index_async` stays as wave 3 wrote it.
- **Wave 3 OPEN-2 (duplicate names after `load_from_disk`):** `OfficialIndex::get` follows the name map it is given: first-wins after `OfficialIndex::from_packages`, last-wins after `rebuild_name_index`/`load_from_disk` (unchanged, observable public behavior). When the map is empty, `get` scans and returns the **first** match, the pacman search-order rule. The `get` and `load_from_disk` rustdocs recommend `OfficialIndex::from_packages(load_from_disk(path)?.pkgs)` for first-wins after a reload.
- **Wave 1 guard placement:** call sites keep wave 1's explicit `is_option_like` early returns. Each one encodes that site's existing failure result. The runner becomes the only way to pass operands: `ToolCommand::operands(..)` always emits `--` first. As a backstop, it refuses an option-like operand with `io::ErrorKind::InvalidInput` without spawning. After this wave, `END_OF_OPTIONS` appears only in `src/process.rs` and `src/cli_operands.rs`.
- **Wave 2 / wave 3 subprocess sites:** `deps/deptest.rs` (`pacman -T`), `index/fetch.rs` `list_repo`, and `index/installed.rs` `query_package_names` move to the runner. The runner returns `std::io::Result<std::process::Output>`, and a spawn error comes back unchanged. That keeps wave 3's `e.kind() == NotFound` → `IndexError::ToolMissing` check and wave 2's `NotFound` debug log working without edits. A deadline is `ErrorKind::TimedOut` and an output-cap breach is `ErrorKind::Other`. Both flow through the existing "could not run" branches, so no new `IndexError` variant is needed. Wave 3's `IndexError::Spawn` rustdoc is extended (step 1.4).
- **AST-18 source of "foreign":** the finding suggests `-Qqm`. `pacman -Qm` is defined as "installed packages not found in the sync databases". Asking `pacman -Si -- name` gives the same answer for one installed name in one call and also returns the repository. A per-call `-Qqm` would cost 0.13 s inside a function that `resolve` calls once per dependency. Evidence (host, pacman 7.1.0, `LC_ALL=C`): `pacman -Qqm | head -1` → `accounts-qml-module`; `pacman -Si -- accounts-qml-module` → `error: package 'accounts-qml-module' was not found`, exit 1; `pacman -Si -- glibc` → `Repository      : core`; `pacman -Si -- sh` (a provide of `bash`) → not found, so `-Si` matches names only. Reverse analysis needs all dependents at once and uses one `pacman -Sl` (15,844 lines in 0.13 s on this host). That is the batched form of the same sync-DB membership check.
- **AST-21 `max_depth`:** the verify note says to "document `max_depth` as `resolve_graph`-only". The code says otherwise: `resolve_graph` takes its depth from `DependencyGraphConfig::max_depth` (`resolve.rs:1047-1060`), and nothing outside tests reads `ResolverConfig.max_depth`. The field rustdoc is corrected to say neither resolver reads it. It is not deprecated: a deprecated field warns on every full struct literal (the field must be named) and stays silent with `..Default::default()`, so the warning would hit exactly the callers who did nothing wrong.

Open items (defaults let the implementer proceed):

- **OPEN-1, snapshot threshold (AST-15).** A full `pacman -Qi` costs 0.43-0.6 s on this host, against 17 ms for one package. Loading it on the first lookup would make the common small case (removing one leaf package) about 30 times slower. **Default:** the first 8 lookups of an `analyze` call are per-package, and the 9th loads the snapshot once (`const SNAPSHOT_AFTER_LOOKUPS: usize = 8`, worst case about 8 × 17 ms + 0.6 s). If the maintainer prefers strictly "one snapshot per analyze", set the constant to 0; the tests take the threshold from the constant.
- **OPEN-2 settled (W05-R1-7), helper descendants.** Killing only `paru` leaves a `git`/`curl`/`pacman` it started alive, holding the pipes, so the wave goal "return in time and leave no child" is not met by kill-and-reap alone. **Decision:** on Unix the runner starts every tool in its own process group (`std::os::unix::process::CommandExt::process_group(0)`, std since 1.64) and on timeout or output-cap breach sends `SIGKILL` to the whole group with `rustix::process::kill_process_group` (safe wrapper, no `unsafe`), then reaps the immediate child. `rustix` is already in `Cargo.lock` (1.1.x, via `tempfile`), maintained, MSRV below 1.91; add it as `[target.'cfg(unix)'.dependencies] rustix = { version = "1.1", default-features = false, features = ["std", "process"], optional = true }`, enabled by every feature that compiles the runner (same `cfg` as `process.rs`). On non-Unix targets only the child is killed (documented). A descendant that leaves the group itself (`setsid`, daemonizing) can still hold a pipe: the readers then get `READER_GRACE`, are detached, and the runner logs `warn!` with the program name; this is the only detach path.

## 4. Public API changes

### 4.1 New items

`src/types/index.rs`, in `impl OfficialIndex`:

```rust
/// What: Look up a package by name, trusting the name map only when it agrees.
///
/// Inputs:
/// - `name`: Package name (matched case-insensitively, as `name_to_idx` keys are lowercase).
///
/// Output:
/// - `Some(&OfficialPackage)` whose name equals `name` ignoring case, otherwise `None`.
///
/// Details:
/// - With a non-empty `name_to_idx`, a miss returns `None` without scanning `pkgs`.
/// - A hit whose package name does not match (stale map after `pkgs` was edited) is rejected
///   and resolved by a scan, so a different package is never returned.
/// - With an empty `name_to_idx`, scans `pkgs` and returns the first match (pacman search order).
/// - Duplicate names follow the map: first-wins after `OfficialIndex::from_packages`, last-wins
///   after `rebuild_name_index`/`load_from_disk`. Rebuild with
///   `OfficialIndex::from_packages(index.pkgs)` for first-wins after a reload.
#[must_use]
pub fn get(&self, name: &str) -> Option<&OfficialPackage>;
```

`src/index/persist.rs`:

```rust
/// What: Save the index atomically unless it is empty, keeping the previous file in that case.
///
/// Inputs:
/// - `index`: Index to persist.
/// - `path`: Destination JSON path.
///
/// Output:
/// - `Ok(true)` when written, `Ok(false)` when `index.pkgs` is empty and nothing was touched.
///
/// Details:
/// - Same write path and errors as [`save_to_disk`]. Use it where an empty index means a failed
///   refresh rather than "no packages".
///
/// # Errors
///
/// Same as [`save_to_disk`].
pub fn save_to_disk_if_nonempty(index: &OfficialIndex, path: &std::path::Path) -> Result<bool>;
```

Re-exports:
- `src/index/mod.rs`: `pub use persist::{load_from_disk, load_from_disk_or_default, save_to_disk, save_to_disk_if_nonempty};`
- `src/prelude.rs` `#[cfg(feature = "index")] pub use crate::index::{...}` list: add `save_to_disk_if_nonempty` (alphabetical position).
- `get` is a method; no re-export needed.

### 4.2 Deprecation

`src/types/index.rs`, on the existing method (body unchanged):

```rust
#[deprecated(
    since = "0.4.0",
    note = "use `arch_toolkit::OfficialIndex::get` instead; find_package_by_name scans the whole package list on every miss and can return a different package when the name map is stale"
)]
```

No `pub use` names the method, so no `#[allow(deprecated)]` is needed on re-exports. In-crate uses to migrate or allow (section 6, step 9).

### 4.3 Crate-private items (not API)

- `src/process.rs` (new, `mod process;` in `src/lib.rs` under the same `#[cfg(any(feature = "deps", feature = "index"))]` as `cli_operands`): `ToolCommand`, constants, test override (step 1).
- `src/index/fetch.rs`: `ARCHWEB_SEARCH_URL`, `ARCHWEB_REPOS`, `MAX_ARCHWEB_PAGES`, `MAX_ARCHWEB_PAGE_BYTES`, `fetch_via_api_from` (step 12).

semver-checks: additive only (one method, one function, one deprecation). Expected: minor-compatible.

## 5. Behavior changes without compiler signal

| Change | Who sees it | CHANGELOG |
| --- | --- | --- |
| A pacman/paru/yay call that does not finish is killed after 10 s (local pacman queries, `pacman -T`, `pacman -Sl`) or 30 s (`paru`/`yay -Si`, the full `pacman -Qi` snapshot). Output over 64 MiB stdout / 1 MiB stderr is killed too. The call then takes its existing "could not run pacman" path: an error, `false`, empty or unknown, as each function already documents. | Pacsea everywhere it calls deps/index/sandbox functions (they no longer hang); any caller | Fixed |
| `ReverseDependencyAnalyzer::analyze` starts at most 8 per-package `pacman -Qi` calls plus one full `pacman -Qi`, instead of one per visited package. Same report. | Pacsea removal preflight (faster) | Fixed |
| `determine_dependency_source` for an **installed** package: a package not in any sync DB (foreign/AUR) is `DependencySource::Local` (was `Official { repo: "extra" }` or `"core"` by name heuristic); an installed repo package gets its real sync repo (`endeavouros`, `extra`, ...). The name heuristic remains only when pacman cannot answer. Also reaches `DependencyResolver::resolve` (`Dependency.source`, `is_core`, `is_system`). | Pacsea dependency rows (source/core labels) | Fixed |
| `ReverseDependencyAnalyzer::analyze`: `Dependency.source` is `Official { repo }` for dependents in a sync DB (was always `Local`), `is_core` is `true` for `core` packages (was always `false`). Foreign dependents stay `Local`. | Pacsea removal preflight rows | Fixed |
| Graph `resolve_graph`: with `max_nodes` reached, remaining names are not fetched from the provider; each gets the same `NodeLimit` diagnostic as before. A name that would have resolved to an already-present provider node after the limit is now also reported as `NodeLimit` instead of adding that edge. | Graph API callers (no Pacsea call) | Fixed |
| `DependencyGraphResolution::render_tree`: a node whose children were already printed is printed once more as `name (*)` without its subtree. Output for trees and cycles (`↺`) is unchanged byte for byte. Deep graphs no longer overflow the stack. | Graph API callers (no Pacsea call) | Changed |
| `DependencyResolver::resolve` honors `include_optdepends`, `include_makedepends`, `include_checkdepends` (optional deps from `Optional Deps`, make/check deps from AUR helper output and cached PKGBUILDs). Defaults are `false`, so default output is unchanged. | Callers of `with_config` (Pacsea uses `new()`: no change) | Fixed |
| `batch_fetch_official_deps` keeps going after a failed 50-name chunk (its rustdoc already promises partial results). | Callers with more than 50 names | Fixed |
| `save_to_disk` (and `save_to_disk_async`) replaces the file atomically when it can create a temp file next to the target. On a failure in that atomic path, the previous file is intact and no temp file remains. When no temp file can be created (read-only directory) or the path is a dangling symlink, it falls back to 0.3.0's in-place write, which keeps the legacy risk of a truncated file on failure. Symlinked paths keep being written through to their target, and the target's permission bits are kept. Leftover `.<name>.tmp-*` files are possible only after a crash. | Pacsea index persistence | Fixed |
| `fetch_official_index_async` archweb fallback (pacman unavailable, `aur` feature): it now returns real packages, or `Err` for `valid: false`, a body over 8 MiB, or more than 200 pages. It used to return an empty index as `Ok`. | Callers of the deprecated `fetch_official_index_async` on hosts without pacman | Fixed |
| `search_official`: faster, identical results. | Pacsea search | none (perf, no entry) |

## 6. Implementation steps

Rustdoc for every new item uses What/Inputs/Output/Details. Every new or changed function stays below cyclomatic 25, data-flow 25 and 150 lines (`bash dev/scripts/complexity_selftest.sh`, then `bash dev/scripts/complexity_report.sh --quiet --threshold 25 src`). No `unwrap`/`expect` outside tests. `tracing` at `debug!` except where noted.

### Step 1: the runner (`src/process.rs`, AST-16)

1. Constants with rustdoc saying why:
   ```rust
   pub(crate) const LOCAL_TOOL_TIMEOUT: Duration = Duration::from_secs(10);   // pacman local/sync-DB reads
   pub(crate) const HELPER_TOOL_TIMEOUT: Duration = Duration::from_secs(30);  // paru/yay (network), full -Qi snapshot
   pub(crate) const MAX_STDOUT_BYTES: usize = 64 * 1024 * 1024;                // full -Qi is ~2.3 MB, -Sl ~1 MB on a 2,500/15,800-package host
   pub(crate) const MAX_STDERR_BYTES: usize = 1024 * 1024;
   const READER_GRACE: Duration = Duration::from_millis(200);
   ```
2. Builder:
   ```rust
   pub(crate) struct ToolCommand { program: String, args: Vec<String>, timeout: Duration,
       max_stdout: usize, max_stderr: usize, capture_stderr: bool, option_like: Option<String> }
   impl ToolCommand {
       pub(crate) fn pacman() -> Self;                 // LOCAL_TOOL_TIMEOUT
       pub(crate) fn helper(program: &str) -> Self;    // HELPER_TOOL_TIMEOUT ("paru" | "yay")
       pub(crate) fn tool(program: &str) -> Self;      // LOCAL_TOOL_TIMEOUT, for is_command_available
       pub(crate) fn args<I, S>(self, args: I) -> Self;           // flags only
       pub(crate) fn operands<I, S>(self, operands: I) -> Self;   // pushes END_OF_OPTIONS, then operands; remembers the first option-like one
       pub(crate) fn timeout(self, timeout: Duration) -> Self;
       pub(crate) fn discard_stderr(self) -> Self;     // for sites that use Stdio::null today (source.rs:46)
       #[cfg(test)] pub(crate) fn max_stdout_bytes(self, bytes: usize) -> Self;
       pub(crate) fn display(&self) -> String;         // "pacman -Qi -- foo" for messages
       pub(crate) fn run(&self) -> std::io::Result<std::process::Output>;
   }
   ```
3. `run` contract:
   - Option-like operand recorded → `Err(io::Error::new(InvalidInput, "<display>: operand '<x>' looks like an option"))`, nothing spawned.
   - `Command::new(program).args(args).env("LC_ALL","C").env("LANG","C").stdin(null).stdout(piped).stderr(piped or null)`. Spawn error → returned **unchanged** (wave 3 relies on `NotFound`).
   - The command gets `.process_group(0)` on Unix. One reader thread per piped stream (`std::thread::Builder::new().name("atk-tool-stdout")`). If starting a reader thread fails after the child was spawned, kill the group, reap the child, join any reader already started, and return that `io::Error` (no leaked child). Each reads 64 KiB chunks into a `Vec` until EOF or until the cap would be exceeded. On a cap breach it stops reading and drops the pipe. It sends `ReaderDone { bytes, over_cap: bool }` on an `mpsc` channel.
   - The main thread computes `deadline = Instant::now() + effective_timeout()`, waits for reader messages with `recv_timeout(remaining)`, then reaps with `try_wait` polling (1 ms, doubling to 20 ms) until the deadline. The common case (child exits and closes its pipes) needs no polling.
   - Deadline passed → `kill_process_group(child pid)` on Unix (ignore `ESRCH`), else `child.kill()` (ignore `InvalidInput` from an already-exited child); then `child.wait()` (reap; no zombie). Killing the group closes every inherited pipe end, so the readers reach EOF and are joined; they are detached only after `READER_GRACE` if a descendant escaped the group (OPEN-2), with a `warn!`. Return `Err(io::Error::new(TimedOut, "<display> did not finish within <secs> s and was killed"))`, logged at `warn!` with the elapsed time.
   - Cap breach → kill the group as above, reap, `Err(io::Error::other("<display> produced more than <cap> bytes on <stream>; output discarded"))`.
   - Otherwise `Ok(Output { status, stdout, stderr })` (`stderr` empty when discarded).
   - Split into `spawn_readers`, `await_completion`, `kill_and_reap` so each stays well under complexity 25.
4. Test-only deadline override, process-wide (async twins run the sync code on `spawn_blocking` threads, so a thread-local would miss them; tests that spawn tools already hold wave 0's `TOOL_PATH_LOCK`, so they cannot race):
   ```rust
   #[cfg(test)] static TIMEOUT_OVERRIDE_MS: AtomicU64 = AtomicU64::new(0);
   #[cfg(test)] pub(crate) struct TimeoutOverride; // Drop resets to 0
   #[cfg(test)] pub(crate) fn override_timeouts(timeout: Duration) -> TimeoutOverride;
   fn effective_timeout(configured: Duration) -> Duration; // override when set (test builds only)
   ```
5. Extend the rustdoc of wave 3's `IndexError::Spawn` (`src/error.rs`): "The tool could not be started, or was stopped because it exceeded its deadline or output cap; `source.kind()` is `TimedOut` for a deadline." No new variant. The text is documentation only.

### Step 2: move every subprocess site to the runner (AST-16)

Rule per site: replace the `Command::new(..)...output()` chain with the runner call. Keep the surrounding `match`/`if let` arms, log text, guard and result mapping as they are. The old `Err(e)` arm now also covers timeouts and cap breaches. Flags go through `.args`, operands through `.operands` (which replaces wave 1's explicit `END_OF_OPTIONS`). Remove `use std::process::{Command, Stdio}` where it becomes unused.

| File (baseline line) | Function | Runner call |
| --- | --- | --- |
| `deps/query.rs:41` | `get_installed_packages` | `pacman().args(["-Qq"])` |
| `deps/query.rs:111` | `get_upgradable_packages` | `pacman().args(["-Qu"])` (keep its exit-1-means-none handling) |
| `deps/query.rs:299` | `get_installed_version` (wave 2's full-version twin as well) | `pacman().args(["-Q"]).operands([name])` |
| `deps/query.rs:360` | `get_installed_versions` (+ wave 2 full twin) | `pacman().args(["-Q"])` |
| `deps/query.rs:418` | `get_foreign_packages` | `pacman().args(["-Qqm"])` |
| `deps/query.rs:470` | `get_available_version` (+ wave 2 twin) | `pacman().args(["-Si"]).operands([name])` |
| `deps/query.rs:207` | `check_if_provided`. Wave 2 deletes it; skip if gone. | n/a |
| `deps/deptest.rs` (wave 2) | `run_deptest` per chunk | `pacman().args(["-T"]).operands(chunk)`. Keep the 127 handling. |
| `deps/source.rs:46` | not-installed branch | `pacman().args(["-Si"]).operands([name]).discard_stderr()` |
| `deps/source.rs:96` | installed branch | rewritten in step 4 |
| `deps/reverse.rs:550` | `fetch_pkg_info` | `pacman().args(["-Qi"]).operands([name])` |
| `deps/resolve.rs:159` | `batch_fetch_official_deps` | `pacman().args(["-Si"]).operands(chunk)` (step 7) |
| `deps/resolve.rs:222` | `is_command_available` | `tool(cmd).args(["--version"]).discard_stderr()`, `.is_ok()` as today |
| `deps/resolve.rs:351` | `resolve_local_package_deps` | `pacman().args(["-Qi"]).operands([name])` |
| `deps/resolve.rs:411` | `resolve_official_package_deps` | `pacman().args(["-Si"]).operands([name])` |
| `deps/resolve.rs:473` | `try_helper_resolution` | `helper(helper).args(["-Si"]).operands([name])` |
| `deps/resolve.rs:752,770` | `fetch_package_conflicts` local/official (wave 2 may have moved these into `fetch_package_conflict_specs`) | `pacman().args(["-Qi"|"-Si"]).operands([name])` |
| `deps/resolve.rs:792,812` | `fetch_package_conflicts` paru/yay | `helper("paru"|"yay").args(["-Si"]).operands([name])` |
| `index/installed.rs:41` / wave 3 `query_package_names` | installed list | `pacman().args(args)` |
| `index/installed.rs:169` | `is_installed` | `pacman().args(["-Q"]).operands([name])` |
| `index/explicit.rs:52` | explicit list (via wave 3 `query_package_names` if it moved there) | `pacman().args(["-Qetq"|"-Qeq"])` |
| `index/explicit.rs:194` | `is_explicit` | `pacman().args(["-Qet"|"-Qe"]).operands([name])` |
| `index/fetch.rs:333` / wave 3 `list_repo` | `pacman -Sl -- repo` | `pacman().args(["-Sl"]).operands([repo])` |

Then the acceptance grep: `grep -rn 'Command::new\|\.output()' src --include=*.rs` lists only `src/process.rs`, `src/types/install.rs:226` and `#[cfg(test)]` code; `grep -rn END_OF_OPTIONS src` lists only `src/process.rs` and `src/cli_operands.rs`.

### Step 3: reverse snapshot (AST-15, `deps/reverse.rs`)

Starts from wave 3's `PkgInfoLookup { Found(PkgInfo), NotFound }` and `ReverseResolverState::pkg_info(&mut self, name) -> Result<Option<PkgInfo>>`.

1. Add to `ReverseResolverState`: `lookups: usize`, `snapshot: Snapshot` with `enum Snapshot { NotLoaded, Loaded(HashMap<String, Rc<PkgInfo>>), Failed }`. Change `cache` to `HashMap<String, Rc<PkgInfo>>` and `AggregatedEntry.info` to `Rc<PkgInfo>`. That makes a cache hit a pointer copy instead of a deep clone (the verify note on `:251`). `pkg_info` returns `Result<Option<Rc<PkgInfo>>>`; `convert_entry` takes the fields with `Rc::unwrap_or_clone`.
2. `pkg_info(name)`: cache hit or `missing` hit as today. Otherwise increment `lookups`. If `snapshot` is `NotLoaded` and `lookups > SNAPSHOT_AFTER_LOOKUPS` (OPEN-1), call `load_snapshot()`. If `Loaded(map)`: `map.get(name)` → cache and return `Found`, absent → insert into `missing`, return `Ok(None)` (NotFound). If `NotLoaded` or `Failed`: wave 3's per-package `fetch_pkg_info` path, unchanged.
3. `fn load_snapshot() -> Option<HashMap<String, Rc<PkgInfo>>>`: `ToolCommand::pacman().args(["-Qi"]).timeout(HELPER_TOOL_TIMEOUT).run()`. Non-success, spawn error, timeout or cap → `warn!("full pacman -Qi snapshot failed ({e}); falling back to per-package queries")` and `None` → `Snapshot::Failed` (never retried in this run). Success → `parse_pkg_info_records(&text)`.
4. `fn parse_pkg_info_records(text: &str) -> Vec<PkgInfo>`: split into records at blank lines (host: 2,500 blank lines for 2,500 installed packages), then for each record reuse `parse_key_value_output` and the field extraction now inside `fetch_pkg_info`. Move that extraction into `fn pkg_info_from_map(map, fallback_name) -> PkgInfo` so both paths share it. Skip records without `Name`.
5. `has_installed_required_by` / `get_installed_required_by` are single lookups; they keep calling `fetch_pkg_info` directly.

### Step 4: real package origin (AST-18)

1. `deps/source.rs`, installed branch of `determine_dependency_source` (replaces the `-Qi` call at `:96-125`):
   - Wave 1 guard stays at the top of the branch.
   - `ToolCommand::pacman().args(["-Si"]).operands([name]).run()`.
   - Success → first `Repository` line (same parsing as the not-installed branch at `:59-67`; move it into `fn repository_from_si(text) -> Option<String>` used by both branches). `Some(repo)` → `(Official { repo }, repo == "core")`; `None` → fall through to the heuristic.
   - Exit failure whose stderr has a trimmed line equal to `error: package '<name>' was not found` → `(DependencySource::Local, false)` (foreign: installed, not in any sync DB).
   - Any other failure, spawn error or timeout → the existing heuristic at `:131-144`, with `debug!("could not determine repository for {name}: {reason}; assuming official")`.
   - Rustdoc: replace the "uses `pacman -Qi` to read the Repository field" bullets with: "installed packages: `pacman -Si` (sync databases); an installed package that no sync database has is foreign and reported as `Local`; the name heuristic is used only when pacman cannot answer."
2. `deps/reverse.rs`, `convert_entry`:
   - `ReverseResolverState` gets `sync_repos: Option<Option<HashMap<String, String>>>` (outer `None` = not queried yet). Load it lazily in `analyze` only when `aggregated` is non-empty: `pacman().args(["-Sl"])`, parse each line `repo name version ...` and keep the **first** repo per name. pacman prints repositories in pacman.conf order, so the first one is the one pacman would use (`endeavouros dracut` before `extra dracut` on this host). On failure, `debug!` and `Some(None)`.
   - Pass `Option<&HashMap<String, String>>` to `convert_entry`. Name in map → `Official { repo }`, `is_core = repo == "core"`. Not in map with a loaded map → `Local` (foreign). Map unavailable → today's code (`repo` field, which is always `None` → `Local`). Drop `repo` from `PkgInfo` only if nothing else reads it; otherwise leave it.
   - `is_system` unchanged.

### Step 5: graph admission and frontier (AST-06, `deps/graph.rs`)

1. `PendingRequest` gets `seq: u64` and a key `type PendingKey = (usize, String, Option<String>, String, u64)` = `(depth, requested_name, parent, version_req, seq)`. The frontier is `BTreeMap<PendingKey, PendingRequest>`: `pop_first()` replaces `sort_pending` + `remove(0)`, and ordered iteration over `values()` builds batches. `seq` comes from a counter incremented per push, so equal keys keep insertion order. A stable sort did exactly that, so ordering is unchanged. Delete `sort_pending`.
2. A frontier helper `fn push_pending(frontier, seq, request)`.
3. Queue-time gate in `process_found_metadata`'s child loop (baseline `:880-900`): if `nodes.len() >= config.max_nodes` and `!nodes.contains_key(&name)`, push the `NodeLimit` diagnostic (`format!("dependency graph node limit ({}) reached", config.max_nodes)`, the same text as `insert_node_if_allowed`) and do not queue. Nodes are never removed, so nothing new can be admitted after this point.
4. Fetch-time gate and bounded lookahead (W05-R1-2, revised per W05-R2-1). The **gate uses only the real limit**: after popping, if the name is neither cached nor a node and `nodes.len() >= config.max_nodes`, push the same diagnostic and `continue` without fetching. Otherwise the popped request is always fetched. **Lookahead uses only unreserved capacity:** keep `prefetched: HashSet<String>` (names fetched into the cache whose request has not been processed yet; a name leaves the set when its request is processed, whatever the outcome). Additional uncached names from the frontier (in frontier order) join the popped one only while `batch.len() < config.max_concurrency` and `nodes.len() + prefetched.len() + batch.len() < config.max_nodes`; each fetched name is inserted into `prefetched`. So reservations never reject a request (no false `NodeLimit`, progress is always made, no deadlock), admission still happens only when a request is processed in frontier order (same membership as 0.3.0), and speculative fetches can no longer exceed the remaining capacity. Bound: provider requests ≤ `max_nodes + max_concurrency - 1` plus the fetched names that were not found or mapped to an existing node; the overrun is at most the lookahead names fetched into the last free slots and then overtaken by earlier-ordered requests.
5. Diagnostics: one `NodeLimit` per rejected request, as today (`insert_node_if_allowed` emits one per rejected node). `tests/deps_integration.rs:479-489` asserts only `.any(NodeLimit)`, and no test asserts diagnostic counts (checked: `grep -n diagnostics tests/*.rs`). So no summary diagnostic is introduced. Duplicate requests for the same rejected name each get one diagnostic, as today.
6. Keep `insert_node_if_allowed` as the final check (a provider can still map a fetched name to a new node).
7. `resolve_dependency_graph` stays under complexity 25 by moving the batch fetch + timeout handling into `fn fetch_batch(..)`.

### Step 6: iterative render (AST-01, `deps/graph.rs` `render_tree`)

1. Build once per call: `labels: HashMap<&str, String>` from `nodes` (same label rule as today: `name` or `name (for requested)`), and `children: BTreeMap<&str, BTreeSet<&str>>` from `edges` (lexical, deduplicated by `to`, as today).
2. Replace the recursive `render_tree_node` with an explicit stack of frames `{ name, prefix: String, is_child, is_last, state: Enter | Children { iter index } }` plus `on_path: HashSet<&str>` and `expanded: HashSet<&str>`. Per node, emit exactly what the recursive version emits today:
   - root frames start as today's `render_tree` calls them: `prefix = ""`, `is_child = true`, sibling flag `= index + 1 < roots.len()`. So a root line is `"├── "`/`"└── "` + label, and its children are indented by `"│   "`/`"    "`. Do not change this convention.
   - label line: `prefix + ("├── " | "└── ")` when `is_child`, then label, then `\n`;
   - on the active path → `prefix + "    ↺\n"`, no children (unchanged);
   - else, already expanded and has children → the label line ends in ` (*)` and no children are emitted (new);
   - else mark expanded, push children with `child_prefix = if is_child { prefix + ("│   " | "    ") } else { "" }` (the existing rule, including the quirk that the root's `has_next_root` drives its children's `│` prefix).
3. Rustdoc of `render_tree`: replace "shared subgraphs are shown under each parent" with "a node whose dependencies were already printed is printed again as `name (*)` without repeating them (the convention of `cargo tree`); the number of lines is linear in reachable nodes plus edges (bytes still grow with indentation depth and label length); rendering is iterative."
4. Capture the pre-change output of the golden fixtures in step 7 / test T-AST01-3 **before** editing.

### Step 7: AST-21, W1-D1 (`deps/resolve.rs`, `deps/parse.rs`)

1. `parse.rs`: add crate-private parsers next to `parse_pacman_si_deps`:
   - `pub(crate) fn parse_pacman_si_optdeps(text: &str) -> Vec<String>`: the `Optional Deps` field. Each line (first + continuation) is one entry: take the text before the first `": "`, strip a trailing ` [installed]`, trim, drop `None`, keep valid tokens. Reference format: the host `pacman -Si glibc` output above (`Optional Deps   : gd: for memusagestat` / `perl: for mtrace`).
   - `pub(crate) fn parse_pacman_si_field_deps(text: &str, label: &str) -> Vec<String>` for `Make Deps` / `Check Deps` (whitespace-separated like `Depends On`). These fields come from paru/yay AUR `-Si` output. pacman's own `-Si` does not print them.
   - If wave 4 added a shared "optdepends entry → name" helper for AST-07, reuse it; otherwise add `fn optdepend_name(entry: &str) -> &str` splitting on the first `": "` (the AST-07 rule).
2. `resolve.rs`: add `struct DepCategories { depends, optdepends, makedepends, checkdepends: Vec<String> }` and `fn select_categories(c: DepCategories, config: &ResolverConfig) -> Vec<String>`. It returns depends, then each included category in that order, deduplicated first-seen.
3. Thread `&ResolverConfig` (or the three bools) into `resolve_package_deps`, `resolve_local_package_deps`, `resolve_official_package_deps`, `try_helper_resolution` and `fallback_to_pkgbuild`. Each builds `DepCategories` from what its source has: `-Qi`/`-Si` → depends + optdepends; helper `-Si` → all four; PKGBUILD fallback → all four from `parse_pkgbuild_deps` (map optdepends through `optdepend_name`).
4. `batch_fetch_official_deps` (public, unchanged signature and depends-only result): move the body into `fn batch_fetch_official_info(names) -> HashMap<String, DepCategories>`; the public fn maps to `.depends`. `resolve` uses the info variant for the batched path. **W1-D1:** in the chunk loop, a failed chunk logs `debug!` and `continue`s (was `break`). Names from that chunk are absent from the map, and `resolve` already resolves absent names individually.
5. `types/dependency.rs` `ResolverConfig` field docs:
   - `include_*`: "Also resolve optional / make / check dependencies in `DependencyResolver::resolve` (where the source lists them: optional deps from pacman and helpers, make/check deps from AUR helpers and cached PKGBUILDs) and in `resolve_graph`."
   - `max_depth`: "Not read by either resolver. `DependencyResolver::resolve` always returns direct dependencies only; `resolve_graph` takes its depth from `DependencyGraphConfig::max_depth`. Kept for compatibility."
   - `DependencyResolver::resolve` rustdoc Details: add the `include_*` bullet; keep "Resolves ONLY direct dependencies".

### Step 8: graph interval helpers: no change (owned by wave 2)

Wave 2 (§6.6, W02-R1-1) owns `intersect_requirement`, `update_lower`, `update_upper`, `range_is_valid` and its private bound-key helpers (`split_release`, `bound_key_cmp`), including the vercmp-equal tie fix. This wave does not edit them. Wave 2's interval tests run here as inherited regression checks only.

### Step 9: strict lookup (SON-11, `types/index.rs`)

1. Add `get` (4.1): `let key = name.to_lowercase();` If the map is non-empty: on `Some(&i)` with `self.pkgs.get(i)` whose `name.to_lowercase() == key`, return it. On a stale hit, `debug!` and fall through to the scan. On no entry, return `None`. If the map is empty, return `self.pkgs.iter().find(|p| p.name.to_lowercase() == key)`.
2. Deprecate `find_package_by_name` (4.2). Body unchanged.
3. Migrate in-crate uses: `tests/index_integration.rs:403,448,449`, `src/index/persist.rs:281` (test), `src/types/index.rs:383` (test), `examples/index_example.rs:113`, and any test wave 3 added that calls it (its `fetch_with_keeps_caller_order_and_first_wins` uses it) → `get`. Keep the two legacy tests `find_package_by_name_uses_hashmap` / `_fallback_to_linear_scan` with `#[allow(deprecated)]` on each test fn. Update doc mentions in `types/index.rs:48` and `index/persist.rs:20` to `get()`, plus the `load_from_disk` rustdoc line on first-wins (section 3, OPEN-2 settlement).

### Step 10: atomic save (SON-04, `index/persist.rs`)

1. `save_to_disk` keeps its signature, the empty-index `warn!`, `serde_json::to_string` first, and `create_dir_all(parent)`. Then `write_atomically(path, json.as_bytes())`.
2. `enum WriteTarget { Atomic(PathBuf), InPlace(PathBuf) }` and `fn resolve_write_target(path) -> WriteTarget`: if `symlink_metadata(path)` says symlink, `std::fs::canonicalize(path)`; on success `Atomic(resolved)`. If it fails (dangling link or a broken chain), return `InPlace(path)`: `save_to_disk` then calls `std::fs::write(path, bytes)` directly, which follows the link and creates its target, exactly as 0.3.0 does. The original symlink path is never given to the temp-and-rename path (W05-R1-3). A non-symlink path → `Atomic(path)`.
3. `fn write_atomically(path, bytes) -> Result<()>`:
   - `Atomic(target)` from step 2; `dir = target.parent()` (or `.`).
   - temp name `.{file_name}.tmp-{pid}-{n}` with `n` from a `static AtomicU64`; `OpenOptions::new().write(true).create_new(true).open(&tmp)`.
   - Temp creation fails with `AlreadyExists` (leftover from a crash, PID reuse) → retry with the next counter value, at most 8 attempts in total. Any other error, or 8 collisions → `debug!("cannot create temp file in {dir}: {e}; writing in place")` → `std::fs::write(&target, bytes)` (today's behavior; covers a writable file in a read-only directory).
   - If `fs::metadata(&target)` succeeds, copy its permissions to the temp file (best effort, `debug!` on failure).
   - `write_all`, `sync_all`, drop, `fs::rename(&tmp, &target)`. Any error after creation → `let _ = fs::remove_file(&tmp)` and return `ArchToolkitError::io(target.display().to_string(), e)`. No fallback after a failed write, because a direct write could truncate the good file.
4. `save_to_disk_if_nonempty`: `if index.pkgs.is_empty() { debug!(path, "not saving empty official index; previous file kept"); return Ok(false); }` then `save_to_disk(index, path).map(|()| true)`.
5. Rustdoc of `save_to_disk`: atomic replace, symlink write-through, permissions kept, ownership not preserved (only relevant when run as root), possible leftover `.*.tmp-*` after a crash, the in-place fallback (read-only directory, dangling symlink) and that it does not protect the old file on failure, and a pointer to `save_to_disk_if_nonempty`.

### Step 11: SON-10 (`index/query.rs:76-77`)

Move `let query_lower = ql.to_lowercase();` above the `for` loop (non-fuzzy path only uses it); keep `name_lower` per package. No other change.

### Step 12: archweb fallback (SON-12, SON-V-02, D7, `index/fetch.rs`)

1. Constants (crate-private, `#[cfg(feature = "aur")]`):
   ```rust
   const ARCHWEB_SEARCH_URL: &str = "https://archlinux.org/packages/search/json/";
   /// (pacman repository name, archweb `repo` filter value). archweb rejects lowercase values with `valid: false` (checked live 2026-11-30, D7).
   const ARCHWEB_REPOS: [(&str, &str); 3] = [("core", "Core"), ("extra", "Extra"), ("multilib", "Multilib")];
   const ARCHWEB_ARCHS: [&str; 2] = ["x86_64", "any"];
   const MAX_ARCHWEB_PAGES: u64 = 200;          // extra x86_64 is ~60 pages of 250 today
   const MAX_ARCHWEB_PAGE_BYTES: usize = 8 * 1024 * 1024; // one 250-result page is well under 1 MiB
   ```
2. `fetch_via_api(client)` becomes `fetch_via_api_from(client.http_client(), ARCHWEB_SEARCH_URL, &ARCHWEB_REPOS, &ARCHWEB_ARCHS).await`.
3. `async fn fetch_via_api_from(http: &reqwest::Client, search_url: &str, repos: &[(&str, &str)], archs: &[&str]) -> Result<OfficialIndex>`:
   - Per page: `http.get(search_url).query(&[("repo", display), ("arch", arch), ("limit", "250"), ("page", &page.to_string())])`, rate limiting as today. Non-success status → existing error.
   - Body: `crate::http::read_bounded_response_text(response, MAX_ARCHWEB_PAGE_BYTES, &format!("archweb package search (repo={display}, arch={arch}, page={page})"), |e| ArchToolkitError::Parse(format!("failed to read archweb response: {e}")))`, then `serde_json::from_str::<serde_json::Value>`.
   - `json.get("valid").and_then(Value::as_bool) == Some(false)` → `Err(Parse(format!("archweb rejected the package search for repo={display} arch={arch} ({url}); the repository filter is not accepted")))`, where `url` is the request URL (`response.url()` captured before reading the body).
   - Missing `results` array → existing error. Parse results as today, but set `repo` to the **pacman** name (first tuple element), so the index matches `pacman -Sl` naming whatever case archweb returns.
   - `num_pages > MAX_ARCHWEB_PAGES` → `Err(Parse("archweb reported {n} pages for repo={display} arch={arch}; refusing more than {MAX} pages"))` before requesting page 2.
   - Keep the final sort, `dedup_by` and `rebuild_name_index` (legacy behavior of a deprecated function).
4. Network sweep (wave 0 "Discovered"): `grep -rn 'fetch_official_index_async\|ArchClient::new()' tests src --include=*.rs` inside test code. Any test that can reach `archlinux.org` when pacman is absent is either rewritten against `fetch_via_api_from` + wiremock or marked `#[ignore]` with a reason. Record the list in the PR file.

### Step 13: CHANGELOG, PR file, checks

Section 9 entries, `dev/PR/PR_wave05-subprocess-perf-index.md`, section 8 commands.

## 7. Tests

All tool-spawning tests use wave 0's `crate::test_support::{FakeTools, FakeReply}` (unit) or `tests/common::fake_tools` (integration), hold `isolate_path()` for the whole test, use `tempfile` dirs only, and run with `--test-threads=1`. No network: HTTP via wiremock only. Failing-first: every test below except new-helper unit tests must fail on the wave-4 tree. Record the failing output in the PR file. A test that hangs before the fix (T-AST16-6) is run failing-first under `timeout 60`.

### AST-16 (`src/process.rs` unit tests; `#[cfg(target_os = "linux")]` where `/proc` is used)

- T-AST16-1 `run_returns_output_of_fast_tool`: canned `pacman` `-Qq` → `ok("a\nb\n")`; `Ok`, status success, stdout `b"a\nb\n"`.
- T-AST16-2 `run_times_out_and_reaps_child`: `script("pacman", r#"echo $$ > "$(dirname "$0")/.pid"; exec sleep 3600"#)`, `override_timeouts(300 ms)`. Expect `Err` with kind `TimedOut` and the message containing `pacman` and `killed`, wall time < 5 s, and `/proc/<pid>` absent after return (reaped, no zombie, `sleep` gone because `exec` replaced bash).
- T-AST16-3 `run_drains_both_pipes_concurrently`: script `for i in 1 2 3 4 5 6 7 8; do head -c 102400 /dev/zero; head -c 102400 /dev/zero >&2; done`, override 5 s. Each stream gets 819,200 bytes: below both caps (1 MiB stderr) but far above the 64 KiB pipe capacity. Because the writes alternate, a reader that drains either stream to EOF first deadlocks after the first chunk, whichever order it picks. Expect `Ok`, stdout and stderr each 819,200 bytes. The cap-breach test T-AST16-4 stays separate.
- T-AST16-4 `run_kills_on_output_cap`: script `exec yes`, `.max_stdout_bytes(1 << 20)`. Expect `Err`, message containing `more than 1048576 bytes`, return < 5 s.
- T-AST16-5 `run_child_that_closes_pipes_but_keeps_running_times_out`: script `exec >&- 2>&-; exec sleep 3600`, override 300 ms → `TimedOut`, pid reaped.
- T-AST16-6 (end to end, `deps/resolve.rs` tests) `resolve_returns_when_helper_stalls`: canned `pacman` (`-Qq` → `ok("")`, fallback `fail(1, "")`), `script("paru", r#"[ "$1" = --version ] && { echo paru; exit 0; }; exec sleep 3600"#)`, no `yay`, override 300 ms. `DependencyResolver::new().resolve(&[aur("stalled")])` returns `Ok` within 10 s with no dependencies. Before the fix it never returns.
- T-AST16-7 `missing_tool_is_not_found`: `FakeTools::new().isolate_path()`; `ToolCommand::pacman().args(["-Qq"]).run()` → kind `NotFound` (wave 3 `ToolMissing` depends on this).
- T-AST16-9 `run_kills_helper_descendants` (W05-R1-7): `script("paru", r#"sleep 3600 & echo $! > "$(dirname "$0")/.child"; wait"#)` (the `sleep` is a real child of the shell and inherits both pipes), override 300 ms → `TimedOut` within 5 s, `/proc/<child pid>` absent after return, and a `#[cfg(test)]` counter of detached readers is 0. Before the fix it hangs (run failing-first under `timeout 60`). T-AST16-2's `exec sleep` case stays for direct-child reaping.
- T-AST16-8 `operands_insert_end_of_options` and `option_like_operand_is_not_spawned`: invocations `[["-Qi","--","foo"]]`; `.operands(["--help"])` → `InvalidInput`, `invocation_count("pacman") == 0`.
- Existing tests: wave 1's `--` assertions via `invocations()` still pass unchanged (argv is identical).

### AST-15 (`deps/reverse.rs` unit tests)

Fixture `chain20`: packages `p00`..`p19`, where `p(i)` is required by `p(i+1)`. Per-package canned replies `-Qi pNN` (`--` dropped by `canned`) give `Name`, `Version : 1-1`, `Groups : None`, `Required By : p(i+1)` (or `None` for p19), `Install Reason : Installed as a dependency for another package`. A full `-Qi` reply concatenates the 20 records with blank lines. Expected report, derived by hand from the chain: 19 dependents `p01`..`p19`, summary `p00` with `direct_dependents 1`, `transitive_dependents 18`, `total 19`.

- T-AST15-1 `analyze_uses_one_snapshot_for_large_walk`: report as expected; invocations: exactly 8 `-Qi -- pNN` and exactly one bare `-Qi` (today: 20 per-package).
- T-AST15-2 `analyze_small_walk_spawns_no_snapshot`: root `p17` (dependents p18, p19) → 3 per-package calls, no bare `-Qi`, report with 2 dependents.
- T-AST15-3 `snapshot_failure_falls_back_per_package`: bare `-Qi` → `fail(1, "error: simulated\n")`; same report as T-AST15-1; 20 per-package calls + 1 snapshot attempt.
- T-AST15-4 `snapshot_absent_name_is_not_found`: chain20 with `p19` missing from the snapshot and per-package `-Qi p19` → not-found message; `p19` is skipped (wave 3 `NotFound`), `analyze` returns `Ok` with 18 dependents.
- T-AST15-5 `per_package_failure_after_failed_snapshot_is_err` (D3): snapshot fails, `-Qi p12` → `fail(1, "error: could not open database\n")` → `Err`.
- `parse_pkg_info_records` unit test on the 20-record text: 20 records, names and `Required By` lists match the fixture.

### AST-18

- T-AST18-1 (`deps/source.rs`) port `ast18_installed_foreign_reported_official`: installed `aurpkg`, `-Si aurpkg` → `fail(1, "error: package 'aurpkg' was not found\n")` → `(Local, false)`. Reference: `pacman -Qm` semantics and the host evidence in section 3.
- T-AST18-2 installed `glibc`, `-Si glibc` → `ok("Repository      : core\nName            : glibc\n")` → `(Official { repo: "core" }, true)`; installed `dracut` with `Repository : endeavouros` → `(Official { repo: "endeavouros" }, false)`.
- T-AST18-3 pins degradation: `-Si x` → `fail(1, "error: failed to initialize alpm library\n")` → heuristic (`glibc` → core/true, `firefox` → extra/false); `FakeTools::new().isolate_path()` → same heuristic.
- Existing `test_determine_dependency_source_*` host tests: convert to fakes or keep their tolerant assertions; they must not depend on host state.
- T-AST18-4 (`deps/reverse.rs`): root `glibc` (`Required By : aurpkg vim bash`), each dependent `Required By : None`; `-Sl` → `ok("core glibc 2.44-1 [installed]\ncore bash 5.3-1 [installed]\nextra vim 9.1-1 [installed]\n")`. Dependents: `aurpkg` → `Local`/`is_core false`, `bash` → `Official{core}`/`is_core true`, `vim` → `Official{extra}`/`false`. Today: all `Local`, all `false`.
- T-AST18-5 duplicate repo order: `-Sl` lists `endeavouros dracut` before `extra dracut` → `Official { repo: "endeavouros" }`.
- T-AST18-6 `-Sl` failure → all dependents `Local` (pins the fallback), `analyze` still `Ok`.

### AST-06 (pure; `deps/graph.rs` unit or `tests/deps_integration.rs` with a counting provider like the repro's `GenProvider`)

- T-AST06-1 port `ast06_node_limit_does_not_bound_fetches`: `max_nodes 1`, root with 100 deps → provider requests == 1 (only `root`), `nodes.len() == 1`, NodeLimit diagnostics == 100, one per name `dep000`..`dep099`. Today: 101 requests.
- T-AST06-2 `max_nodes 10`, `max_concurrency 4`, root with 100 deps → requests ≤ 10, `nodes.len() == 10`, NodeLimit diagnostics == 91.
- T-AST06-4 `node_limit_multi_root_keeps_admission_order` (W05-R1-2/W05-R2-1, counting provider): roots `a,b,c,d,e`, `a → z`, `e → y`, all others leaves, `max_nodes 6`, `max_concurrency 4`. Expected from the 0.3.0 processing order (`y` sorts before `z` in the frontier): requests `[a,b,c,d]`, `[e,z]`, `[y]` (7 ≤ `6 + 4 - 1`), nodes `{a,b,c,d,e,y}`, exactly one NodeLimit, for `z`. Pin the same node set on the pre-change tree as part of T-AST06-3's capture.
- T-AST06-5 `node_limit_reservation_does_not_reject_valid_work`: same graph, but `b` provides `z` and the provider maps request `z` to the existing node `b` (verified virtual). Expected: `y` is fetched and admitted, 6 nodes, no NodeLimit at all; requests 7 (the extra `z` request is the mapped-to-existing case of the bound).
- T-AST06-6 wide multi-root bound: `a → z1,z2,z3`, `e → y1,y2,y3`, `max_nodes 8`, `max_concurrency 4` → requests ≤ 11 (`8 + 4 - 1`), `nodes.len() == 8`, admitted set equal to the pre-change run's.
- T-AST06-3 determinism golden: for the three `tests/deps_integration.rs` graph fixtures and the repro `layered_provider(4,4)` (none reach `max_nodes`, so their batching is meant to stay unchanged), capture `nodes`, `edges`, `diagnostics` (Debug) and the requested-name sequence **on the wave-4 tree before editing**, and assert they are equal after the change.

### AST-01 (`deps/graph.rs` unit tests)

- T-AST01-1 port `ast01_render_tree_exponential_on_resolved_dag` (width 5, 6 layers, 31 nodes): `render_tree().lines().count() == roots.len() + distinct (from, to) pairs` (DAG: no `↺` lines; formula from the render rules: one line per root, one per printed edge). Today: 19,531 lines.
- T-AST01-2 `render_tree_deep_chain_is_iterative`: the parent test re-runs the current test binary (`std::env::current_exe()`, args `deps::graph::tests::render_tree_deep_chain_child --exact --ignored --test-threads=1`). The `#[ignore]` child renders a 3,000-edge chain built from public structs on a thread with a 256 KiB stack and asserts 3,001 lines. The parent asserts the child exited successfully. Today the child aborts with a stack overflow, and the parent fails cleanly instead of killing the test binary. (3,000 is the useful size: chain indentation makes output quadratic, about 18 MB at 3,000.)
- T-AST01-3 tree golden, hand-written from the format rules and also checked against pre-change output: two roots, nested children, no shared nodes, provider label `real (for virt)`. Expected text written literally in the test.
- T-AST01-4 cycle pin: `a → b → a` renders exactly `"└── a\n    └── b\n        └── a\n            ↺\n"` (roots get a connector, `graph.rs:1184,1233,1255`). Single-node pin: graph with root `a` and no edges renders `"└── a\n"`. Both literals are checked against the pre-change capture (step 6.4) before editing; if the capture differs, the capture wins and the literal is corrected.
- T-AST01-5 shared subtree: `root → {l, r}`, `l → s`, `r → s`, `s → t` renders `"└── root\n    ├── l\n    │   └── s\n    │       └── t\n    └── r\n        └── s (*)\n"` (same root convention; only the `(*)` line is new). A shared leaf (`root → {l, r}`, `l → x`, `r → x`, `x` without children) prints `x` twice without `(*)`.

### AST-21 (`deps/resolve.rs` unit, fakes; `pacman` canned with `-Qq` → `ok("")`, fallback `fail(1, "")`, no `paru`/`yay` unless stated)

- T-AST21-1 port `ast21_include_makedepends_ignored` as a table. AUR package `aurx`, `pkgbuild_cache` returns `"depends=('glibc')\nmakedepends=('cmake')\ncheckdepends=('check')\noptdepends=('cups: printing support')\n"`. Defaults → `{glibc}`; `include_makedepends` → `{glibc, cmake}`; `include_checkdepends` → `{glibc, check}`; `include_optdepends` → `{glibc, cups}`; all three → 4 names. Reference: makepkg array semantics of the fixture.
- T-AST21-2 official optdeps: `-Si foo` (batched path) → glibc-style record with `Depends On : bar` and `Optional Deps : gd: for memusagestat` / `perl: for mtrace [installed]`. Default → `{bar}`; `include_optdepends` → `{bar, gd, perl}`.
- T-AST21-3 helper make/check deps: `script("paru", ...)` answering `--version` and `-Si -- aurx` with `Depends On : glibc`, `Make Deps : cmake`, `Check Deps : check`. Flags select as in T-AST21-1. (Field names per paru/yay AUR `-Si` output; confirm once against a live `yay -Si <aur package>` with maintainer approval. The test does not depend on the network.)
- `parse_pacman_si_optdeps` unit tests: the host glibc text above → `["gd","perl"]`; `None` → `[]`; `[installed]` stripped.
- T-W1D1 `batch_continues_after_failed_chunk`: 51 names `n00`..`n50`; first chunk key (50 names) → `fail(1, "error: package 'n07' was not found\n")`; `-Si n50` → record for `n50`. `batch_fetch_official_deps` result contains `n50` (today empty).

### SON-04 (`index/persist.rs` unit, `tempfile::tempdir()`)

- T-SON04-1 `save_replaces_and_leaves_no_temp`: save 2 packages, then 1 → loads 1; directory listing is exactly `["official_index.json"]`.
- T-SON04-2 `failed_rename_keeps_previous_and_removes_temp`: target path is an existing non-empty directory → `Err(Io)`; the directory and its contents unchanged; no `.official_index.json.tmp-*` in the parent.
- T-SON04-3 `save_through_symlink_keeps_link`: `link.json → real.json`; save via `link.json` → `link.json` still a symlink, `real.json` holds the new content.
- T-SON04-3b `save_through_dangling_symlink_creates_target`: `link.json → real.json`, `real.json` absent, directory writable → `Ok`; `link.json` is still a symlink and `real.json` holds the index. **Fails first** with the plain step-2 design (rename replaces the link).
- T-SON04-8 `save_retries_temp_name_collision`: pre-create `.official_index.json.tmp-<pid>-<n>` for the next counter value (test-only accessor) → save `Ok` through the atomic path: the original inode is replaced (inode number changes) and the pre-created file is untouched.
- T-SON04-4 `save_falls_back_in_read_only_dir`: existing writable file in a `0o555` dir → `Ok`, content updated. Skip at runtime if creating a probe file in the `0o555` dir succeeds (running as root).
- T-SON04-5 `save_keeps_permissions`: existing file `0o600` → still `0o600`.
- T-SON04-6 `save_if_nonempty_refuses_empty` (verify note's failing-first test): 2-package file, `save_to_disk_if_nonempty(&OfficialIndex::default(), p)` → `Ok(false)` and the file bytes unchanged; non-empty → `Ok(true)`. Today the function does not exist; the pinned behavior of plain `save_to_disk` (overwrites with `{"pkgs":[]}`) stays tested.
- T-SON04-7 concurrent saves from two threads (different indexes, 20 iterations each) → final file parses and equals one of the two.

### SON-11 (`types/index.rs` unit)

- `get_hits_case_insensitively` (`RipGrep` vs `ripgrep`).
- `get_miss_does_not_scan`: map built, then a package pushed to `pkgs` without rebuild → `get` is `None`; `#[allow(deprecated)]` legacy `find_package_by_name` is `Some` (pins the difference D4 accepts).
- `get_rejects_stale_hit`: map built, then `pkgs.swap(0, 1)` → `get("a").name == "a"`; legacy returns `"b"`.
- `get_empty_map_returns_first_duplicate`: `[endeavouros/dracut, extra/dracut]`, empty map → `endeavouros`.
- `get_follows_from_packages_first_wins` and `get_after_rebuild_is_last_wins` (settles OPEN-2 of wave 3).

### SON-12 + SON-V-02 (`index/fetch.rs` unit, `#[cfg(all(feature = "index", feature = "aur"))]`, `#[tokio::test]`, wiremock)

Fixture A, observed live per D7 for `repo=core`: `{"valid": false, "results": []}`. Fixture B (valid page, archweb JSON format): `{"version": 2, "limit": 250, "valid": true, "num_pages": 1, "page": 1, "results": [{"pkgname": "pacman", "pkgbase": "pacman", "repo": "core", "arch": "x86_64", "pkgver": "7.1.0", "pkgrel": "1", "epoch": 0, "pkgdesc": "A library-based package manager with dependency support"}]}`. Calls use `fetch_via_api_from(&reqwest::Client::new(), &format!("{}/packages/search/json/", server.uri()), &[("core","Core")], &["x86_64"])`.

- T-SON12-1 `api_queries_capitalized_repo`: mock matches `query_param("repo","Core")`, `arch=x86_64`, `limit=250`, `page=1` with `.expect(1)` → B; index has 1 package `core/pacman 7.1.0-1`. Today the request says `repo=core`.
- T-SON12-2 `api_valid_false_is_err`: A → `Err(Parse(msg))`, `msg` contains `repo=Core` and the server URI. Today: `Ok` with 0 packages.
- T-SON12-3 `api_caps_num_pages`: B with `"num_pages": 1000000` → `Err` mentioning `1000000` and `200`; `.expect(1)` (no page 2).
- T-SON12-4 `api_rejects_oversized_body`: `Content-Length` above 8 MiB → `Err(InputTooLong)` (from `read_bounded_response_text`).
- T-SON12-5 `api_paginates`: page 1 and page 2 (`num_pages: 2`) with one package each → 2 packages.
- The global archlinux rate limiter adds about 0.5-1 s per request; keep each test at 1-2 requests. If wave 6 adds a limiter reset helper, call it first.

### SON-10 (`index/query.rs` unit)

- Mixed-case names (`RipGrep`, `ripgrep-all`, `Vim`) against `"RIP"`, `"rip"` and a non-ASCII query `"ö"` with a package `pkg-ö`. Expected results are listed literally in the test and match the pre-change output.

### Regression pins

- All existing tests stay green unchanged except: deprecated-call tests get `#[allow(deprecated)]`; host-dependent `source.rs`/`reverse.rs` tests converted to fakes.
- Wave 0-4 tests that assert argv through `invocations()` pass unchanged.

## 8. Verification

Run on the final tree, serialized on the host lock (`flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build ...`, default `CARGO_BUILD_JOBS`):

```
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo check
cargo check --no-default-features
cargo check --no-default-features --features deps
cargo check --no-default-features --features index
cargo check --no-default-features --features index,aur
cargo test -- --test-threads=1
cargo test --all-features -- --test-threads=1
cargo test --no-default-features --features deps -- --test-threads=1
cargo test --no-default-features --features index -- --test-threads=1
RUSTDOCFLAGS="-D warnings" cargo doc --all-features --no-deps
cargo test --doc --all-features
cargo semver-checks check-release --release-type minor --default-features
cargo semver-checks check-release --release-type minor --all-features
cargo semver-checks check-release --release-type minor --only-explicit-features --features aur,deps,index,install,news,sandbox
cargo +1.91 check --locked --all-features                # rustix is a new direct dependency
bash dev/scripts/complexity_selftest.sh                  # analyzer self-test passes
bash dev/scripts/complexity_report.sh --quiet --threshold 25 src   # Violations: 0
grep -rn 'Command::new\|\.output()' src --include=*.rs    # only process.rs, types/install.rs, test code
grep -rn END_OF_OPTIONS src                               # only process.rs, cli_operands.rs
```

Expected: all pass; semver-checks reports additive changes only; the only `Cargo.toml` change is the optional Unix `rustix` dependency (OPEN-2), with `Cargo.lock` reusing the existing 1.1.x entry; the MSRV 1.91 check passes. Failing-first evidence for each section 7 test is recorded in the PR file. T-AST16-6 is recorded under `timeout 60`, and T-AST01-2's child is recorded aborting before the fix.

## 9. CHANGELOG and PR file

Under wave 0's `## [Unreleased]` (renamed `[0.4.0]` at release):

**Added**
- `OfficialIndex::get`: name lookup that never scans on a miss and never returns a package with a different name when the name map is stale.
- `index::save_to_disk_if_nonempty`: saves like `save_to_disk` but keeps the previous file when the index is empty (`Ok(false)`).

**Changed**
- `DependencyGraphResolution::render_tree` prints a node's dependencies only once; later occurrences appear as `name (*)`. Output for trees and cycles is unchanged. Rendering is iterative and no longer overflows the stack on deep graphs.
- `ResolverConfig.max_depth` documentation: neither `resolve` nor `resolve_graph` reads it; use `DependencyGraphConfig::max_depth`.

**Deprecated**
- `OfficialIndex::find_package_by_name`: use `OfficialIndex::get`. Migration: `index.find_package_by_name(name)` → `index.get(name)`. Difference: `get` returns `None` for a package added to `pkgs` after the last `rebuild_name_index` (call `rebuild_name_index` or build with `OfficialIndex::from_packages`).

**Fixed**
- pacman, paru and yay calls no longer hang: local pacman queries are stopped after 10 s, AUR helper calls and the full `pacman -Qi` snapshot after 30 s, and output above 64 MiB is rejected. The process is killed and reaped, and the call reports failure through its existing error or fallback path.
- Reverse-dependency analysis starts at most 8 per-package `pacman -Qi` calls plus one full `pacman -Qi`, instead of one call per visited package.
- `determine_dependency_source` reports installed foreign (AUR/local) packages as `Local` and installed repository packages with their sync repository. It used to guess `core`/`extra` from the package name. Reverse-dependency reports now carry the sync repository and `is_core` instead of `Local` for every package.
- `resolve_graph` no longer fetches metadata for packages beyond `max_nodes`.
- `DependencyResolver::resolve` honors `ResolverConfig::include_optdepends`, `include_makedepends` and `include_checkdepends`.
- `batch_fetch_official_deps` keeps going after a failed batch of 50 names.
- `save_to_disk` replaces the file atomically (temp file + rename in the same directory) when it can create the temp file, writes through symlinks, keeps file permissions, and on a failure in the atomic path leaves the previous file intact. In a read-only directory or for a dangling symlink it keeps 0.3.0's in-place write.
- The archweb API fallback of `fetch_official_index_async` (used when pacman is unavailable) now queries the repository names archweb accepts. It returns an error instead of an empty index when archweb rejects the query, and it caps the response size and page count.
- `search_official` lowercases the query once per search.

**PR file:** create `dev/PR/PR_wave05-subprocess-perf-index.md` from `.github/PULL_REQUEST_TEMPLATE.md`:
- Summary: the section 2 table.
- Type: `fix`, `perf`, `feat` (additive API), `deprecation`.
- How to test: section 8 commands.
- Notes for reviewers: the runner contract (io::Result, unchanged spawn errors, test override), OPEN-1/OPEN-2 resolutions, the AST-18 `-Si` vs `-Qqm` reasoning, the `max_depth` documentation correction, wave 3 OPEN-1/OPEN-2 settlements, W1-D1 carried in, the network-test sweep list, failing-first output.
- Deprecations: `OfficialIndex::find_package_by_name` → `OfficialIndex::get`.
- Breaking changes: none; semver-checks output attached.

## 10. Cross-wave dependencies and file ownership

### 10.1 Files this wave edits

`src/process.rs` (new), `src/lib.rs` (one `mod` line), `src/error.rs` (rustdoc of `IndexError::Spawn` only), `src/deps/query.rs`, `src/deps/deptest.rs`, `src/deps/source.rs`, `src/deps/reverse.rs`, `src/deps/resolve.rs`, `src/deps/parse.rs` (new private parsers), `src/deps/graph.rs`, `src/types/dependency.rs` (`ResolverConfig` rustdoc only), `src/index/installed.rs`, `src/index/explicit.rs`, `src/index/fetch.rs`, `src/index/persist.rs`, `src/index/query.rs`, `src/index/mod.rs` (re-export), `src/prelude.rs` (re-export), `src/types/index.rs`, `tests/index_integration.rs`, `tests/deps_integration.rs` (golden/regression tests), `examples/index_example.rs`, `CHANGELOG.md`, `dev/PR/PR_wave05-subprocess-perf-index.md`.

### 10.2 Order and interfaces

- **Order:** 0 → 1 → 2 → 3 → 4 → **5**, all merged into `release/0.4.0` before wave 5 branches. Waves 2, 3 and 5 share `deps/query.rs`/`resolve.rs`/`reverse.rs` (findings document: no concurrent writers). Wave 4 and wave 5 share `deps/graph.rs` and `deps/parse.rs`:
  - wave 4 owns `selected_dependencies`/optdepends split (AST-07, baseline `:706-727`), SRCINFO dedup (AST-19) and `is_valid_package_token` (AST-20);
  - wave 2 owns `intersect_requirement`, `update_lower`, `update_upper`, `range_is_valid` and their bound-key helpers; wave 5 does not edit them. Wave 5 owns the main loop and frontier (`:1042-1160`), the child-queue block of `process_found_metadata` (`:880-900`), and `render_tree` (`:1170-1280`).
- **Needs from wave 0:** `FakeTools::{canned, script, invocations, invocation_count, isolate_path}`, `TOOL_PATH_LOCK` rule. `script()` bodies here use `exec sleep 3600`, `$(dirname "$0")`, `head`, `yes` (all in `/usr/bin` under the script's `PATH=/usr/bin:/bin`).
- **Needs from wave 1:** `crate::cli_operands::{END_OF_OPTIONS, is_option_like}` and the 17 guarded sites. Guards stay. Explicit `END_OF_OPTIONS` args move into `ToolCommand::operands`.
- **Needs from wave 2:** `deps/deptest.rs` (`run_deptest`) and the full-version query twins. Each is wrapped by the runner. Wave 5 does not touch `intersect_requirement` or its helpers (wave 2's).
- **Needs from wave 3:** `PkgInfoLookup` classification in `reverse.rs`, `list_repo`, `query_package_names`, `IndexError`, `OfficialIndex::from_packages`. Settles wave 3 OPEN-1 (no public archweb fetch) and OPEN-2 (`get` follows the map; scan is first-wins).
- **Provides to wave 6:** nothing in `client.rs`/`health.rs`. Wave 6 owns `health.rs:72` (SOL-14). Wave 6's limiter changes affect T-SON12 timing; if wave 6 adds a test reset for the limiter, the T-SON12 tests call it.
- **Provides to wave 9:** `OfficialIndex::get` exists. Wave 9's constructors for `OfficialIndex` (`types/index.rs`) come after this wave and must not add another lookup.
- **Provides to wave 11:** section 10.3.

### 10.3 Pacsea impact (wave 11)

- **Empty-index save:** `pacsea/src/index/persist.rs:40-56` warns and then saves an empty index; `integrations/arch_toolkit/index.rs:164-167` calls `arch_toolkit::index::save_to_disk`. Switch `save` to `save_to_disk_if_nonempty` and log `Ok(false)` as "kept the previous index (refresh returned no packages)". Callers: `index/update.rs:68`, `index/enrich.rs:142,314`, `index/mirrors.rs:644`. Atomic replace needs no Pacsea change.
- **Sync calls from async code (AST-16 is Pacsea-side here):** `integrations/arch_toolkit/sandbox.rs:25-26` (`installed_packages()`, `provided_packages()`) and `:68`, `:106` (`analyze_srcinfo`/`analyze_pkgbuild`, which spawn `pacman -T`/`-Q` after wave 2) run inside `async fn`s and block an executor thread. With wave 5 a stall is bounded by 10 s per call but still blocks. Wrap them in `tokio::task::spawn_blocking` (the PKGBUILD fallback at `:102` already does). Also `events/preflight/keys/action_keys.rs:394` calls `resolve_dependencies` synchronously in a key handler (UI thread); move it to the preflight worker (`app/runtime/workers/preflight.rs:43` already runs it off-thread).
- **Timeout messages:** `integrations/arch_toolkit/deps.rs` `resolve_dependencies` / `resolve_reverse_dependencies` log "install pacman or an AUR helper and retry" / "verify pacman is available" on any error. Include the error text, since a timeout now arrives through the same path.
- **AST-18 display:** dependency rows from `resolve` now show `Local` for installed foreign packages, and removal-preflight rows show the real repo and `is_core`. Check the source/core columns in the preflight tabs.
- **`find_package_by_name`:** Pacsea calls its own `crate::index::find_package_by_name` (`events/utils.rs:349`, `events/modals/common.rs:1249`, `optional_deps.rs:154,330,464`), not the toolkit method. No migration needed. Pacsea's own `rebuild_name_index` (`src/index/mod.rs:42`) is last-wins. After wave 3's order-preserving fetch, consider first-wins there for duplicate names (`dracut`).
- **AST-21, AST-06, AST-01, SON-12:** no Pacsea call path (Pacsea uses `DependencyResolver::new()`, no graph API, pacman-only fetch).

## 11. Risks and rollback

| Risk | Mitigation |
| --- | --- |
| A slow host exceeds 10 s on a legitimate local query (cold HDD, huge DB) | Generous defaults; the full `-Qi` snapshot gets 30 s and falls back per package; timeouts log at `warn!` with elapsed time and command, so reports are diagnosable. Constants live in one place. |
| A descendant leaves the process group (`setsid`) and keeps a pipe open (OPEN-2) | The group kill covers ordinary helper children (T-AST16-9). For an escaped descendant the readers get a 200 ms grace, are detached with a `warn!`, and the call still returns on time. Documented in `process.rs`. |
| Thread spawn overhead per subprocess | Two short-lived threads per call (tens of µs) against 17 ms+ per process. |
| The snapshot threshold delays the speed-up for mid-size walks | At most 8 × 17 ms extra; OPEN-1 can lower it. |
| AST-18 changes labels Pacsea displays | Wave 11 checks the preflight tabs; CHANGELOG entry. |
| `render_tree` output change breaks someone's snapshot | No known consumer; trees and cycles are byte-identical; CHANGELOG "Changed". |
| Gate at the node limit drops an edge to an existing provider node | Only at the limit, which already marks the graph as partial; diagnosed as `NodeLimit`. |
| Atomic save: different permissions/ownership or symlink semantics | Permissions copied; symlink written through; ownership noted. Direct-write fallback for read-only dirs. |
| archweb response shape differs from fixture B (e.g. capitalized `repo`) | `repo` is taken from the pacman name, not the response; only `valid`, `results`, `num_pages` and per-result `pkgname/pkgver/pkgrel/pkgdesc/arch` are read, as today. |
| Rate limiter makes wiremock tests slow | One or two requests per test. |

Rollback: revert the wave 5 merge commit on `release/0.4.0`. The public additions (`get`, `save_to_disk_if_nonempty`) and the deprecation revert with it. Waves 6+ that used `get` would need their calls switched back, so prefer a fix-forward if a later wave is already merged. No stored data format changes: the saved JSON is byte-identical for the same index.

## 12. Acceptance criteria

- [ ] `src/process.rs` exists with the step 1 contract; the two greps in section 8 give only the allowed files.
- [ ] T-AST16-1..9 pass; T-AST16-2/5/9 show the child (and for 9 the grandchild) pid gone from `/proc`; the detached-reader counter is 0 in T-AST16-9; T-AST16-6 hung before the fix (recorded under `timeout 60`).
- [ ] T-AST15-1..5 pass; T-AST15-1 shows 8 per-package calls + 1 snapshot (was 20).
- [ ] T-AST18-1..6 pass; `determine_dependency_source` rustdoc no longer mentions reading `Repository` from `-Qi`.
- [ ] T-AST06-1 shows 1 provider request for `max_nodes 1` (was 101); T-AST06-4/6 keep the 0.3.0 admitted set within `max_nodes + max_concurrency - 1` requests; T-AST06-5 shows no NodeLimit when a reserved name maps to an existing node; T-AST06-3 goldens equal the pre-change capture.
- [ ] T-AST01-1 line count equals roots + distinct edges (was 19,531); T-AST01-2 child failed before and passes after; T-AST01-3/4 byte-identical to pre-change output.
- [ ] Wave 2's interval tests still pass unchanged; no diff in the four interval functions; T-AST21-1..3 and T-W1D1 pass; `ResolverConfig.max_depth` rustdoc states it is unused.
- [ ] T-SON04-1..7 pass; no temp file remains after any successful or failed save in the tests.
- [ ] `OfficialIndex::get` and the deprecation (exact note text from 4.2) present; no in-crate deprecated call without `#[allow(deprecated)]` on a test fn; `cargo test --doc` passes with wave 0's `deny(deprecated)` doctest attribute.
- [ ] T-SON12-1..5 pass with no real network access; the network-test sweep list is in the PR file.
- [ ] SON-10 test passes with identical results.
- [ ] Section 8 commands pass; semver-checks additive only; CHANGELOG entries and the PR file present.

## 13. Branch

`wave05/subprocess-perf-index`, merged into `release/0.4.0`.

## Discovered while planning

- **`ResolverConfig.check_aur` is read nowhere.** `grep -rn check_aur src` finds only the field, its `Default` and one test (`resolve.rs:1387,1392`). Same class as AST-21's `max_depth`. Out of scope; a documentation fix like `max_depth`'s in a later wave, or decide its meaning.
- **Reverse `is_system` uses only the `base`/`base-devel` group test** (`reverse.rs:518-520`), while the forward path uses `is_core || is_system_package(name)` (`resolve.rs:288`). On this host `glibc` has `Groups : None`, so a reverse report never marks glibc as a system package (finder evidence for AST-18). After this wave `is_core` is correct in reverse reports, so aligning `is_system` is a one-line change. Not done here because it changes a displayed flag beyond AST-18's scope; candidate for wave 11's Pacsea check or a follow-up.
- **API fallback drops the epoch** (`fetch.rs` builds `pkgver-pkgrel` and ignores `epoch`). This is the SOL-13 defect class (wave 2 fixes it for `aur/official.rs`). If wave 2's epoch helper is crate-visible, applying it in `fetch_via_api_from` is one line; left out of scope here because no test fixture of a real epoch-bearing archweb row exists yet.
