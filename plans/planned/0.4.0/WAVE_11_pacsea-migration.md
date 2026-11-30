# Wave 11: Pacsea migration to arch-toolkit 0.4.0 (D6)

Inputs: `plans/planned/IMPROVEMENT_FINDINGS_2026-11.md` ("Wave 11", deprecation inventory, D2/D3/D4/D6/D9), the wave plans `WAVE_00`..`WAVE_10` in this directory (every "Pacsea" and "wave 11" note), Pacsea at `/mnt/SSD_NVME_4TB/GitHub/pacsea` (`main` at `86ee3edf`, pins `arch-toolkit = "=0.3.0"`), and arch-toolkit `main` at `0f3a06f` (read-only context). All Pacsea line numbers below were read at `86ee3edf`.

The work happens in the **Pacsea** repository. arch-toolkit is not edited by this wave, apart from the release-prep prerequisite in section 10.1, which belongs to the release step.

## 1. Goal

arch-toolkit 0.4.0 deprecates two functions Pacsea calls and changes several answers Pacsea shows to users without any compiler signal. Pacsea builds with `cargo clippy --all-targets --all-features -- -D warnings`, so the deprecations turn into build errors as soon as the pin moves to 0.4.0. The behavior changes matter more. An AUR "Too many package results." now arrives as an error, and Pacsea's message for that error tells the user to check the network. A failed reverse-dependency query now returns `Err`, and Pacsea turns any `Err` into "No installed packages depend on the removal list" in green. This wave moves Pacsea to `=0.4.0` with every deprecated call replaced rather than allowed, shows the new failures with honest messages, takes the index refresh onto the new tolerant fetch API, and fixes the Pacsea-side bugs the earlier waves traced back to Pacsea code. The Pacsea suite run against the final `release/0.4.0` tree is the gate before arch-toolkit `v0.4.0` is tagged.

## 2. Scope

| ID | Source | Pacsea change |
| --- | --- | --- |
| P1 | D6, inventory | `Cargo.toml:25` pin `=0.3.0` → `=0.4.0`; development against `release/0.4.0` through an untracked `.cargo/config.toml` patch (section 6, step 0). |
| P2 | wave 3 (D4), deprecation | `integrations/arch_toolkit/index.rs:46` `fetch_official_index_for_repos_async` → `fetch_official_index_with_async`; per-repo failure policy (OPEN-3). |
| P3 | wave 2 (AST-04), deprecation | `integrations/arch_toolkit/deps.rs:142` `get_installed_version` → `get_installed_full_version`. |
| P4 | wave 2 §5 / Discovered | Pkgrel-only updates not detected: `events/install/mod.rs:509-516`, `events/preflight/keys/command_keys.rs:268-275`, `events/search/preflight_helpers.rs:238-245` strip `-pkgrel` before comparing. One shared helper with a full-version comparison. |
| P5 | wave 3 (D2) | `integrations/arch_toolkit/aur.rs:37` (search) and `:56-65` (details): RPC rejections (`Error::Parse`) get the server's message instead of "check the network". |
| P6 | wave 3 (D3) | `integrations/arch_toolkit/deps.rs:52-63`: an `Err` from `ReverseDependencyAnalyzer::analyze` becomes a visible "could not determine reverse dependencies" state in the summary tab, the deps tab and the risk score, not "no dependents". |
| P7 | wave 1 (5.2) | `src/index/update.rs:174` fake pacman reads `repo="$2"`, which is `--` after wave 1. Read the last argument. |
| P8 | wave 5 §10.3 (SON-04) | `integrations/arch_toolkit/index.rs:164-167` and `index/persist.rs:40-56`: switch to `save_to_disk_if_nonempty`, keep the previous file when the in-memory index is empty. |
| P9 | wave 9 (SON-13), OPEN-2 | Replace arch-toolkit struct literals with constructors: `index.rs:182` (via `from_packages`, see 3), `index.rs:220`, `sources/details.rs:503`, `install.rs:151` (inside `const fn`), tests `aur.rs:243`, `news.rs:160`. |
| P10 | wave 5 §10.3 (AST-16, Pacsea side) | `integrations/arch_toolkit/sandbox.rs:25-26,68-73`: blocking pacman calls inside `async fn` move into `tokio::task::spawn_blocking`. |
| P11 | D4 consequence, wave 5 §10.3 | Pacsea's own `OfficialIndex::rebuild_name_index` (`src/index/mod.rs:42-48`) is last-wins; with pacman.conf order it would pick the lowest-priority repo for duplicate names. Switch to first-wins (OPEN-1). |
| P12 | wave 6 §5.1 | Measured AUR selection/prefetch latency, 0.3.0 vs 0.4.0, with an `#[ignore]` live probe test. |
| P13 | wave 6 Discovered | Pacsea's PKGBUILD limiter (`sources/pkgbuild.rs:80-110`) stamps before the sleep and duplicates the toolkit's AUR limiter. Limit only the GitLab (official) path and stamp the scheduled start. |
| P14 | wave 1 Discovered 2 | Pacsea's own `pacman -Qi` calls without `--`: `logic/preflight/metadata.rs:105`, `logic/preflight/batch.rs:91-92`. |
| C1-C9 | waves 2, 4, 5, 6, 7, 8, 10 | Check-only items with no expected code change (section 5, table B). Each is ticked from a test or a recorded observation. |

**Non-goals**

- Replacing Pacsea's own `chrono = "0.4.44"` (`Cargo.toml:63`, used in about ten files, e.g. `src/sources/feeds/helpers.rs:522`). Wave 10 removes chrono from arch-toolkit only; Pacsea's `cargo audit` keeps whatever it reports for chrono today. Listed as a follow-up.
- A "rate limited, waiting" UI hint for the wave 6 cooldown (wave 6 §5.2 leaves it open). Default: not added. The toolkit's `warn!` already logs it.
- Moving the synchronous dependency-retry key handler (`events/preflight/keys/action_keys.rs:393-394`) onto the preflight worker. Wave 5 bounds a stall to 10 s per pacman call. Follow-up.
- Switching `logic/sandbox/mod.rs:101-102` to `parse_pkgbuild_deps_for` (wave 4, optional). Only that module's own tests call these wrappers. Not done.
- Surfacing forward-resolution errors (`resolve_dependencies`, `deps.rs:21-38`) in the UI. They still degrade to an empty list after a warning, as today. Only the reverse path is a safety issue (D3).
- Aligning reverse `is_system` with the forward path (wave 5 Discovered). Display-only, and owned by arch-toolkit.
- Releasing a new Pacsea version, `CHANGELOG.md`, README or wiki edits (Pacsea `AGENTS.md`: no `*.md` edits unless asked). Release-note text is proposed in section 9.
- Any arch-toolkit source change. A Pacsea finding that needs one goes back to `release/0.4.0` as a separate fix and restarts the gate (section 10.2).

## 3. Decisions applied

