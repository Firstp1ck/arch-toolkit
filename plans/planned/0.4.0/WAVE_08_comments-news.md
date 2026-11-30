# Wave 8: AUR comments and news extraction

Base: `main` at `0f3a06f` (v0.3.0 code plus a docs-only commit on top of the audited `1880a32`; `src/` is identical). Line numbers below were re-read at `0f3a06f`.

## 1. Goal

`ArchClient::aur().comments(pkg)` marks a regular AUR comment as pinned when a pinned comment links to it (`…#comment-555`), when its id is a prefix of a pinned comment's id (`comment-123` inside `comment-1234`), or when the words "latest comments" appear in a pinned comment's text. Pacsea shows pinned comments in their own group at the top regardless of age (`pacsea/src/sources/news/aur.rs:48`), so such a regular comment sticks to the top of the comments view. The same function also looks up each comment's content with a fresh full-document selector, which is quadratic in the number of comments. Separately, the news article extractor searches the whole remaining input for `-->` on every unterminated `<!--`, which costs about 2 s of CPU on a hostile 512 KiB page. After this wave, pinned status comes from the page structure (which section heading a comment header sits under), content is collected in one pass, and the article scanner stops searching once it knows no `-->` remains. Output for well-formed pages stays byte-identical.

## 2. Scope

| ID | Sev | One line |
| --- | --- | --- |
| SOL-V-02 | medium | `determine_pinned_status` (`src/aur/comments.rs:378-397`) compares the first raw-text position of the comment id with the first position of "latest comments" in a lowercased copy (`:223`); replace with section tracking over the parsed document. |
| SOL-19 | low | `extract_comment_from_header` (`src/aur/comments.rs:320-329`) compiles `div#comment-{id}-content` and scans the whole document once per header; collect content divs by id in one pass. |
| SOL-V-03 | low | `skip_html_comment` (`src/news/article.rs:262-266`) is called from `scan_article_html` (`:228-249`) for every `<!--`; after the first failed `-->` search, skip the search for the rest of the input. |

**Non-goals**

- Date parsing and formatting in `aur/comments.rs` (`convert_utc_to_local_date`, `get_timezone_abbreviation`, `parse_date_to_timestamp`, `:460-616`) and all of `news/date.rs`: wave 10 (chrono replacement) owns them. This wave does not touch those functions or the `chrono` imports.
- The request path of `comments()` (`:61-166`): wave 6 owns the retry wrapper and `perform_comments_request`; wave 7 (step 9) owns releasing the permit before `parse_comments_html` (the SOL-19 permit sub-claim). Neither is done here.
- Rewriting `html_to_formatted_text` / `format_text_node` (`:633-750`), including the repeated `String::replace` per link. The verifier did not measure it and it is small at realistic comment sizes; changing it risks the content format Pacsea renders.
- `attribute_value` in `news/article.rs` (SOL-02, wave 1).
- Fetching more than the first comments page, or any change to the `AurComment` type.

## 3. Decisions applied

- **D6:** ships in the single 0.4.0 release; no deprecations in this wave.
- **Ground rule 4 (fix in place):** the `comments()` rustdoc already promises "Handles pinned comments (appear before 'Latest Comments' heading)" (`:50`). Structural detection restores that promise, so it is an in-place fix with no new API. SOL-19 and SOL-V-03 are internal performance fixes.
- **Ground rule 3:** each fix gets a test and a CHANGELOG "Fixed" line.
- No other decision (D1-D5, D7-D9) applies.

**OPEN-1: page with a "Pinned Comments" heading but no "Latest Comments" heading.** Today every comment is then `pinned = false` (`latest_comments_pos` is `None`, `:388-390`). Structurally, the comments under the pinned heading are pinned. **Default: keep today's result** (require both headings before anything is pinned), because this wave restores the documented "before Latest Comments" rule and should not change results for page shapes nobody has observed. Pin it with a regression test (7.1, `pinned_heading_without_latest_heading_pins_nothing`) so a later change is deliberate.