- **D6:** one 0.4.0 release, and Pacsea moves to it in the same effort. Pacsea pins `=0.4.0` exactly, matching its current exact-pin style. Every deprecation error is fixed by replacing the call. No `#[allow(deprecated)]` is added anywhere in Pacsea.
- **D2:** search and details map `arch_toolkit::Error::Parse(message)` to a message that carries the server text. Every other variant keeps the existing "check the network" wording.
- **D3:** an `Err` from reverse analysis is never presented as zero dependents (P6).
- **D4:** the refresh uses `fetch_official_index_with_async(repos, IndexFetchOptions::new())`. `repos.conf` entries that pacman does not know yet are skipped with a warning (OPEN-3). Result order follows the caller's order: `pacman.conf`, then `repos.conf`.
- **D9 / AST-02 / AST-04:** the sandbox tab shows foreign installed deps and full `pkgver-pkgrel` versions, and shows unversioned provided deps as satisfied. `get_dependency_status_icon` (`ui/modals/preflight/tabs/sandbox.rs:517-536`) already maps these fields correctly, so this is a check plus a pinning test, not a code change.
- **D1 (AST-03):** Pacsea calls `version_satisfies` only through its wrappers (`integrations/arch_toolkit/deps.rs:156-158` → `logic/deps.rs:155-157`). `grep -rn 'version_satisfies(' src` finds no other caller. All five rows of Pacsea's matrix test (`deps.rs:346-362`) and the epoch test (`:331-333`) give the same answer under vercmp. The unknown-operator row `~1.5 → true` relies on the unchanged `_ => true` arm (`arch-toolkit src/deps/version.rs:223`). **No code change needed**; the tests must stay green.
- **Wave 9 OPEN-2, settled here:** the toolkit index Pacsea builds in `toolkit_index` (`index.rs:179-188`) is used only for `search_official` and for `save_to_disk`. `search_official` scans `pkgs` (`arch-toolkit src/index/query.rs`), and `save_to_disk` skips `name_to_idx` (`persist.rs:103`). The name-map precedence is therefore unobservable in Pacsea, so use `OfficialIndex::from_packages(pkgs)`. It needs no public-field writes, so it survives a future `#[non_exhaustive]`. The round-trip test at `index.rs:290-302` (`name_to_idx.get("ripgrep") == Some(&0)`) still holds, because the name is unique there.

**OPEN items (each with a default; the implementer is not blocked)**

- **OPEN-1, Pacsea's own duplicate-name precedence** (`src/index/mod.rs:42-48`, last-wins). Pacsea's `find_package_by_name` (`src/index/mod.rs:182`, used by `events/utils.rs:349`, `events/modals/common.rs:1249` and `optional_deps.rs`) resolves duplicate names through this map. 0.3.0 returned packages sorted by repo name, so last-wins picked the alphabetically last repo. With pacman.conf order, last-wins picks the lowest-priority repo, while pacman installs from the first. **Default: first-wins** (`entry(..).or_insert(i)`), with a test using the real duplicate case (`dracut` in two repos). Alternative: keep last-wins and accept the change. Not recommended.
- **OPEN-3, per-repository failure policy.** The new API returns `Ok(report)` with `failures` when only some repos fail. Accepting a partial report would replace the index with one missing a whole repository, and `update.rs:63-68` would persist that. **Default:** a failure of a repo that `detect_enabled_repos()` returned (that is, from `pacman.conf`) is treated as a failed refresh: return `Err`, and the previous index stays in place, as in 0.3.0. A failure of a repo that only `repos.conf` added gives a `tracing::warn!` and is skipped (the D4 goal).
- **OPEN-4, update-detection semantics (P4).** Wave 2 recommends comparing full versions with `!=` to keep today's "any difference" semantics. A downgrade (target older than installed) also counts as "update", as today. **Default: `!=` on full versions.** `compare_versions(..) == Greater` is the stricter alternative.
- **OPEN-5, latency acceptance (P12).** The live probe sends about 75 AUR requests per build, which is about the traffic of normal browsing. **Default:** run it once per build with the maintainer's OK. If it is declined, record the gap in the PR file. Stop and ask the maintainer before tagging when the 0.4.0 median for one selection exceeds 0.3.0 by more than 150 ms, or a 60-request burst takes more than 1.25× as long.

## 4. Public API changes

**arch-toolkit:** none. This wave only consumes:

| Item (wave) | Signature used by Pacsea |
| --- | --- |
| `arch_toolkit::index::fetch_official_index_with_async` (3) | `async fn(repos: Vec<String>, options: IndexFetchOptions) -> Result<IndexFetchReport, IndexError>` |
| `arch_toolkit::index::IndexFetchOptions::new` (3) | `const fn() -> Self` (non-strict) |
| `IndexFetchReport { index, fetched_repos, failures }` (3) | read-only fields; `RepoFetchFailure { repo, kind, status, stderr }` with `Display` |
| `IndexError` (3) | `Display`; Pacsea only stringifies it |
| `arch_toolkit::OfficialIndex::from_packages` (3) | `fn(Vec<OfficialPackage>) -> Self` |
| `arch_toolkit::index::save_to_disk_if_nonempty` (5) | `fn(&OfficialIndex, &Path) -> Result<bool>` |
| `arch_toolkit::deps::get_installed_full_version` (2) | `fn(&str) -> Result<String>` |
| `OfficialPackage::new(..).with_repo/with_arch/with_version/with_description` (9) | builders |
| `InstallOptions::new().with_needed/with_noconfirm/with_aur_only` (9) | `const fn` builders |
| `AurPackage::new(..).with_*`, `SecurityAdvisory::new(..).with_*` (9) | builders (tests only) |

If a wave changed one of these names during implementation, use the name merged on `release/0.4.0`. A difference from this table is a wave-plan deviation and must be named in the PR file.

**Pacsea (binary crate with a `lib.rs`; no external API contract):**

- `logic::deps::ReverseDependencyReport` (`src/logic/deps.rs:19-25`) gains `pub error: Option<String>` (rustdoc: "Set when the analysis could not run; the dependency rows are then empty and must not be read as 'no dependents'."). `Default` stays derived. Literal sites to update: `integrations/arch_toolkit/deps.rs:53`, and tests that build the struct (`grep -rn "ReverseDependencyReport {" src`).
- The preflight result channel changes from `Vec<DependencyInfo>` to a new `pub struct DependencyResolutionResult { pub dependencies: Vec<DependencyInfo>, pub error: Option<String> }` (in `src/state/modal.rs` next to `DependencyInfo`, What/Inputs/Output/Details rustdoc). Sites: `app/runtime/channels.rs:113,115,204`, `app/runtime/workers/preflight.rs:21,34-35,50-56,75`, `app/runtime/event_loop.rs:596-597`, `app/runtime/handlers/install.rs:319-325` and its tests (`:418`, `:464`).
- New private helper `logic::deps::has_version_update(target: &str, installed: &str) -> bool` (P4) and `fn fetch_official_packages_for(detected: Vec<String>, additions: Vec<String>) -> Result<Vec<OfficialPkg>, String>` in `integrations/arch_toolkit/index.rs` (P2). Both get What/Inputs/Output/Details rustdoc.
- New i18n key `app.modals.preflight.summary.dependents_unknown` in `config/locales/en-US.yml` (next to `no_dependents`, line 962), `de-DE.yml` and `hu-HU.yml`.

## 5. Behavior changes without compiler signal

**A. Changes Pacsea makes in this wave**

| Change | Who sees it | Release-note line (proposed) |
| --- | --- | --- |
| AUR search rejected by the server shows `AUR rejected the search: Too many package results. Use a longer or more specific query.` instead of "no results" (0.3.0) or "check the network". | Users typing short queries | "AUR search errors from the server (for example 'Too many package results') are shown as such instead of an empty result list." |
| Removal preflight shows "Could not determine reverse dependencies: …" (yellow) and adds a +3 risk reason when pacman cannot be queried. Before, it showed green "No installed packages depend on the removal list." | Removal users on hosts where `pacman -Qi` fails | "Removal preflight no longer reports 'no dependents' when the dependency check failed." |
| Index refresh succeeds when a `repos.conf` repository is not in `pacman.conf` yet; that repo is skipped with a log warning. A failing `pacman.conf` repo still fails the refresh and keeps the old index. | Users of custom repos | "A repository added in repos.conf but not yet applied to pacman.conf no longer breaks the package index refresh." |
| Index rows follow `pacman.conf` order (then `repos.conf`), no longer alphabetical by repo. Duplicate names resolve to the first repo (OPEN-1). | Search result order for equal scores; package lookups for duplicate names | "Packages present in several repositories now resolve to the repository pacman would use." |
| Pkgrel-only and epoch-only updates (`1.2-1` → `1.2-2`) count as updates in the install, preflight and search paths, no longer as "reinstall". | Users installing an updated package | "Updates that only change the package release are detected." |
| An empty in-memory index no longer overwrites the saved index file. | Startup after a failed refresh | "A failed refresh no longer replaces the cached package index with an empty one." |
| Sandbox analysis no longer blocks a Tokio worker thread on pacman calls. | Everyone (responsiveness) | none |
| PKGBUILD previews of AUR packages are spaced only by the toolkit's limiter. GitLab (official) fetches keep 200 ms spacing measured from the scheduled start. | Fast scrolling | none |

**B. Changes arriving from arch-toolkit that Pacsea only checks (C items)**

| # | Change (wave) | Pacsea surface | Check |
| --- | --- | --- | --- |
| C1 | Full versions in `DependencyStatus::Installed/ToUpgrade`, `DependencyDelta.installed_version` (2) | deps tab; sandbox tab `:773` | Value shows `1.2-1`; no parsing of these strings in Pacsea (`grep -rn "installed_version" src/ui`). |
| C2 | Foreign installed deps evaluated (D9); provided deps via `pacman -T` (2) | sandbox tab `:517-536` | Pinning unit test (section 7, T8). |
| C3 | Versioned conflicts and incompatible ranges (2) | preflight conflicts | Existing tests green; note any changed fixture. |
| C4 | Official details version with epoch `2:1.0-1` (2, SOL-13) | `sources/details.rs:518-525` copies `package.version` to `PackageDetails.version` | Display only; `grep -rn "details.version\|\.version.split" src` shows no parse that breaks on `:`. |
| C5 | Parser fixes: `which`/`at`/`r` kept, split `.SRCINFO` projection, arch arrays (4) | resolver rows; sandbox tab | `logic/sandbox` and `integrations/arch_toolkit/sandbox.rs` tests green or value change recorded. |
| C6 | Subprocess deadlines, `-Qi` snapshot, `Local` source for foreign installed packages, real repo and `is_core` in reverse rows (5) | deps and removal rows (source/core labels) | Existing mapping `deps.rs:229,272-274` unchanged; spot-check by test fixture. |
| C7 | Rate limiter spacing and server cooldown (6); PKGBUILD timeout inherits client timeout (D5) | every AUR request; Pacsea sets 10 s | P12 measurement; no code change. |
| C8 | Pinned-comment classification (8); request permit released before cache write (7) | `sources/news/aur.rs:41-60` | No code change; existing tests green. |
| C9 | chrono → jiff inside arch-toolkit, date strings unchanged (10); `lru` 0.18 only (0) | news dates, comment dates | Existing date tests green; `Cargo.lock` has one `lru` (0.18.x) and gains `jiff`. |

## 6. Implementation steps

Work in a Pacsea worktree on branch `feat/arch-toolkit-v0.4.0-migration`, created from Pacsea `main`. Use a separate target directory, e.g. `CARGO_TARGET_DIR=/mnt/SSD_NVME_4TB/Development/Build/pacsea-atk-040/target`. Run every cargo command as `flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build cargo …` with the default 4 jobs. One commit per step is fine. New functions stay under cognitive complexity 25 and 150 lines and get What/Inputs/Output/Details rustdoc. Pacsea enforces `missing_docs_in_private_items`, so private items need rustdoc too.

**Step 0: point Pacsea at `release/0.4.0` without committing the override.**