**OPEN-2: exact aurweb markup.** No live request was made while planning. The design relies only on what the current code already relies on: comment headers are `h4.comment-header` with `id="comment-<n>"`, content is `div#comment-<n>-content` (class `article-content`), and section titles are `h2`/`h3`/`h4` elements whose text contains "Pinned Comments" / "Latest Comments" (today's code finds them the same way, `:203-218`). **Default:** match section titles by trimmed, ASCII-case-insensitive `contains`, ignore headings that are comment headers or sit inside a content div. If the implementer can capture a real aurweb package page with pinned comments, add it as a fixture under `tests/fixtures/` (strip personal data: replace usernames and comment text) and assert it in 7.1; otherwise the synthetic fixtures are sufficient.

## 4. Public API changes

None. All new items are private to `src/aur/comments.rs` and `src/news/article.rs`. `AurComment` (`src/types/package.rs:200-223`) and the signatures of `comments`, `extract_article_text` and `fetch_article_text` are unchanged.

## 5. Behavior changes without compiler signal

Seen by Pacsea through `client.aur().comments()` (`pacsea/src/sources/news/fetch.rs:185`, rendered in `sources/news/aur.rs:41-60`) and `extract_article_text` (`sources/news/fetch.rs:288`).

1. **Regular comments no longer flagged pinned** when a pinned comment links to them, when their id is a prefix of a pinned id, when the text "latest comments" (any case) appears earlier in the page outside the section heading, or when non-ASCII text before the heading shifts byte offsets in the lowercased copy. Pacsea: those comments move from the pinned group to the regular, date-filtered list. CHANGELOG: see 9.
2. **Pinned comments no longer lost** when a pinned comment's text contains "latest comments" or a markdown heading with that text (`<h3>Latest Comments</h3>` inside `div.article-content`); later pinned comments were reported regular. Same CHANGELOG line.
3. **Comment headers without an `id`** were pinned when they were among the first ten headers (`index < 10`, `:392-396`), wherever they sat. They are now pinned only when they sit in the pinned section. aurweb headers always carry an id, so Pacsea should not see this; mention it in the same CHANGELOG line.
4. **Content lookup for unusual ids:** an id that is not a valid CSS identifier made `Selector::parse` fail, so content came back empty. The map lookup now finds the div. Not observable on aurweb (numeric ids). No separate CHANGELOG line.
5. **SOL-19 / SOL-V-03:** CPU time only; output identical. CHANGELOG "Fixed" lines for the performance bounds (9).

Unchanged and pinned by tests: no "Pinned Comments" heading → nothing pinned; duplicate comment ids keep the first occurrence (its section and its first content div); sort order (pinned group first, each by timestamp descending, `:411-447`); the empty-comment skip (`:332-335`).

## 6. Implementation steps

Do the steps in order; run `cargo test --features aur aur::comments -- --test-threads=1` (or `--features news news::article`) after each.

### Step 1: failing-first and golden tests

Add the tests from section 7 first. Capture the golden values in 7.1 (`realistic_page_exact_output`) and 7.2 from the unchanged code before editing. The SOL-V-02 tests must fail on the unchanged code; record the failure output in the PR file.

### Step 2: one-pass page index (`src/aur/comments.rs`)

Add, above `parse_comments_html`:

```rust
/// What: Section of the comments page a comment header belongs to.
/// Inputs: none (value type).
/// Output: used to decide `AurComment::pinned`.
/// Details:
/// - `Unsectioned` covers headers before any recognized section heading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommentSection {
    Unsectioned,
    Pinned,
    Latest,
}

/// What: Everything `parse_comments_html` needs from one document walk.
/// Inputs: built by `index_comment_page`.
/// Output: headers in document order with their section, content divs by id,
///   and which section headings exist.
/// Details:
/// - `contents` keeps the first div for a duplicated id (matches the old
///   `select(..).next()` behavior).
struct CommentPageIndex<'a> {
    headers: Vec<(ElementRef<'a>, CommentSection)>,
    contents: HashMap<&'a str, ElementRef<'a>>,
    has_pinned_heading: bool,
    has_latest_heading: bool,
}
```

Add `fn index_comment_page<'a>(document: &'a Html, selectors: &CommentSelectors) -> CommentPageIndex<'a>`:

- One real tree traversal: `document.tree.root().descendants().filter_map(ElementRef::wrap)`, keeping elements that match `walk = Selector::parse("h2, h3, h4, div[id]")` (W08-R1-1). Do **not** use `Html::select`: in scraper 0.25 it iterates `tree.nodes()` (`scraper-0.25.0/src/html/mod.rs:98`), which is node insertion order (`ego-tree-0.10.0/src/iter.rs:126`), and HTML table repair can insert a node before an existing sibling, so insertion order differs from document order. `descendants()` is preorder of the parsed tree, so section state is a simple running variable.
- For each element, in this order:
  1. `div` whose `id` starts with `comment-` and ends with `-content` → `contents.entry(id).or_insert(element)`; continue.
  2. `selectors.header.matches(&element)` (`h4.comment-header`) → push `(element, current_section)`; continue. A comment header is never treated as a section heading.
  3. `h2`/`h3`/`h4` that is **not** inside a content div → classify its trimmed text with `section_heading_kind(&text) -> Option<CommentSection>`: ASCII-lowercase, `contains("pinned comments")` → `Pinned`, `contains("latest comments")` → `Latest`. On a match, set `current_section` and the matching `has_*_heading` flag.
- "Inside a content div": `element.ancestors().filter_map(ElementRef::wrap).any(|a| selectors.content.matches(&a))` with `content = Selector::parse("div.article-content")`. Only headings pay this O(depth) check.
- Keep the function under complexity 25 by putting the heading branch in `fn heading_section(element: ElementRef, selectors: &CommentSelectors) -> Option<CommentSection>`.

Group the compiled selectors in a private `struct CommentSelectors { header, date, walk, content }` built by `fn compile_comment_selectors(pkgname: &str) -> Result<CommentSelectors>`, keeping today's `ArchToolkitError::Parse("failed to parse AUR comments for package '{pkgname}' … selector: …")` messages. The old `heading_selector` ("h3, h2, h4") is replaced by `walk`.

`use std::collections::HashMap;` at the top; keep the existing `HashSet` dedup.

### Step 3: rewrite `parse_comments_html` on top of the index

- Remove the `has_pinned_section` scan (`:209-212`), the lowercased copy and `latest_comments_pos` (`:214-216`), and the per-header context construction.
- Iterate `index.headers`; dedup by header id exactly as today (`:228-237`; `HashSet::insert` on the id, headers without id are never deduped).
- `pinned = index.has_pinned_heading && index.has_latest_heading && section == CommentSection::Pinned` (OPEN-1 default).
- Content: `comment_id.filter(|id| id.starts_with("comment-")).and_then(|id| index.contents.get(format!("{id}-content").as_str()))`, then `html_to_formatted_text(div)` or `String::new()`. This keeps the `strip_prefix("comment-")` requirement from `:323`.
- Then `separate_and_sort_comments(comments)` unchanged.

### Step 4: shrink `CommentExtractionContext` and `extract_comment_from_header`

- `CommentExtractionContext` (`:20-34`) keeps `date_selector` and `pkgname`; drop `document`, `html_text`, `has_pinned_section`, `latest_comments_pos`.
- `extract_comment_from_header(header, comment_id, content: Option<ElementRef>, pinned: bool, context)` replaces the `index` parameter and the selector lookup (`:320-329`). Author, date, URL, empty-skip and `stable_id` logic stay byte-identical.
- Delete `determine_pinned_status` (`:366-397`).
- Update rustdoc (What/Inputs/Output/Details) on every changed or new private item, and the `parse_comments_html` comment block (`:192-195`) to describe section tracking. Update the `comments()` rustdoc bullet at `:50` to "Marks comments under the 'Pinned Comments' heading, before 'Latest Comments', as pinned". No public signature changes.

### Step 5: SOL-V-03 (`src/news/article.rs`)

Replace `skip_html_comment(input) -> Option<&str>` with:

```rust
/// What: Result of checking for an HTML comment at the current `<`.
/// Details:
/// - `Unterminated` means no `-->` exists anywhere after this opener, so
///   none can exist after any later opener either.
enum CommentToken<'a> {
    NotComment,
    Complete(&'a str),
    Unterminated,
}

fn scan_html_comment(input: &str, terminator_absent: bool) -> CommentToken<'_>
```

- Not starting with `<!--` → `NotComment`.
- `terminator_absent` → `Unterminated` without searching.
- Otherwise `find("-->")` → `Complete(rest)` or `Unterminated`.

In `scan_article_html` keep a local `let mut comment_terminator_absent = false;`. On `Complete(rest)` continue with `rest`; on `Unterminated` set the flag and fall through to `find_tag_end` exactly as the `None` path does today; on `NotComment` fall through. Why it is sound: each later suffix is a sub-slice of the earlier one, so a failed search proves the later ones fail too. Keep the existing rustdoc wording "Unterminated tags are treated as literal text" and add one Details line on the flag.

### Step 6: final pass

`cargo fmt --all`, clippy with the repo lint set (pedantic/nursery deny; watch `needless_pass_by_value` on `ElementRef`, `option_if_let_else`, `too_many_lines`), and the CHANGELOG/PR file (section 9).

## 7. Tests

All tests are pure (no network, no `PATH`, no temp files). Place them in the existing `#[cfg(test)] mod tests` of each file. Assertions compare whole values (`assert_eq!` on `(id, pinned, content)` tuples), not substrings. Do not assert `AurComment::date` (local-time formatted, depends on `TZ`, owned by wave 10); assert `date_timestamp` (UTC) where needed.

Helper for 7.1: `fn summary(c: &[AurComment]) -> Vec<(Option<&str>, bool, &str)>` returning id, pinned, content in result order.

### 7.1 SOL-V-02 (`src/aur/comments.rs`)

Expected results come from the page structure (which section a header sits under), the rule the rustdoc already states.

| Test | Input | Expected | Today |
| --- | --- | --- | --- |
| `pinned_comment_linking_to_regular_comment_does_not_pin_it` | Port `fable_pinned_comment_linking_to_regular_comment` from `repro/sol/verify-sol-tests.diff` (pinned 900 links to `#comment-555`; 555 under Latest) | `comment-900` pinned `true`, `comment-555` pinned `false` with content `"regular"`; 900's content string captured from the unchanged code in step 1 (formatting is not changed by this wave) | fails (555 pinned) |
| `regular_id_prefix_of_pinned_id_is_not_pinned` | Port `solv_pinned_detection_uses_id_prefix_match` (pinned 1234, regular 123) | 1234 `true`, 123 `false` | fails |
| `latest_comments_text_in_pinned_content_keeps_later_pins` | Pinned section with two comments; the first's content is `<p>see the latest comments below</p>`; then Latest heading, one regular | both pinned `true`, regular `false` | fails (2nd pinned → false) |
| `markdown_heading_in_comment_is_not_a_section_heading` | As above, but the first pinned content contains `<h3>Latest Comments</h3>` inside `div.article-content` | same as above | fails |
| `reparented_latest_heading_is_respected` (W08-R1-1) | `<h3>Pinned Comments</h3><table><tr><td><h4 class="comment-header" id="comment-1">u commented on <a class="date" href="#comment-1">2025-05-15 03:55 (UTC)</a></h4><div class="article-content" id="comment-1-content"><p>one</p></div></td></tr><h3>Latest Comments</h3></table>`. HTML table repair moves the Latest heading before the table (html5lib parse: heading order Pinned, Latest, comment-1). | `comment-1.pinned == false`, content `one` | fails with an `Html::select`-based walk; passes with `descendants()` |
| `non_ascii_before_heading_does_not_shift_boundary` | Pinned content with 64 × `İ` (U+0130: 2 bytes, lowercases to 3 bytes `i̇`), then Latest heading directly followed by the regular header | regular `false` | fails (offset shift ≥ distance to the id) |
| `no_pinned_heading_pins_nothing` | Only a Latest heading, three comments | all `false` | passes (regression) |
| `pinned_heading_without_latest_heading_pins_nothing` | Pinned heading and two comments, no Latest heading | all `false` | passes (pins OPEN-1) |
| `pinned_comment_repeated_in_latest_section_is_kept_once` | Comment 7 under Pinned and again under Latest (second copy with different content div text, placed after the first) | one entry for `comment-7`, `pinned = true`, content from the first div | passes (regression) |
| `header_without_id_follows_its_section` | Pinned heading, Latest heading, then a header without `id` with a valid date and author | that comment `pinned = false` | fails (index < 10 rule); documents 5.3 |
| `realistic_page_exact_output` | Two pinned and three regular comments, each with `<strong>`, `<code>`, a relative `<a href="/packages/foo">` and a fragment date link, dates in AUR's `YYYY-MM-DD HH:MM (UTC)` form | Full `summary` list in sorted order plus `date_timestamp` and `date_url` of each, captured from the unchanged code in step 1 (previous-release output), checked by hand against the formatting rules in the `html_to_formatted_text` rustdoc (`**x**`, `` `x` ``, `[t](u)`) | passes (golden) |

If OPEN-2 yields a real page, add `real_aurweb_page_pinned_split` asserting the pinned/regular split the page shows in a browser.

### 7.2 SOL-19 (`src/aur/comments.rs`)

- `many_comments_each_get_their_own_content`: generated page (repro `page(count)` with `count = 500`, content `<p>c{index}</p>` so each is distinct). Assert 500 results, each `comment-{i}` has content `c{i}`, and all are `pinned = false` (in `page()` both headings come first, so every header sits under Latest). Passes before and after; it pins content matching under the new map.
- No wall-clock assertion (verifier planner note). Port `sol19_comment_parse_scaling` as `#[ignore]` with its `eprintln!` timings and run it once before and once after in `--release` (`cargo test --release --features aur -- --ignored sol19 --nocapture --test-threads=1`). Record both tables in the PR file. Before-reference from the verifier (run3, release): n=2000 136 ms, 4000 505 ms, 8000 1.93 s, 16000 7.57 s. Expected after: roughly linear (doubling n ≈ doubles time).

### 7.3 SOL-V-03 (`src/news/article.rs`)

- `unterminated_comment_openers_produce_no_text`: `extract_article_text(&"<!--x>".repeat(1000), "https://archlinux.org/news/example/")` → `Ok(String::new())`. Reference: each `<!--x>` has no `-->`, so it is scanned as a tag `!--x`, which `parse_tag` ignores (`:684`), and there is no text between tags. Passes before and after.
- `complete_comment_then_unterminated_opener_golden`: `"<p>a<!-- one -->b</p><!-- open <b>tail</b><!-- again <i>end</i>"`; expected string captured from the unchanged code in step 1. Pins that the flag does not change output after a terminated comment and that later openers still fall through to tag scanning.
- `scan_html_comment_unit_cases` (pure helper): `("<p>", false)` → `NotComment`; `("<!--x-->y", false)` → `Complete("y")`; `("<!--x", false)` → `Unterminated`; `("<!--x-->y", true)` → `Unterminated` (documents the precondition that the flag is set only after a failed search over a superset).
- Port `solv_unterminated_comment_openers_timing` as `#[ignore]` measurement, run in `--release` before and after; before-reference (run3): 120 kB 124 ms, 240 kB 486 ms, 480 kB 1.95 s. Expected after: a few ms, linear.
- Existing `extracts_supported_article_content_safely`, `rejects_unsafe_link_schemes`, `rejects_oversized_article_html` and the wave 1 SOL-02 tests must keep passing unchanged.

## 8. Verification

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo check
cargo check --no-default-features --features aur
cargo check --no-default-features --features news
cargo test -- --test-threads=1
cargo test --no-default-features --features aur -- --test-threads=1
cargo test --no-default-features --features news -- --test-threads=1
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo semver-checks check-release        # installed by wave 0; expect no changes
cargo test --release --all-features -- --ignored --nocapture --test-threads=1 sol19 solv_unterminated   # measurements for the PR file
```

Run cargo through `t3-build` per host policy, one heavy Rust job at a time. Expected: all green, semver-checks reports no API change, the ignored measurements show linear growth. No dependency changes, so no MSRV re-check is needed beyond `cargo check` on the pinned 1.91 toolchain if CI uses it.

Complexity (W08-R1-2): run `t3-build bash dev/scripts/complexity_selftest.sh` and `t3-build bash dev/scripts/complexity_report.sh --threshold 25 src/aur/comments.rs src/news/article.rs`; it reports both cyclomatic and data-flow complexity per function. Record both values in the PR file for every new or changed function, including `index_comment_page`, `section_heading_kind`, the content-map and header extraction helpers, `parse_comments_html` and `scan_article_html`; each must be < 25 on both metrics and under 150 lines. Clippy's `cognitive_complexity` is a separate, additional check, not a substitute.

## 9. CHANGELOG and PR file

Under the 0.4.0 section of `CHANGELOG.md` (`## [Unreleased]` until the release is cut, per wave 0):

### Fixed

- `aur().comments()` now decides pinned status from the page's section headings. A regular comment is no longer marked pinned when a pinned comment links to it, when its id is a prefix of a pinned comment's id, or when "latest comments" appears in comment text; pinned comments whose text mentions "latest comments" stay pinned. Comment headers without an id are pinned only when they sit under "Pinned Comments".
- `aur().comments()` collects comment bodies in one pass over the page instead of one full-document search per comment (was quadratic in the number of comments).
- `news::extract_article_text` no longer rescans the rest of the input for `-->` at every unterminated `<!--`; worst-case input within the 512 KiB limit took about 2 s of CPU.

No Added, Changed, Deprecated or Security entries; no migration hints (no API change).

PR file: create `dev/PR/PR_wave08-comments-news.md` from `.github/PULL_REQUEST_TEMPLATE.md`. Type: bug fix. Summary: the three findings in user terms. How to test: section 8 commands. Notes for reviewers: OPEN-1/OPEN-2 resolutions, the failing-first output of the 7.1 tests on the unchanged code, and the before/after measurement tables from 7.2 and 7.3. Breaking changes: none. Keep it in sync with the branch per `AGENTS.md`.

## 10. Cross-wave dependencies and file ownership

Files edited: `src/aur/comments.rs` (only `CommentExtractionContext`, `parse_comments_html`, `extract_comment_from_header`, `determine_pinned_status`, the new private items, the `comments()` rustdoc bullet, and tests), `src/news/article.rs` (only `scan_article_html`, `skip_html_comment` → `scan_html_comment`, and tests), `CHANGELOG.md`, `dev/PR/PR_wave08-comments-news.md`.

Overlaps and order:

- **Wave 1** edits `src/news/article.rs` (`attribute_value`, SOL-02, `:728-760`) and adds SOL-02 tests there. Different functions, same file and test module. Order: wave 1 merges into `release/0.4.0` first; wave 8 branches from (or rebases onto) that state. Not concurrent writers on `news/article.rs` (WAVE_01 section 10 says the same).
- **Wave 7** (step 9) adds `drop(permit);` before `parse_comments_html` in `comments()`. The parser's signature does not change in this wave, so either order with wave 8 is safe; keep the `drop(permit)` before the parse call when integrating, and do not run both as concurrent writers on the file.
- **Wave 6** edits `src/aur/comments.rs` in the request path (`perform_comments_request` `:131-166`, the retry call at `:93-99` → `retry_archlinux_with_policy`) and adds wiremock tests in the same test module. Disjoint functions. Either order works; do not run as concurrent writers on the file. Recommended: wave 6 before wave 8 (wave 6 is the larger change), wave 8 rebases.
- **Wave 10** (chrono replacement, not yet planned) rewrites `convert_utc_to_local_date`, `get_timezone_abbreviation`, `parse_date_to_timestamp` in `aur/comments.rs` and `news/date.rs`. Order: wave 8 before wave 10, so wave 10's golden tests run against the final parsing code. Wave 10 should reuse `realistic_page_exact_output` (7.1) as one of its AUR comment timestamp sources; this wave deliberately avoids asserting the local-time `date` string so wave 10 owns that golden.
- **Wave 11** (Pacsea): no code change needed; the pinned group in `sources/news/aur.rs:48` simply stops receiving misclassified regular comments. Mention the behavior change (5.1) in the Pacsea release notes if desired.

Provides: none to other waves beyond the fixture above. Needs: wave 0's green clippy gate and `cargo semver-checks`.

## 11. Risks and rollback

| Risk | Mitigation |
| --- | --- |
| aurweb section titles are not `h2`/`h3`/`h4`, or text differs, so nothing is pinned | Same element and text assumptions as today's `has_pinned_section` scan (`:203-212`); `realistic_page_exact_output` and optional real fixture (OPEN-2). Failure mode is "nothing pinned", not wrong content. |
| Heading inside a comment wrongly switches sections | Headings inside `div.article-content` are ignored (7.1 markdown-heading test). |
| Traversal order differs from document order | `Html::select` uses insertion order, which differs after parser repair (W08-R1-1); the walk uses `root().descendants()` (tree preorder) instead. Pinned by `reparented_latest_heading_is_respected`. |
| Content map changes which div is used for duplicated ids | 0.3.0's `select(..).next()` returns the first match in **insertion** order. For normal pages (no reparenting) this equals tree order, so `or_insert` during the preorder walk keeps the same div; test `pinned_comment_repeated_in_latest_section_is_kept_once`. Duplicated content ids inside repaired table markup are not a supported shape. |
| Article flag skips a real `-->` | Proof in step 5 (sub-slice argument) plus golden test 7.3. |

Rollback: revert the wave's merge commit on `release/0.4.0`; no data, config or API depends on it.

## 12. Acceptance criteria

- [ ] The five "fails today" tests in 7.1 were shown failing on the unchanged code (output in the PR file) and pass after the change.
- [ ] `realistic_page_exact_output`, the 7.2 content test and the 7.3 golden tests pass with values captured before the change.
- [ ] `determine_pinned_status`, the lowercased HTML copy and the per-header `Selector::parse` are gone; one document walk builds headers and content map (`grep -n "to_lowercase\|div#comment-" src/aur/comments.rs` returns nothing).
- [ ] `scan_article_html` performs at most one failing `-->` search per call.
- [ ] Release measurements in the PR file show roughly linear growth for both ignored tests.
- [ ] No change to date functions, the request path, `AurComment` or any public signature; `cargo semver-checks check-release` clean.
- [ ] All section 8 commands pass; new private items have What/Inputs/Output/Details rustdoc; the PR file records cyclomatic and data-flow values < 25 for every new or changed function (complexity report, 0 violations).
- [ ] CHANGELOG entries and `dev/PR/PR_wave08-comments-news.md` present.

## 13. Branch

`wave08/comments-news`, branched from `release/0.4.0` after waves 1 and 6 are merged into it; merged back into `release/0.4.0`.

## Discovered while planning

- `has_pinned_section` (`src/aur/comments.rs:209-212`) matched "Pinned Comments" case-sensitively while the boundary search was case-insensitive. Folded into this wave's section matching (both case-insensitive); no separate finding.