1. Create a read-only arch-toolkit worktree: `git -C /mnt/SSD_NVME_4TB/GitHub/arch-toolkit worktree add --detach /mnt/SSD_NVME_4TB/Development/Scratch/arch-toolkit-release-0.4.0 release/0.4.0`. Record its SHA in the PR file.
2. In the Pacsea worktree, create `.cargo/config.toml` containing `[patch.crates-io]` and `arch-toolkit = { path = "/mnt/SSD_NVME_4TB/Development/Scratch/arch-toolkit-release-0.4.0" }`. Resolve the exclude file with `git -C <pacsea-worktree> rev-parse --git-path info/exclude` (in a linked worktree `.git` is a file, and this resolves to the main checkout's shared `.git/info/exclude`; W11-R1-7) and append the narrow rule `/.cargo/config.toml`. The exclusion is shared by every Pacsea worktree, which is harmless for that path; remove the line after phase C. The final `git status --porcelain` / tracked-file checks stay. Cargo applies `[patch]` from config files (stable since Cargo 1.56), so `security-check.sh` and every other cargo command pick it up without a `Cargo.toml` change.
3. Change `Cargo.toml:25` to `version = "=0.4.0"` (features unchanged). The patch applies only when the path crate's version satisfies the requirement, so the worktree's `Cargo.toml` must say `0.4.0`. If the release-prep bump (10.1) has not landed yet, bump it locally in the scratch worktree for iteration only (`git -C … stash` before updating). Final evidence needs the real bumped tip.
4. Run `cargo update -p arch-toolkit` and check `cargo tree -i arch-toolkit` shows the path source. **Do not commit `Cargo.lock` from this state:** it records a path source. Step 15 regenerates it.
5. Run `cargo clippy --all-targets --all-features -- -D warnings` and save the output in the scratch area. Expected deprecation errors: `integrations/arch_toolkit/index.rs:46` and `integrations/arch_toolkit/deps.rs:142`. Any other error means a wave departed from its plan; note it in the PR file and handle it like these two.

**Step 1 (P7): fix the fake pacman.** `src/index/update.rs:174`: `repo="$2"` → `repo="${@: -1}"`. The wave 1 plan predicts that `update_merges_preserving_enriched_fields_and_notifies_on_name_changes` fails before this line changes and passes after it. Check with `cargo test update_merges -- --test-threads=1`. No other Pacsea fake reads an operand position (wave 1 §5.2, confirmed by `grep -rn '\$2' src --include=*.rs`).

**Step 2 (P2, OPEN-3): index refresh.** In `integrations/arch_toolkit/index.rs`:

1. Split `fetch_official_packages` (`:38-54`). It keeps the repo detection and `repos.conf` merging (`:39-45`) but collects the additions into a separate `Vec<String>`, then calls a new private `async fn fetch_official_packages_for(detected: Vec<String>, additions: Vec<String>) -> Result<Vec<OfficialPkg>, String>`.
2. `fetch_official_packages_for`: build `repos = detected ++ additions` and call `arch_toolkit::index::fetch_official_index_with_async(repos, arch_toolkit::index::IndexFetchOptions::new()).await`. Map `Err` to `format!("official package index refresh failed: {error}; verify pacman repositories and retry")`, the existing text. Then, if any `failure.repo` matches a `detected` name (case-insensitive), return `Err(format!("official package index refresh failed for {failure}; check pacman.conf, run `sudo pacman -Sy`, and retry"))`. Otherwise `tracing::warn!(repo = %failure.repo, "skipping repos.conf repository that pacman does not know yet: {failure}")` for each failure, and return `report.index.pkgs.into_iter().map(official_package).collect()`.
3. Update the rustdoc "Details" of both functions: caller order is kept, `repos.conf`-only failures are skipped, `pacman.conf` failures fail the refresh.

**Step 3 (P11, OPEN-1): first-wins name index.** `src/index/mod.rs:42-48`: replace `insert` with `self.name_to_idx.entry(pkg.name.to_lowercase()).or_insert(i);`. Add to the rustdoc: "Keeps the first package for duplicate names, matching pacman's repository priority." `update.rs:63-68` calls it after the merge; the merge keeps `new_pkgs` order (`update.rs:47-57`), so the first row is the highest-priority repo.

Order changes must also be applied (W11-R1-2). Today `update_in_background` (`update.rs:35-63`) compares only the **sets** of `(repo, name)` keys and applies and persists the merge only when they differ, so a refresh with the same packages keeps the cached order: 0.3.0's alphabetical cache after an upgrade, or the old order after a `pacman.conf` reorder. Change the condition to "key sets differ **or** the `(repo, name)` sequence of `new_pkgs` differs from the current vector's sequence". On an order-only change, apply the same enriched-field merge, rebuild the name index, and persist, but send **no** name-change notification (the set of names did not change). A truly unchanged refresh (same sequence) still skips the write.

**Step 4 (P3, P4, OPEN-4): full installed version and update detection.**

1. `integrations/arch_toolkit/deps.rs:141-143`: `arch_toolkit::deps::get_installed_full_version(name)`. Rustdoc: the result is `[epoch:]pkgver-pkgrel`.
2. `logic/deps.rs:130-141`: update the rustdoc of `get_installed_version` to say "full version".
3. Add `pub fn has_version_update(target: &str, installed: &str) -> bool` in `logic/deps.rs`: `!target.is_empty() && target != installed`. Exact string inequality matches today's `!=` semantics and is what OPEN-4 settles. Document that both sides are full versions.
4. Replace the three duplicated blocks (`events/install/mod.rs:508-516`, `events/preflight/keys/command_keys.rs:268-276`, `events/search/preflight_helpers.rs:238-246`) with `crate::logic::deps::get_installed_version(&item.name).is_ok_and(|installed| crate::logic::deps::has_version_update(&item.version, &installed))`. Remove the "normalize … revision suffix" comments. Keep the surrounding `upgradable_set` and empty-version branches unchanged.

**Step 5 (P5, D2): AUR messages.** In `integrations/arch_toolkit/aur.rs`:

1. Add a private `fn aur_error_message(operation: &str, error: &arch_toolkit::Error) -> String` (What/Inputs/Output/Details). The `Error::Parse(message)` arm gives `format!("{operation}: {message}")`. Every other arm keeps `format!("{operation}: {error}; check the network and retry")`.
2. Search (`:37`) uses operation `"AUR search unavailable"` and appends `"; use a longer or more specific query"` only in the `Parse` arm. Details (`:58-65`) uses `format!("AUR package details unavailable for {}", item.name)`. **Keep that exact prefix:** `app/runtime/event_loop.rs:646-647` suppresses the alert modal by matching `"AUR package details unavailable for"`.
3. Do not touch comments (`:98`) or PKGBUILD (`:122`). Wave 3 changed only search and info.

**Step 6 (P6, D3): reverse dependencies not determined.**

1. Add the `error` field to `ReverseDependencyReport` (section 4). In `integrations/arch_toolkit/deps.rs:52-63`, the `Ok` arm sets `error: None`. The `Err` arm keeps the `warn!` and returns `ReverseDependencyReport { error: Some(format!("could not determine reverse dependencies: {error}; verify that pacman works (pacman -Qi <package>) and retry")), ..Default::default() }`.
2. Summary risk (`logic/preflight/mod.rs:556-575`, `:685-688`). `resolve_reverse_deps` already returns the report. Pass `report.error.is_some()` into `calculate_risk_metrics` as a new `reverse_deps_unknown: bool` parameter (`:412-470`). For `Remove` with `true`, push `"Reverse dependencies could not be determined (+3)"` and add 3. Three is the highest dependents tier (`:449-450`), so an unknown answer is never rated lower than "many dependents". Update every caller of `calculate_risk_metrics` (`grep -rn "calculate_risk_metrics(" src`) and keep it under the complexity limit, for example by extracting the remove-risk block into a helper.
3. Worker channel: introduce `DependencyResolutionResult` (section 4). In `workers/preflight.rs:50-56` the `Remove` arm returns `DependencyResolutionResult { dependencies: report.dependencies, error: report.error }`. `Install` and `Downgrade` return `error: None`. The panic fallback that sends through `res_tx_error` sends an empty result with `error: None`; check the code around `:75-90` and keep its intent. Update `channels.rs:113,115,204`, `event_loop.rs:596-597` and `handlers/install.rs:319-325`. The handler stores `result.error` into the open preflight modal's `deps_error` (`state/modal.rs:793`), which today is never set to `Some` (`grep -rn "deps_error" src` shows only `= None` resets). The deps tab already renders `deps_error` (`ui/modals/preflight/tabs/deps.rs:289-298`).
4. Summary tab (`ui/modals/preflight/tabs/summary.rs:955-985`, `:1231-1238`). Thread `deps_error: Option<&String>` into `render_dependent_summary`/`get_dependent_summary`. When it is `Some` and `dependency_info` is empty, return `(i18n::t(app, "app.modals.preflight.summary.dependents_unknown"), yellow)` instead of the green `no_dependents`. Add the key in en-US (`"Could not determine which installed packages depend on the removal list. pacman will still refuse unsafe removals."`), de-DE and hu-HU.
4b. Summary path (W11-R1-1). On the normal path the summary worker resolves reverse dependencies itself (`logic/preflight/mod.rs:685`), `handle_summary_result` (`app/runtime/tick_handler.rs:222-235`) stores the report only in `cached_reverse_deps_report`, and `handle_deps_tab_switch` (`events/preflight/modal.rs:164-176`) copies only `report.dependencies` and returns without starting the worker. So: in `handle_summary_result`, when the modal is `Remove`, set the modal's `deps_error = report.error.clone()` alongside `cached_reverse_deps_report` (a successful report sets `None`). In `handle_deps_tab_switch`'s `Remove` cached branch, keep `deps_error` as set (do not reset it) when consuming the report. `deps_error` is cleared only when a later successful result (summary or dependency worker) replaces it, (a retry keeps the error until its result replaces it, 4c).
4c. Retry for removal (W11-R1-6). The deps error view shows `Press 'r' to retry dependency resolution` (`ui/modals/preflight/tabs/deps.rs:289`, `config/locales/en-US.yml:1002`), but `handle_r_key` (`events/preflight/keys/action_keys.rs:389-398`) retries only `Install`. Add a `Remove` arm that queues reverse analysis on the existing worker: set `app.preflight_deps_items = Some((items.clone(), PreflightAction::Remove))` **and** `app.preflight_deps_resolving = true`, exactly as `switch_preflight_tab` does (`events/preflight/modal.rs:554`); leave `deps_resolving` for the tick handler, whose `check_and_trigger_deps_resolution` (`app/runtime/tick_handler.rs:307`) `.take()`s the queue and dispatches only when `preflight_deps_resolving && !deps_resolving` (W11-R2-1). Add `&mut` references to both fields to `PreflightKeyContext` (declared in `events/preflight/keys/context.rs:48`, built in `keys/mod.rs:126`), clear `dependency_info`, and keep `deps_error` unchanged until the worker result arrives and replaces it (step 6.3), so the view never shows a false "no dependents" while the retry runs.
5. Removal confirmation (`events/preflight/keys/command_keys.rs:482-495`). When `dependency_info` is empty **and** `deps_error` is `Some`, show the toast `"Warning: reverse dependencies could not be determined; pacman will refuse the removal if other packages depend on it."` instead of "not resolved yet". Removal still proceeds, as today. In Basic mode, `pacman -R` itself refuses to break dependencies.

**Step 7 (P8): keep the saved index when empty.** `integrations/arch_toolkit/index.rs:164-167`: `save` returns `Result<bool, String>` via `arch_toolkit::index::save_to_disk_if_nonempty(&toolkit_index(index), path)`. `index/persist.rs:40-56`: drop the "attempting to save empty official index" pre-warning at `:45-47`. `Ok(false)` logs `tracing::warn!(path = %path.display(), "kept the previous official index: refresh produced no packages")`, and `Ok(true)` logs the existing `info!`. Callers (`index/update.rs:68`, `index/enrich.rs:142,314`, `index/mirrors.rs:644`, `index/persist.rs:92`) do not use a return value and stay unchanged. Check `index/persist.rs` tests for one that saves an empty index on purpose and adjust its expectation to "file unchanged".

**Step 8 (P9, OPEN-2 settled): constructors instead of literals.**

- `integrations/arch_toolkit/index.rs:182-187`: `arch_toolkit::OfficialIndex::from_packages(index.pkgs.iter().cloned().map(toolkit_package).collect())`. Drop the `rebuild_name_index()` call and update the rustdoc (`:169-178`): "name map is first-wins; only `pkgs` is used by search and persistence".
- `index.rs:219-227`: `arch_toolkit::OfficialPackage::new(package.name).with_repo(package.repo).with_arch(package.arch).with_version(package.version).with_description(package.description)`.
- `sources/details.rs:503-509`: the same builder with `item.name.clone()`, `repo`, `arch`, `item.version.clone()`, `item.description.clone()`.
- `integrations/arch_toolkit/install.rs:150-156`: `arch_toolkit::InstallOptions::new().with_needed(!reinstall).with_noconfirm(true).with_aur_only(true)`. It stays a `const fn`; compiling proves the builders are const.
- Tests `aur.rs:243-251` and `news.rs:160-168`: the builders from the wave 9 table (`AurPackage::new("paru")…`, `SecurityAdvisory::new("ASA-1")…`).
- Pacsea's own `OfficialIndex { .. }` literals (`src/index/mod.rs`, `src/lib.rs:102`, `index.rs:201,298,333`) are Pacsea's type and stay unchanged.

**Step 9 (P10): no blocking pacman calls on the executor.** `integrations/arch_toolkit/sandbox.rs:24-26`: compute `installed` and `provided` in one `tokio::task::spawn_blocking`. `:68-73`: run `analyze_srcinfo` in `spawn_blocking` (move `package_name`, `srcinfo`, `installed`, `provided`), as the PKGBUILD fallback (`:43-56`) already does for its fetch. Also move `analyze_pkgbuild` into the closure if it currently runs on the async side. A `JoinError` maps to the same degraded `SandboxInfo` the existing error arm produces, with a `warn!` naming the package.

**Step 10 (P13): PKGBUILD limiter.** `sources/pkgbuild.rs:80-110`: apply the limiter only for `Source::Official` (GitLab), because the AUR path goes through the toolkit's PKGBUILD limiter (wave 6 keeps 200 ms spacing). Use wave 6's chained reservation (WAVE_06 §6, reference case 150/350/550 ms; W11-R1-3), because Pacsea starts one task per request (`app/runtime/workers/details.rs:96`): under the lock compute `slot = max(now, last + interval)` (with `interval = 200 ms`; if `last.checked_add(interval)` overflows, use `now`), store `slot` as the new `last`, release the lock, then sleep `slot.saturating_duration_since(now)`. Do not derive the delay from `last.elapsed()`, which saturates to zero once `last` is in the future. Put the computation in a pure private `fn reserve_slot(last: Instant, now: Instant, interval: Duration) -> Instant` so it is testable with injected instants. Replace the two `.expect(..)` calls with a poisoned-lock fallback (`unwrap_or_else(PoisonError::into_inner)`) and a `saturating_sub`. Pacsea `AGENTS.md` forbids `expect()` outside tests.

**Step 11 (P14): `--` before package operands.** `logic/preflight/metadata.rs:105`: `&["-Qi", "--", name]`. `logic/preflight/batch.rs:91-92`: `vec!["-Qi", "--"]`. Search the fake runners in tests for exact argument matches (`grep -rn '"-Qi"' src tests`) and update the expected args.

**Step 12 (P12): latency probe.** Add `#[ignore = "live AUR latency probe; run manually with --ignored --nocapture"]` `async fn aur_selection_latency_probe()` to the tests of `integrations/arch_toolkit/aur.rs`. Follow the existing ignored live test in `sources/pkgbuild.rs:150`. Use a fresh `ToolkitContext::new()` and a fixed list of 60 existing AUR names (for example the first 60 results of `aur::search("python-")`, stored as a constant so both runs use the same names). The probe:

- (a) five rounds of "selection": `details` + `comments` + `pkgbuild` for one name, sequential, each round on a different name so nothing is cached;
- (b) one 60-request `details` burst, sequential as in `workers/details.rs`;
- prints p50, p95 and total for each. It asserts nothing.

Run it on Pacsea `main` (0.3.0) first, by cherry-picking only this test commit into a scratch worktree, then on the branch. Use the same network and run both within the same hour. Record both outputs in the PR file and apply OPEN-5.

**Step 13: check items C1-C9.** Run the full suite (section 8). For every changed fixture value, decide whether it is an intended arch-toolkit change from table B. If so, update the expectation and cite the wave in the test's rustdoc. If not, stop and report it as a toolkit regression against `release/0.4.0`.

**Step 14: PR file.** Create `dev/PR/PR_feat-arch-toolkit-v0.4.0-migration.md` (section 9).

**Step 15: after arch-toolkit 0.4.0 is on crates.io (section 10.2, phase C).** Delete the worktree's `.cargo/config.toml`, run `cargo update -p arch-toolkit --precise 0.4.0`, confirm that `Cargo.lock` lists `arch-toolkit 0.4.0` with `source = "registry+https://github.com/rust-lang/crates.io-index"` and a checksum, rerun the whole suite, then commit `Cargo.toml` + `Cargo.lock`.

## 7. Tests

All tests run with `--test-threads=1`. Tests that change `PATH` follow the existing pattern in `update.rs:154-200` (per-test unique temp dir, restore `PATH` in teardown). Each expected value comes from pacman, the decision table or 0.3.0 behavior, never from the new code.

| # | Test (location) | Input | Expected (reference) | Fails before? |
| --- | --- | --- | --- | --- |
| T1 | existing `update_merges_preserving_enriched_fields_and_notifies_on_name_changes` (`index/update.rs:101`) | fake `-Sl -- core` | merge as today | Yes, on the 0.4.0 patch before step 1 (wave 1 §5.2) |
| T2 | `fetch_skips_unknown_repos_conf_repository` (`integrations/arch_toolkit/index.rs` tests) | fake pacman: `-Sl -- core` → `core foo 1.0`; `-Sl -- ghost` → stderr `error: repository "ghost" was not found.`, exit 1; `fetch_official_packages_for(vec!["core"], vec!["ghost"])` | `Ok`, one row `foo` (D4; real pacman prints that stderr for unknown repos) | Yes: under 0.3.0's strict call the whole fetch fails |
| T3 | `fetch_fails_when_pacman_conf_repository_fails` | same fake, `fetch_official_packages_for(vec!["core","ghost"], vec![])` | `Err` containing `ghost` (OPEN-3) | n/a (new policy) |
| T4 | `fetch_keeps_caller_repository_order` | fake prints `extra bar 2.0` / `core foo 1.0`; detected `["extra","core"]` | rows `[bar, foo]` (D4: caller order, not alphabetical) | Yes: 0.3.0 sorted by repo name → `[foo, bar]` |
| T5b | `refresh_applies_repository_order_change` (`index/update.rs` tests, existing fake-pacman pattern) | cached index `[foo@extra, foo@zzz-first]` (enriched description set on both) persisted to a temp path; fetch returns the same keys in order `[foo@zzz-first, foo@extra]` | vector order `[zzz-first, extra]`, name lookup `foo` → `zzz-first`, enriched fields kept, reload from disk gives the new order, no name-change notification (pacman priority = config order) | Yes: today the equal key sets skip the merge |
| T5c | `refresh_with_identical_sequence_skips_write` | same keys, same order | index file mtime/content unchanged | No (regression pin) |
| T5 | `rebuild_name_index_prefers_first_repository` (`src/index/mod.rs` tests) | pkgs `[dracut@core, dracut@endeavouros]` | `name_to_idx["dracut"] == 0` (pacman uses the first configured repo) | Yes: last-wins gives 1 |
| T6 | `has_version_update_detects_pkgrel_and_epoch` (`logic/deps.rs` tests) | `("1.2-2","1.2-1")`, `("1:1.2-1","1.2-1")`, `("1.2-1","1.2-1")`, `("","1.2-1")` | `true, true, false, false` (`vercmp 1.2-2 1.2-1` = 1; `vercmp 1:1.2-1 1.2-1` = 1) | Yes: the old strip compares `1.2` with `1.2` |
| T7 | `aur_error_message_uses_server_text_for_rpc_rejection` (`aur.rs` tests) | `Error::Parse("AUR search for query 'py' was rejected by the AUR RPC: Too many package results.")`, and `Error::RateLimited { retry_after: None }` as the "other" arm | first contains `Too many package results.` and not `check the network`; second contains `check the network`. Details variant starts with `AUR package details unavailable for paru` (`event_loop.rs:647`) | Yes: today every error says "check the network" |
| T8 | `sandbox_icon_for_foreign_and_provided_deps` (`ui/modals/preflight/tabs/sandbox.rs` tests) | `DependencyDelta { is_installed: true, version_satisfied: false, installed_version: Some("1.0-1") }` (foreign `libfoo 1.0` vs `>=2.0`, D9 example) and `{ is_installed: true, version_satisfied: true, installed_version: None }` (unversioned provided dep) | `⚠` and `✓` | No: pinning test for table B, C2 |
| T9 | `reverse_analysis_failure_sets_error` (`integrations/arch_toolkit/deps.rs` tests) | fake `pacman` on `PATH` that prints `error: could not open database` and exits 1 for `-Qi` (and any `-Q*`); `resolve_reverse_dependencies(&[item "foo"])` | `report.error.is_some()`, `dependencies.is_empty()` (D3) | Yes on 0.3.0: `analyze` returned `Ok` with 0 dependents |
| T10 | `unknown_reverse_deps_add_risk` (`logic/preflight/mod.rs` tests) | `calculate_risk_metrics(.., Remove, 0, reverse_deps_unknown = true)` | reason `"Reverse dependencies could not be determined (+3)"`, score +3 | n/a (new) |
| T11 | `dependent_summary_shows_unknown_state` (`summary.rs` tests) | `get_dependent_summary(app, 0, false, Some(&err))` | the `dependents_unknown` text in yellow, not `no_dependents` | n/a (new) |
| T12 | `handle_dependency_result_stores_error` (`handlers/install.rs` tests, next to `:418`) | preflight modal open, result `{ dependencies: [], error: Some("x") }` | modal `deps_error == Some("x")` | n/a (new) |
| T12c | `pkgbuild_reservations_chain` (`sources/pkgbuild.rs` tests) | `reserve_slot` with `last = now - 50ms`, three calls at the same `now`, each feeding the previous slot | delays 150, 350, 550 ms (wave 6 reference case); an already-future `last = now + 300ms` gives `now + 500ms`; overflow fallback returns `now` | Yes: the `now + delay` formula gives 150, 200, 200 |
| T12d | `aur_pkgbuild_bypasses_pacsea_limiter` | `Source::Aur` item through the limiter gate | the Pacsea limiter state (`last`) is untouched | Yes: today every source goes through it |
| T12a | `summary_failure_reaches_modal_and_deps_tab` (`app/runtime/tick_handler.rs` tests) | removal modal open; `handle_summary_result` with a report `{ dependencies: [], error: Some("x") }`; then render summary dependents; then `handle_deps_tab_switch` to Deps | modal `deps_error == Some("x")`; summary shows `dependents_unknown`; after the first Deps switch `deps_error` is still `Some("x")` and no worker request was queued twice. Control: a successful empty report gives `deps_error == None` and `no_dependents` | Yes: today the error is dropped and the summary is green |
| T12b | `r_key_retries_removal_analysis` (`events/preflight/keys` tests) | idle removal modal (both resolving flags false) on Deps tab with `deps_error: Some("x")`; press `r`; run the real tick dispatch (`check_and_trigger_deps_resolution`) | exactly one `(items, Remove)` arrives on `deps_req_rx`; `deps_error` is still `Some("x")` before the response; then the successful worker response clears it | Yes: today `r` does nothing for Remove |
| T13 | `save_keeps_previous_index_when_empty` (`index/persist.rs` tests) | save a one-package index to a temp path, then save an empty index to the same path | file content unchanged (SON-04 / wave 5) | Yes: 0.3.0 `save_to_disk` writes `{"pkgs":[]}` |
| T14 | existing `index_conversion_round_trip_preserves_schema`, `search_cache_reuses_conversion_until_content_changes` (`index.rs:290-345`), `converts_aur_search_row` (`aur.rs:242`), `advisory_conversion_preserves_identity` (`news.rs:159`), install-option tests in `install.rs` | builders instead of literals | unchanged assertions | No (regression pins) |
| T15 | existing `version_comparison_handles_epochs`, `version_satisfies_relational_matrix` (`deps.rs:331-362`) | unchanged | unchanged (D1: all rows agree with vercmp) | No (regression pins) |
| T16 | `metadata`/`batch` preflight tests that check runner args | `-Qi -- name` | updated expected args | Yes, once the expectation changes |

The i18n check (`python3 dev/scripts/check_translation_keys.py de-DE` and `hu-HU`) must report no missing keys.

Do not run `cargo test -- --ignored` as part of the suite: `src/logic/password.rs:679-769` contains ignored sudo tests that can lock the account. Run only the P12 probe by its exact name.

## 8. Verification

Run from the Pacsea worktree with the step 0 patch active (phase B), and again without it after publication (phase C). Prefix every cargo command with `flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build`, with `CARGO_TARGET_DIR` set for this worktree.

**Baseline first:** run items 9-11 on Pacsea `main` (0.3.0) and save the output, so pre-existing advisories (for example Pacsea's own chrono) are not counted as regressions.

| # | Command | Source | Expected |
| --- | --- | --- | --- |
| 1 | `cargo fmt --all -- --check` | `lint.yml`, AGENTS | no diff |
| 2 | `cargo clippy --all-targets --all-features -- -D warnings` | `lint.yml`, AGENTS | clean; **no `#[allow(deprecated)]` in the diff** (`git diff main -- src \| grep -c "allow(deprecated)"` = 0) |
| 3 | `cargo check` | AGENTS | ok |
| 4 | `cargo build --verbose` | `rust.yml` | ok |
| 5 | `cargo test -- --test-threads=1` | `rust.yml`, AGENTS | all pass, including `tests/*.rs` integration suites |
| 6 | `cargo test complexity -- --nocapture` | PR template, `tests/other/cyclomatic_complexity.rs` | pass |
| 7 | `cargo doc --all-features --no-deps` | `doc-rust.yml` | no warnings |
| 8 | `cargo +1.91 check --all-targets --all-features` | `Cargo.toml:6` `rust-version = "1.91"`; new transitive deps (jiff) | ok |
| 9 | `./dev/scripts/security-check.sh` (fmt, clippy, `cargo audit`, `cargo deny check`, gitleaks) | `security.yml`, PR template | no advisory, license or ban result beyond the `main` baseline |
| 10 | `cargo tree -d -e normal` | wave 0 | no duplicate `lru`; `arch-toolkit v0.4.0` appears once |
| 11 | `cargo build --release` | `release.fish:576` | ok |
| 12 | `python3 dev/scripts/check_translation_keys.py de-DE` and `hu-HU` | new i18n key | no missing keys |
| 13 | `cargo test aur_selection_latency_probe -- --ignored --nocapture --test-threads=1` on `main` and branch | P12 | numbers recorded; OPEN-5 thresholds |

GUI: Pacsea is a TUI. Visual checks use the ratatui unit tests above (T8, T11). Do not open terminal windows on the desktop. Interactive checks of the removal preflight and sandbox tab, which need a real terminal, are listed as not performed unless the maintainer runs them.

Platform: Linux only. Windows-specific paths (`event_loop.rs:642` `#[cfg(not(windows))]`) are not built; name that in the report.

## 9. CHANGELOG and PR file

- **arch-toolkit `CHANGELOG.md`:** no entry from this wave. Each wave writes its own migration hints.
- **Pacsea `CHANGELOG.md`:** not edited (Pacsea `AGENTS.md`). Proposed lines for the next Pacsea release notes are in section 5A. Add one "Dependencies" line: "arch-toolkit 0.4.0 (see its CHANGELOG for fixed version comparison, dependency parsing and AUR rate limiting)."
- **PR file:** `dev/PR/PR_feat-arch-toolkit-v0.4.0-migration.md` from `.github/PULL_REQUEST_TEMPLATE.md`. `dev/PR/*` is ignored by Git in Pacsea (`.gitignore:54`), so it stays local. Contents:
  - Summary: one bullet per P item (section 2) and the C items that changed a fixture.
  - Type: `fix`, `refactor`, `chore`, `ui`.
  - How to test: section 8 commands.
  - "Migration": `fetch_official_index_for_repos_async(repos)` → `fetch_official_index_with_async(repos, IndexFetchOptions::new())` with failure policy; `get_installed_version` → `get_installed_full_version`; literals → constructors.
  - "Behavior changes": section 5A table.
  - "Verification evidence": arch-toolkit SHA tested (phase B) and crates.io 0.4.0 (phase C), the command results, and both latency-probe outputs.
  - "Not run": Windows builds and interactive TUI checks.

## 10. Cross-wave dependencies and file ownership

### 10.1 Prerequisites on the arch-toolkit side (not done by this wave)

- Waves 0-10 merged into `release/0.4.0`, each with its own gates green.
- **Version bump (maintainer decision 2026-11-30: owned by wave 0):** wave 0 sets `Cargo.toml` `version = "0.4.0"` and refreshes `Cargo.lock`, so `release/0.4.0` carries 0.4.0 from the start and the step 0 patch override resolves. Only the CHANGELOG rename `## [Unreleased]` → `## [0.4.0] - <date>` remains for the release-prep commit. `dev/scripts/release.fish` refuses to run unless `Cargo.toml` already holds the release version (`release.fish:117-119`). Preview mode (the default, `release.fish:20`) may run on the release candidate; release mode (`--release`, `:96`, `:121`) runs `perform_release`, which requires a clean `main` (`:67-70`) and the script's typed confirmation (W11-R1-4).

### 10.2 Release sequencing

1. **Phase A (development):** Pacsea branch against the `release/0.4.0` worktree (step 0). Iterate while waves land, but treat evidence from a moving tip as provisional.
2. **Phase B (gate before the tag):** once the release-prep commit is on `release/0.4.0` and arch-toolkit's own preview gates pass on that tree (`flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build fish dev/scripts/release.fish --preview 0.4.0`, or the preview syntax the wave 0 version of the script defines), reset the scratch worktree to exactly that SHA and run the full section 8 suite in Pacsea. Record the SHA. **Any later commit on `release/0.4.0` invalidates the run;** repeat phase B. If Pacsea finds a toolkit defect, fix it on `release/0.4.0` in a separate fix branch, never in Pacsea with a workaround, and repeat phase B.
3. **Release (approval gate R, W11-R1-4/5):** stop and ask the maintainer for explicit approval naming the refs and every external effect: merge `release/0.4.0` (at the phase B SHA) into arch-toolkit `main` and push `main`; then `flock /mnt/SSD_NVME_4TB/Development/Build/t3-heavy-rust.lock t3-build fish dev/scripts/release.fish --release 0.4.0` on clean `main`, which creates the signed tag `v0.4.0`, pushes it, creates the GitHub release, and runs `cargo publish`. Before running it, check `git diff <phaseB-sha> main` is empty. After it, confirm publication (`cargo search arch-toolkit --limit 1` or `cargo info arch-toolkit@0.4.0` shows 0.4.0) before phase C. No manual workflow dispatch or rerun is part of this approval; any is a separate request.
4. **Phase C (Pacsea on crates.io):** step 15 and the full suite again, locally, then the final commits and the prepared PR description (`dev/PR/…`). **Approval gate P:** stop and ask the maintainer for explicit approval to push `feat/arch-toolkit-v0.4.0-migration` to the Pacsea remote and open the PR, unless that exact approval is already given in the active session. Approval to implement the migration or to publish arch-toolkit does not cover it. Pushing triggers Pacsea's automatic push/PR workflows (`rust.yml`, `lint.yml`, `security.yml`); no manual dispatch or rerun is included. The PR can only be pushed after publication, because without the local patch `=0.4.0` does not resolve. The live probe (OPEN-5) keeps its own approval.
5. A Pacsea release that ships the migration is a separate maintainer step.

### 10.3 File ownership

Pacsea files edited by this wave: `Cargo.toml`, `Cargo.lock`, `config/locales/{en-US,de-DE,hu-HU}.yml`, and under `src/`: `integrations/arch_toolkit/{index,deps,aur,install,news,sandbox}.rs`, `index/{mod,persist,update}.rs`, `logic/deps.rs`, `logic/preflight/{mod,metadata,batch}.rs`, `events/install/mod.rs`, `events/preflight/keys/command_keys.rs`, `events/search/preflight_helpers.rs`, `sources/{details,pkgbuild}.rs`, `state/modal.rs`, `app/runtime/{channels,event_loop,tick_handler}.rs`, `app/runtime/workers/preflight.rs`, `app/runtime/handlers/install.rs`, `events/preflight/modal.rs`, `events/preflight/keys/{action_keys,context,mod}.rs` (retry arm and context field), `ui/modals/preflight/tabs/{summary,sandbox}.rs`, plus tests touching `ReverseDependencyReport` or the preflight channel. Other open Pacsea branches (for example `feat/aur-scan-integrated`, `feat/config-editor-ux` in T3 worktrees) may touch preflight files; rebase onto `main` right before phase C.

Needs from the waves: wave 1 (`--`), wave 2 (`get_installed_full_version`, D9 deltas), wave 3 (`fetch_official_index_with_async`, `IndexFetchOptions`, `IndexFetchReport`, `from_packages`, D2, D3), wave 5 (`save_to_disk_if_nonempty`, runner deadlines), wave 9 (constructors, `const fn` `InstallOptions` builders). Waves 4, 6, 7, 8, 10 are check-only (table B).

## 11. Risks and rollback

| Risk | Mitigation |
| --- | --- |
| A wave renamed or reshaped an API Pacsea uses | Step 0.5 lists the real clippy errors; section 4 table is checked against `release/0.4.0`; differences go into the PR file. |
| Path-source `Cargo.lock` or `.cargo/config.toml` gets committed | `/.cargo/config.toml` is in the shared exclude file resolved by `git rev-parse --git-path info/exclude`; step 15 regenerates the lock; acceptance checks the lock source. |
| Partial index refresh drops a configured repo | OPEN-3 default: `pacman.conf` failures still fail the refresh (T3). |
| Changing the channel payload misses a receiver | Compiler-enforced (type change); T12. |
| Latency regression from the rate-limiter fix | P12 measurement with thresholds (OPEN-5); wave 6 can tune before the tag. |
| First-wins changes which package a user lands on for duplicates | Matches pacman; T5; release-note line. |
| Pacsea evidence taken on a moving `release/0.4.0` | Phase B pins the SHA; any later commit reruns it. |
| `cargo audit` fails because of Pacsea's own chrono | Baseline on `main`; only new findings block. Follow-up below. |

Rollback: before phase C nothing is pushed. Pacsea `main` keeps `=0.3.0`, so drop the branch. After arch-toolkit publication, a defect found in Pacsea is fixed in arch-toolkit `0.4.1` (crates.io cannot unpublish; yank only a release that is broken for every user), and Pacsea stays on `=0.3.0` until then. After the Pacsea PR merges, revert its merge commit; this restores `=0.3.0` and the old lock.

## 12. Acceptance criteria

- [ ] `Cargo.toml` pins `arch-toolkit = { version = "=0.4.0", … }` with unchanged features. The committed `Cargo.lock` has a crates.io source and checksum for `arch-toolkit 0.4.0`, and no `.cargo/config.toml` is tracked.
- [ ] Clippy `-D warnings` is clean, and the diff adds no `#[allow(deprecated)]`. The two deprecated calls (`index.rs:46`, `deps.rs:142`) are replaced.
- [ ] T1-T16 (including T5b/T5c, T12a-T12d) pass. The tests marked "fails before" were seen failing (on 0.3.0 or on the 0.4.0 patch before the fix), with output recorded in the PR file.
- [ ] The AUR search rejection message contains the server text, and the details message keeps the `AUR package details unavailable for` prefix.
- [ ] A failed reverse analysis shows the yellow "could not determine" summary, a deps-tab error and +3 risk; it is never shown as "no dependents".
- [ ] A refresh with an unknown `repos.conf` repo succeeds with a warning, and a failing `pacman.conf` repo keeps the old index.
- [ ] Pkgrel-only updates are detected in all three call sites through one helper.
- [ ] An empty index never overwrites the saved file.
- [ ] A refresh that only changes repository order is applied and persisted; an identical refresh writes nothing.
- [ ] Official PKGBUILD requests are spaced by chained 200 ms reservations; AUR requests bypass the Pacsea limiter.
- [ ] A summary-computed reverse-dependency failure reaches the modal (`deps_error`), and `r` retries removal analysis.
- [ ] No push, merge, tag, publish or PR happened without the maintainer approval gates R and P (section 10.2); no workflow was dispatched or rerun.
- [ ] Table B items C1-C9 are each ticked with the test name or observation.
- [ ] Section 8 items 1-12 pass in phase B (SHA recorded) and phase C. Item 13 is recorded, or its omission is stated.
- [ ] The phase B SHA's tree equals the tree tagged `v0.4.0`.
- [ ] The PR file exists and matches the final branch state.

## 13. Branch

Pacsea: `feat/arch-toolkit-v0.4.0-migration`, following Pacsea's earlier `feat/arch-toolkit-v0.3.0-migration`, from Pacsea `main`. The wave-naming convention `wave11/pacsea-migration` applies to arch-toolkit branches; this wave has none.

## Discovered while planning

1. **No wave owns the arch-toolkit 0.4.0 version bump.** No plan in this directory changes `Cargo.toml` `version` to `0.4.0` or dates the CHANGELOG section (`grep -n 'version = "0.4.0"' WAVE_*.md` finds nothing). `release.fish:117-119` refuses to run otherwise, and Cargo's `[patch]` ignores a path crate whose version does not match `=0.4.0`. Section 10.1 lists the step; the release coordinator must assign it.
2. **Pacsea's preflight `deps_error` is never set.** `grep -rn "deps_error" src` shows only `= None` resets (`action_keys.rs:311,393`) and readers. Its error rendering (`tabs/deps.rs:289-298`) is therefore unreachable for install as well as removal. Step 6 makes it reachable for removal only; forward-resolution errors remain swallowed (`integrations/arch_toolkit/deps.rs:30-36`). This is a non-goal here and a Pacsea follow-up.
3. **`expect()` in non-test Pacsea code** at `sources/pkgbuild.rs:82-84,88-90` violates Pacsea `AGENTS.md` ("never use `unwrap()` or `expect()` outside tests"). Clippy does not catch it: only `unwrap_used` is denied, not `expect_used`. Step 10 removes these two; other occurrences are not surveyed.
4. **Follow-ups for Pacsea (not in this wave):** replace Pacsea's own `chrono` (RUSTSEC-2026-0543, `Cargo.toml:63`; `deny.toml:11` has `ignore = []`); move the synchronous dependency retry (`action_keys.rs:393-394`) off the UI thread; optional rate-limit hint (wave 6).
