# Wave 10: replace `chrono` with `jiff` (D8)

Planned against `main` at `0f3a06f` (docs-only commit on top of the audited `1880a32`; no `src/` difference). Line numbers below are from that tree. Waves 0, 1 and 8 land before this wave and move some lines; re-locate by function name.

## 1. Goal

`chrono` is flagged unmaintained (RUSTSEC-2026-0543, no patched version), so every consumer that enables `aur` or `news` inherits an audit warning, and wave 0 only allow-lists it temporarily. arch-toolkit uses chrono in two private places: `news::normalize_feed_date` (RSS/Atom feed and advisory dates to `YYYY-MM-DD`) and the AUR comment date handling (`convert_utc_to_local_date`, `get_timezone_abbreviation`, `parse_date_to_timestamp`). This wave replaces chrono with `jiff 1.0.3` and keeps every observed output byte-identical for real-world data: the same `YYYY-MM-DD` feed dates, the same local comment strings such as `2025-05-15 05:55 (UTC+2)`, and the same UTC timestamps. Golden tables captured from the current chrono code before the switch are the contract. Afterwards chrono is gone from `Cargo.lock`, and the audit allow-list holds only the `pin-utils` entry.

## 2. Scope

| ID | Change |
| --- | --- |
| D8 (SON-05 follow-up) | Replace `chrono` in `src/news/date.rs` and `src/aur/comments.rs` with `jiff`, with output parity proven by golden tests. |
| D8 (SON-05 follow-up) | `Cargo.toml`: `dep:chrono` → `dep:jiff` in the `aur` and `news` features, and the dependency line. `Cargo.lock`: chrono, `iana-time-zone` and their only-chrono transitive crates disappear. |
| D8 (SON-05 follow-up) | `.cargo/audit.toml` (created by wave 0): remove the `RUSTSEC-2026-0543` entry and its comment. |
| — | `examples/aur_example.rs:207,215` use `chrono::DateTime::from_timestamp` through the optional dependency; port them to `jiff::Timestamp` or the example stops compiling. |

**Non-goals**

- Real time zone abbreviations (`CEST` instead of `UTC+2`) in `AurComment::date`. The rustdoc promises them, but chrono never produced them (see 5.2 and "Discovered while planning"). Changing the string is a visible change for Pacsea's comment view and needs its own decision.
- Fixing the wrong rustdoc claim that `parse_date_to_timestamp` accepts `...Z` (chrono's `%z` rejects `Z`; parity keeps it rejected).
- Any change to comment structure parsing (wave 8), the request path (waves 6 and 7), or the SOL-01 fallback guard (wave 1). This wave moves the fallback into its own function verbatim.
- Replacing chrono in Pacsea. Pacsea depends on `chrono = "0.4.44"` directly (`pacsea/Cargo.toml:63`) for its own code; see section 10.
- Public API changes. No public type or signature mentions chrono.

## 3. Decisions applied

- **D8:** replace chrono in 0.4.0. Applied as written. After this wave only `RUSTSEC-2026-0441` (`pin-utils`) remains in `.cargo/audit.toml`.
- **D6:** ships in the single 0.4.0 release; no deprecations in this wave.
- **Ground rule 3:** no compiler signal for consumers, so the CHANGELOG states the dependency swap and the (empty) set of output changes for real data.

### Crate choice: `jiff`

Checked on this host on 2026-11-30 (scratch probe `/mnt/SSD_NVME_4TB/Development/Scratch/atk-plan-wave10/`):

| Criterion | `jiff` 1.0.3 | `time` 0.3.55 |
| --- | --- | --- |
| Maintenance | 1.0.0 released 2026-11-15 with an "indefinite commitment to 1.x.y"; 1.0.1-1.0.3 bug-fix releases through 2026-11-24 (CHANGELOG). Recommended replacement in the RUSTSEC-2026-0543 text. No RustSec advisory in the local advisory DB. | Maintained; also named in the advisory. |
| MSRV | `rust-version = 1.85`. Compiled with `cargo +1.91 build` on the probe. | 1.88. |
| License | `Unlicense OR MIT` (compatible with our MIT). | MIT OR Apache-2.0. |
| Dependencies on Linux | `jiff-core` only (default features; `jiff-tzdb*`/`windows-link` are target-gated and appear in the lock but are not compiled on Linux). | `deranged`, `powerfmt`, `num-conv`, `time-core`. |
| Local time zone | `TimeZone::try_system()` reads `TZ` (IANA name, path, POSIX string) then `/etc/localtime`, with no libc calls, so it is thread-safe. Probe: identical local output to chrono's `Local` for 17 `TZ` settings. | `UtcOffset::current_local_offset()` needs `local-offset` and returns an error in multithreaded Unix processes (Pacsea runs Tokio). Comment times would silently become UTC, so **rejected**. |
| RFC 2822 / RFC 3339 | `fmt::rfc2822::parse`, `fmt::temporal::Pieces`, `strptime` on `civil::Date`/`DateTime`/`Timestamp`. More lenient than chrono at the edges, so small guards are needed (step 2). | `well_known::Rfc2822/Rfc3339`, but no usable local zone. |
| Size cost | Stripped release micro-binary running all three functions: chrono variant +150 KB over an empty binary, jiff variant +490 KB (−30 KB with non-default features, not worth the Windows regression). Pacsea keeps its own chrono, so it pays about +0.34 MB. | n/a |

Hand-rolling date arithmetic is rejected (review criterion 9). The guards in step 2 only check *syntax*. jiff does all calendar validation, offset and time zone math.

### OPEN items

- **OPEN-1: `jiff = "1.0.3"` vs `"0.2.39"`.** 1.0 is 15 days old and has had three patch releases, but 1.x is the line that gets future fixes and has a stability promise. The parity probe passed on 1.0.3, and the unguarded version also ran on 0.2.39. **Default: `1.0.3`.** The choice is internal and can be swapped later without an API change.
- **OPEN-3 — ANSWERED 2026-11-30 by the maintainer: "accept the narrowing".** Wave 10 may start; sections 5.3, 7 and 9 apply as written for the "accept" answer (boundary rows move to `out_of_range_dates_changed`, CHANGELOG "Changed" line included). Original question (W10-R1-3): narrower date range. jiff's civil range is years −9999..=9999 and its `Timestamp` range ends at `9999-12-30T22:00:00Z`; chrono accepts about ±262000 years. The ported code therefore changes public results for these inputs (all captured from chrono in commit 1, probe evidence in the review):
  - `normalize_feed_date` with a 5+ digit year (`21 Aug 99999 00:00:00 +0000`: chrono `+99999-08-21`, jiff string fallback);
  - comment timestamps at or after jiff's `Timestamp` end through the numeric-offset branch (`9999-12-31T23:59:00+0000`: chrono `Some(253402300740)`, jiff `None`) and 5-digit years (`+10000-01-01 00:00 (UTC)`: chrono `Some(253402300800)`, jiff `None`);
  - local display of comment dates whose UTC instant is past jiff's `Timestamp` end, in any zone (`9999-12-30 23:59 (UTC)` with `TZ=EST5`: chrono `9999-12-30 18:59 (UTC-5)`, jiff the original string), and east-of-UTC rollovers into year 10000;
  - RFC 2822 feed dates whose instant is past the `Timestamp` end although the civil year is 9999 (`31 Dec 9999 00:00:00 +0000`: chrono `9999-12-31`, jiff string fallback `31 Dec 9999`), because jiff's RFC 2822 parser builds a zoned datetime (W10-R2-2);
  - the **lower** `Timestamp` bound (`-377705023201`, `jiff-1.0.3/src/timestamp.rs:852-862`): numeric-offset timestamps (`-9999-01-02T01:59:58+0000`: chrono `Some(-377705023202)`, jiff `None`) and local display (`-9999-01-02 01:59 (UTC)` with `TZ=EST5`: chrono `-9999-01-01 20:59 (UTC-5)`, jiff the original string), and civil years below −9999 on every path.
  The full set is: any instant outside jiff's `Timestamp` range `-377705023201..=253402207200` on a path that goes through `Timestamp` or `Zoned` (RFC 2822 feed parsing, numeric-offset comment timestamps, local display), and any civil year outside −9999..=9999 on every path. Nothing else may differ.
  The required behavior until the maintainer decides is **preservation** (D8 authorizes the dependency swap, the wave scope requires identical output, and AGENTS.md protects observable behavior). Preserving it with jiff would need hand-written calendar arithmetic for out-of-range instants, which the review criteria reject (criterion 9). **Recommendation:** accept the narrowing as a documented "Changed" entry, because no AUR comment or feed can carry a date after 9999-12-30; the alternative is to keep chrono (dropping D8 for 0.4.0). Wave 10 must not start until this is answered; sections 5.3, 7 and 9 are written for the recommended answer and list exactly what changes if preservation is chosen instead (then: keep chrono, skip wave 10).
- **OPEN-2: lock churn.** Adding jiff must not refresh unrelated crates. **Default:** let `cargo check` add jiff and prune chrono. If cargo resolves something other than jiff 1.0.3 / jiff-core 1.0.2, use `cargo update -p jiff --precise 1.0.3` and do not run a broad `cargo update`.

## 4. Public API changes

None. `normalize_feed_date(&str) -> String` keeps its signature, and its behavior for every input except the OPEN-3 range exceptions (5.3): civil years outside −9999..=9999, and on the RFC 2822 path instants outside jiff's `Timestamp` range, which includes `31 Dec 9999` at offsets ≥ −0200 (W10-R2-2). `AurComment` is unchanged. New items are private. `cargo semver-checks check-release` must report no change.

## 5. Behavior changes without compiler signal

### 5.1 Outputs that stay identical (the contract)

The probe ran the current chrono code and the jiff code below side by side on 121 feed-date inputs and 54 AUR date inputs, under 18 `TZ` settings: unset, `UTC`, `""`, `Europe/Berlin`, `:Europe/Berlin`, `America/New_York`, `Asia/Kolkata`, `Australia/Adelaide`, `America/St_Johns`, `Asia/Kathmandu`, `Pacific/Chatham`, `CET`, `EST`, `EST5EDT`, `Etc/GMT-2`, `ROK`, `<+0330>-3:30` and `Invalid/Zone`. The result was **0 differences** for every input whose year is in 0001-9998. The covered cases include real Arch news `pubDate`, advisory `updated` with microseconds and AUR `YYYY-MM-DD HH:MM (UTC)` comment dates, DST transitions, half- and quarter-hour offsets, obsolete RFC 2822 zones, comments, weekday mismatches, malformed offsets and the SOL-01 non-ASCII inputs. Local results were also checked against GNU `date` (for example `TZ=America/St_Johns date -d '2025-05-15 03:55 UTC'` → `01:25 -0230`).

### 5.2 Facts the implementer must preserve (found while probing)

- chrono's `%Z` on `DateTime<Local>` prints the numeric offset, so the "abbreviation" branch of `get_timezone_abbreviation` (`comments.rs:503-513`) **never fires**. Across all 18 settings the first branch was never taken. Current labels come only from the `TZ` variable rule (`TZ=CET` → `CET`, `TZ=EST` → `EST`, `TZ=ROK` → `ROK`, `TZ=UTC` → `UTC`) or the offset rule (`UTC`, `UTC+2`, `UTC-3:30`, `UTC+5:45`). The port drops the dead branch and keeps the other two exactly. **Do not use jiff's real abbreviation**: that would change `UTC+2` to `CEST`.
- With an invalid `TZ` (for example `Invalid/Zone`), chrono falls back to `/etc/localtime`, but jiff's `TimeZone::system()` falls back to UTC. The port uses `try_system()`, then `/etc/localtime` through `TimeZone::tzif`, then UTC (step 3). The probe confirmed this restores parity.
- `parse_date_to_timestamp`'s `%z` branch accepts `+HHMM`, `+HH:MM` and whitespace before the sign, but rejects `Z`, hours ≥ 24 and offset seconds. jiff's `%z` rejects the colon form, and jiff's `%:z` accepts `+24:00` and `+02:00:00`, so the port normalizes the offset text first (step 3).
- Comment timestamps use `civil::DateTime::duration_since(1970-01-01T00:00)`, not `Timestamp`, because jiff's `Timestamp` range ends before `9999-12-31 23:59 UTC`.

### 5.3 Out-of-range differences (only if OPEN-3 is answered "accept")

These are the complete affected paths, each pinned by a chrono-first boundary golden (7.1, 7.2) whose expected value is the **chrono** output; under the "accept" answer those rows move to `out_of_range_dates_changed` with both values recorded, and nothing else may differ:

| Path | Input | chrono (0.3.0) | jiff |
| --- | --- | --- | --- |
| `normalize_feed_date`, RFC 2822/3339/partial | 5+ digit year, e.g. `21 Aug 99999 00:00:00 +0000` | `+99999-08-21` | `21 Aug 99999` (string fallback) |
| `parse_date_to_timestamp`, numeric offset | `9999-12-31T23:59:00+0000` | `Some(253402300740)` | `None` |
| `parse_date_to_timestamp`, any branch | `+10000-01-01 00:00 (UTC)` | `Some(253402300800)` | `None` |
| `convert_utc_to_local_date` | instant after `9999-12-30T22:00:00Z`, e.g. `9999-12-30 23:59 (UTC)` with `TZ=EST5` | `9999-12-30 18:59 (UTC-5)` | original string |
| `convert_utc_to_local_date` | `9999-12-31 23:59 (UTC)` in a zone east of UTC | `+10000-01-01 00:59 (UTC+1)` | original string |
| `normalize_feed_date`, RFC 2822 | civil year 9999, instant past `9999-12-30T22:00:00Z`, e.g. `31 Dec 9999 00:00:00 +0000` | `9999-12-31` | `31 Dec 9999` (string fallback) |
| `parse_date_to_timestamp`, numeric offset | instant before `-377705023201`, e.g. `-9999-01-02T01:59:58+0000` | `Some(-377705023202)` | `None` |
| `convert_utc_to_local_date` | instant before the lower bound, e.g. `-9999-01-02 01:59 (UTC)` with `TZ=EST5` | `-9999-01-01 20:59 (UTC-5)` | original string |
| every path | civil year below −9999, e.g. `-10000-01-01 00:00 (UTC)` | chrono value (captured) | `None` / original string |

Adjacent rows that must still **agree** (kept in the parity tables, not in `out_of_range_dates_changed`): `-9999-01-02T01:59:59+0000` → `Some(-377705023201)`, `-9999-01-02 02:00 (UTC)` with `TZ=EST5`, `30 Dec 9999 21:59:59 +0000` → `9999-12-30`, and `9999-12-30 21:59 (UTC)` with `TZ=EST5`.

Who sees it: nobody with real data. CHANGELOG: one "Changed" line (section 9), only under the "accept" answer.

### 5.4 Consumers that depend on these formats (Pacsea)

Pacsea relies on, and this wave preserves:
- `ArchNewsItem.date` / advisory `date` as `YYYY-MM-DD` for lexicographic sorting and cutoff filtering (`src/app/runtime/workers/news.rs:91`, `src/sources/feeds/mod.rs:435-436`, `src/state/app_state/methods.rs:274-275`) and in a test (`src/integrations/arch_toolkit/news.rs:145`).
- `AurComment.date`: first whitespace token as the feed date (`src/sources/feeds/helpers.rs:520-525`), fallback comment id (`helpers.rs:604-608`), shown verbatim (`src/ui/details/comments.rs:412`, `src/sources/news/aur.rs:100-102`).
- `AurComment.date_timestamp` for the 7-day window (`src/sources/news/aur.rs:51`).

## 6. Implementation steps

Branch from `release/0.4.0` **after waves 0, 1 and 8 are merged** (section 10).

### Step 1: capture golden tests on the unchanged chrono code (commit 1)

Add the tests from section 7 with expected values produced by the **current** code, then commit with chrono still in place, so they pass against the previous behavior. To capture the values:

1. Build the corpora. Start from the probe's `feed.txt` (121 lines) and `aur.txt` (54 lines) in `/mnt/SSD_NVME_4TB/Development/Scratch/atk-plan-wave10/` if they still exist. Otherwise rebuild them from the categories in 7.1/7.2; the scratch dir is disposable. Add the input strings from the repository's own fixtures (`grep -rhoE '<(pubDate|updated|published)>[^<]*<' src tests`) and the wave 8 `realistic_page_exact_output` page.
2. Write the expected column by running the current functions. For feed dates, a temporary `#[test] #[ignore]` that prints `normalize_feed_date` for each input is enough. For comment dates, use the child-process runner from 7.2, which sets `TZ` per child. Paste the printed values into the tables. Do not hand-edit them.
3. Spot-check five local rows with GNU `date` (`TZ=<zone> date -d '<utc> UTC' '+%F %R %z'`) and five feed rows by eye. Note the spot checks in the PR file.

### Step 2: `src/news/date.rs`

Replace the four chrono calls (`:32-48`, `:89-93`) with jiff, keeping the order of attempts:

```rust
use jiff::civil::{Date, DateTime};

pub fn normalize_feed_date(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(date) = parse_rfc2822_date(trimmed) { return date; }
    if let Some(date) = parse_rfc3339_date(trimmed) { return date; }
    if let Ok(dt) = DateTime::strptime("%Y-%m-%dT%H:%M:%S", trimmed) { return format_ymd(dt.date()); }
    if Date::strptime("%Y-%m-%d", trimmed).is_ok() { return trimmed.to_string(); }
    if let Some(date) = parse_partial_rfc2822(trimmed) { return date; }
    strip_time_and_zone(trimmed)
}
```

- `strip_time_and_zone(trimmed: &str) -> String`: the existing manual fallback (`:55-71`), moved verbatim **including wave 1's `t.get(n - 8..)` guard and its comment**.
- **Whitespace compatibility (W10-R1-1).** chrono consumes Unicode whitespace (`str::trim_start`, `chrono-0.4.42/src/format/parse.rs:326-327`); jiff's `strptime` and RFC 2822 parser consume only ASCII whitespace. Add `fn ascii_whitespace(s: &str) -> Cow<'_, str>` that maps every `char::is_whitespace` character to a single ASCII space one-for-one (no collapsing, no trimming), borrowing when there is none. Every jiff parse call in `news/date.rs` and `aur/comments.rs` receives `ascii_whitespace(input)`; every **fallback** path (string stripping, returning the trimmed original) keeps using the original input, so raw-string outputs are unchanged. The strict RFC 3339 guard is unchanged (it accepts no whitespace except the date/time separator, which it checks on the original bytes). The goldens decide: any row whose chrono output differs from the normalized jiff output blocks the switch.
- **Position-aware exception: signed years (W10-R2-1).** chrono trims before a numeric field but, after a `%Y` sign, scans digits immediately (`chrono-0.4.42/src/format/parse.rs:366-374`); jiff skips ASCII whitespace after the sign (`jiff-1.0.3/src/fmt/strtime/parse.rs:747-750,873-875`). So mapping alone would turn rejected inputs such as `+\u{00a0}2025-05-15T03:55:12` into accepted ones. Add `fn signed_year_has_gap(s: &str) -> bool`: after `trim_start()`, the first char is `+` or `-` and the next char is `char::is_whitespace` (ASCII included). Every `strptime` attempt whose format starts with `%Y` (the naive, date-only and partial forms in `news/date.rs`, and every `%Y`-leading format in `aur/comments.rs`) is skipped when it is true, so the input takes the same fallback chrono gives (original string / `None`). RFC 2822 has no signed year and is unaffected; the RFC 3339 guard already rejects a sign. Rejected inputs stay rejected; expected values are never rewritten to jiff's.
- `parse_partial_rfc2822`: same loop, `DateTime::strptime(fmt, w)` / `Date::strptime(fmt, w)` with the same two formats. jiff's `%d`, `%b` and whitespace rules matched chrono on every probe row.
- `format_ymd(d: Date) -> String`: `format!("{y:04}-{m:02}-{d:02}")` for years 0..=9999, otherwise `format!("{y:+05}-…")`. This reproduces chrono's `%Y` (`-0001`, `0654`). jiff's `strftime("%Y")` prints `-001`, so do not use it.
- `parse_rfc2822_date(s) -> Option<String>`: accept only what chrono 0.4.42's `parse_from_rfc2822` accepts, then let jiff parse and validate:
  1. `strip_rfc2822_comments(s) -> Option<&str>`: cut at the first `(`. Require the rest to be balanced comments (nesting, `\` escapes) separated by whitespace, else `None`. Return the head, trimmed at the end. Why: jiff rejects several trailing comments, and chrono rejects an unbalanced one.
  2. Return `None` when the text before the first `,` ends in whitespace (chrono requires `Thu,` with no space).
  3. `rfc2822_tail_ok(body)`: the last whitespace token is the zone, the one before it the time. Time must be `HH:MM` or `HH:MM:SS` (chrono rejects `12 : 34`; jiff accepts it). Zone must be `[+-]HHMM` with `HH ≤ 23` and the first minute digit ≤ 5. Otherwise it must be one of `GMT UT Z EDT EST CDT CST MDT MST PDT PST` (case-insensitive) or a single ASCII letter other than `j`/`J`. Why: jiff also accepts `CEST`, `UTC` and `+2400`, which chrono rejects.
  4. `jiff::fmt::rfc2822::parse(body)` → `format_ymd(zdt.date())`. The date is the written date in the written offset, as before.
- `parse_rfc3339_date(s) -> Option<String>`: syntax guard plus jiff validation:
  1. `rfc3339_head_ok(bytes)`: `DDDD-DD-DD`, separator `T`/`t`/space, `DD:DD:DD` (19 bytes).
  2. Optional `.` followed by at least one digit. Keep at most 9 digits, because chrono accepts any count and jiff rejects more than 9.
  3. Offset `Z`/`z`, or `[+-]HH:MM` with `HH ≤ 23`. U+2212 `−` is accepted and rewritten to `-` (chrono accepts it). Nothing may follow.
  4. Rebuild `YYYY-MM-DDTHH:MM:SS[.f]OFFSET` and parse it with `jiff::fmt::temporal::Pieces::parse`. On success return `format_ymd(pieces.date())`. Why: `Pieces` alone also accepts `14:00Z`, `+0100`, `+01`, `20251207T140000Z`, `+002025-…` and `,5`, all of which chrono rejects.
- Keep each helper well under cognitive complexity 25. The probe versions were 10-25 lines each. Give every new private function What/Inputs/Output/Details rustdoc, with one `Details` line saying it mirrors chrono 0.4.42 acceptance and that the golden tests pin it.
- Update the `normalize_feed_date` rustdoc `Details`: add "Inputs are accepted exactly as in 0.3.0; years outside 0000-9999 fall back to string stripping."

### Step 3: `src/aur/comments.rs`

- Replace the import at `:11` with `use jiff::{civil, tz::TimeZone, Timestamp};`.
- Add a private `struct LocalZone { zone: TimeZone, tz_env: Option<String> }` with `fn from_environment() -> Self`. The zone comes from `TimeZone::try_system()`, else `std::fs::read("/etc/localtime")` + `TimeZone::tzif("Local", &bytes)`, else `TimeZone::UTC`; `tz_env` is `std::env::var("TZ").ok()`. Build it **once per page** in `parse_comments_html` and add `local_zone: &'a LocalZone` to `CommentExtractionContext`, the struct as wave 8 leaves it. Why once: the old code read `TZ` and the zone per comment. Reading once per parse is cheaper and gives the same result within a call. jiff caches the system zone for 5 minutes anyway (`tz/system/mod.rs:69`).
- `convert_utc_to_local_date(utc_date_str, local: &LocalZone) -> String` (`:462-488`): same `rfind('(')` split. Parse with `civil::DateTime::strptime("%Y-%m-%d %H:%M", part)`, take `dt.to_zoned_datetime(TimeZone::UTC)`, then `.timestamp().to_zoned_datetime(local.zone.clone())`. Output `format!("{} {:02}:{:02} ({})", format_ymd(z.date()), z.hour(), z.minute(), timezone_label(z.offset().seconds(), local.tz_env.as_deref()))`. On any `Err`, return the trimmed original string, as before. Share `format_ymd` with `news/date.rs` through a `pub(crate)` helper module, e.g. `src/date_format.rs` gated `#[cfg(any(feature = "aur", feature = "news"))]`.
- Replace `get_timezone_abbreviation(&DateTime<Local>)` (`:502-546`) with `timezone_label(offset_seconds: i32, tz_env: Option<&str>) -> String`. Drop the dead `%Z` branch (5.2). Keep the `TZ` rule (`rsplit('/')`, 3-6 chars, uppercase or `-`, alphabetic prefix ≥ 3) and the offset arithmetic (`/ 3600`, `abs() % 3600 / 60`, `UTC{hours:+}` / `UTC{hours:+}:{minutes:02}`) unchanged. Fix its rustdoc to say what it really returns.
- `parse_date_to_timestamp` (`:560-616`): same order of attempts. The four naive `strptime` formats use `utc_seconds(dt) = dt.duration_since(EPOCH).as_secs()` with `const EPOCH: civil::DateTime = civil::date(1970, 1, 1).at(0, 0, 0, 0);`. The `%z` attempt becomes `parse_numeric_offset_timestamp(s)`: split at the last `+`, `-` or U+2212 `−` (chrono accepts U+2212 for `%z`, `chrono-0.4.42/src/format/parse.rs:478-486`; W10-R1-2), rewrite U+2212 to `-`, and require the offset text to be two hour digits (`HH ≤ 23`), then a separator of zero or more characters each `:` or `char::is_whitespace` (chrono's `%z` colon-or-whitespace rule, `chrono-0.4.42/src/format/parse.rs:479-486`, `src/format/scan.rs:183-185,255-256`; W10-R2-1), then exactly two minute digits (first ≤ 5) and nothing after them. This keeps `+02\u{00a0}00`, `+02 00` and `+02 : 00` accepted and still rejects missing minutes, invalid minutes, offset seconds and `Z`. Rebuild the offset as `±HHMM`, trim the whitespace before the sign, then `Timestamp::strptime("%Y-%m-%dT%H:%M:%S%z", candidate)?.as_second()`. Date-only uses `civil::Date::strptime` + `.to_datetime(civil::Time::midnight())`. The Unix-seconds branch is unchanged.
- Update the rustdoc of `convert_utc_to_local_date` (it promises "local timezone abbreviation"; say "`TZ` short name or `UTC±H[:MM]` offset") and of `parse_date_to_timestamp` (drop the `Z` claim). These are private items, so the edit is rustdoc only, not `.md`.

### Step 4: `Cargo.toml`, lock, audit, example

- `Cargo.toml:24`: `aur = [..., "dep:jiff", ...]` in place of `"dep:chrono"`. `:28`: `news = ["dep:reqwest", "dep:tokio", "dep:jiff"]`.
- `Cargo.toml:47-48`: `# Date handling (aur comment dates, news feed dates)` / `jiff = { version = "1.0.3", optional = true }`.
- `cargo check` to update `Cargo.lock` (OPEN-2). Confirm `grep -c 'name = "chrono"' Cargo.lock` is `0`.
- `.cargo/audit.toml`: delete the two comment lines and `"RUSTSEC-2026-0543",`.
- `examples/aur_example.rs:207-219`: `jiff::Timestamp::from_second(submitted).map_or_else(|_| "unknown".to_string(), |ts| ts.strftime("%Y-%m-%d").to_string())`, and the same for `modified`. Same UTC date as before for every real AUR timestamp.
- No chrono dependency or code use: `rg -n 'chrono::|dep:chrono|^chrono' src tests examples Cargo.toml` returns nothing, `grep -c 'name = "chrono"' Cargo.lock` is `0`, and `cargo tree -i chrono --all-features -e all` finds nothing. Descriptive names (`feed_dates_match_chrono_golden`), rustdoc mentions of chrono 0.4.42 and words like "chronological" are fine.

### Step 5: final pass

Run section 8. Write the PR file (section 9).

## 7. Tests

All tests are hermetic: no network, no fixed temp paths, no change to the parent process environment (edition 2024 makes `set_var` `unsafe`; use child processes). Run with `--test-threads=1`. Expected values come from chrono 0.4.42 (the 0.3.0 behavior) captured in step 1, cross-checked with GNU `date`, never from the new code.

### 7.1 Feed dates: `tests/news_date_golden.rs` (new, `#[cfg(feature = "news")] mod tests`)

- `feed_dates_match_chrono_golden`: `const FEED_DATE_GOLDEN: &[(&str, &str)]` with about 120 rows. Loop over all rows, collect every mismatch, then `assert!(mismatches.is_empty(), "{mismatches:#?}")`, so one run shows all differences. Rows by category:
  - Real: `Mon, 04 Aug 2025 09:00:00 +0000`, `Thu, 21 Aug 2025 12:34:56 +0000`, `2025-05-18T23:32:35.759771+00:00`, `2026-06-20T08:30:00Z`, plus every fixture date found in step 1.
  - RFC 2822 accepted: `-0000`, `GMT`, `UT`, `EST`, `est`, `PDT`, `Z`, `A`, no weekday, no seconds, 2- and 3-digit years (`25`, `125`, `49`, `50`, `049`), `0654`, `-0500` late evening, `+2359`, `:60`, tab before zone, `(UTC)`, `(UTC)` without space, nested comments, escaped `\)`, two comments.
  - RFC 2822 rejected (expected = fallback string): `CEST`, `UTC`, `J`, `+2400`, `+0060`, `+00`, `+9900`, `24:00:00`, wrong weekday, `Thu ,`, `12 : 34 : 56`, `1:34:56`, `12:34:5`, `August`, unbalanced `(oops`, `()x`, trailing text, `31 Feb`.
  - RFC 3339 accepted: `Z`/`z`/`t`/space separator, `-05:00`, `+23:59`, `-00:00`, `:60`, 12 fraction digits, U+2212 minus, trailing space (trimmed).
  - RFC 3339 rejected: `14:00Z`, `+0100`, `+01`, `+24:00`, `24:00:00`, `14:60:00`, `.Z`, `,5Z`, `2025-02-29`, month 13, `[Europe/Paris]` annotations, basic format, `+002025`.
  - Naive, date-only and partial forms, including `2025-12-07T14:00:00.5`, `2025-1-7`, `02025-12-07`, `2025-12-07x`, `Thu, 21 aug 2025`, `0000-01-01`, `-0001-01-01T00:00:00`.
  - Fallback and **SOL-01** (wave 1): `someday 12:34:56 +0100`, `not a date`, `""`, `é1234567`, `21 août 2025 à 12h`, `Lun, 21 août 2025 12:34:56 +0000`.
  - Boundary rows (OPEN-3) are captured from chrono in commit 1 like every other row: `9999-12-31` forms, `31 Dec 9999 00:00:00 +0000` and the agreeing `30 Dec 9999 21:59:59 +0000` (W10-R2-2), 5-digit years, `+99999`, `-10000-01-01`. Under the "accept" answer they move into `out_of_range_dates_changed`, which asserts both the recorded chrono value (as a comment-free constant from commit 1) and the jiff value; their expected values are never edited to match jiff inside the parity table.
  - Unicode whitespace (W10-R1-1): `Thu,\u{00a0}21 Aug 2025 12:34:56 +0000` (chrono `2025-08-21`), the same with U+2003 and U+202F; signed-year whitespace (W10-R2-1): `+\u{00a0}2025-05-15T03:55:12` (chrono: original input), the same with U+2003, U+202F, an ASCII space, and `-\u{00a0}0001-01-01`; and a public `parse_arch_news_rss` item whose `pubDate` contains `&#160;`.
- `feed_parsers_keep_dates` (regression through the public parsers): `parse_arch_news_rss` on a two-item RSS (`+0000` pubDates) and `parse_advisories_atom` on an entry with `2025-05-18T23:32:35.759771+00:00`. Assert the exact `date` fields. Wave 1's `sol01_rss_parser_survives_non_ascii_pubdate` and `fable_atom_parser_survives_boundary_splitting_updated` stay where wave 1 put them and must still pass.

### 7.2 AUR comment dates (`src/aur/comments.rs` test module)

- `comment_timestamps_match_chrono_golden`: `&[(&str, Option<i64>)]`, about 54 rows: `(UTC)`/`(CEST)`/`()` suffixes, seconds, 1-digit month/hour, double and no space, `T` before `(`, `24:00`, leap day 2024/2025, naive with space and with `T`, `Z` (None), `+0200`, `+02:00`, `-0530`, `−0200` and `−02:00` (U+2212, chrono `Some`; W10-R1-2), ` +0200`, `  +0200`, `+02`, `+02:0`, `+2:00`, `+0260`, `+2400`, `+02:00:00`, `.5+0200`, date-only, `2025-5-1`, unix seconds at both bounds (`946684800` → None, `946684801` → Some), `-5`, `é (UTC)`, `(UTC)`, empty, `2025-05-15\u{00a0}03:55 (UTC)` (chrono `Some(1747281300)`) and the same with U+2003 and U+202F (W10-R1-1), `0000-01-01 00:00 (UTC)`, `9999-12-31 23:59 (UTC)` (`Some(253402300740)`), `10000-01-01 00:00 (UTC)`, lower-bound rows `-9999-01-02T01:59:58+0000` (chrono `Some(-377705023202)`, OPEN-3 row) and `-9999-01-02T01:59:59+0000` (`Some(-377705023201)`, must agree) (W10-R2-2); whitespace-position rows (W10-R2-1): `+\u{00a0}2025-05-15 03:55 (UTC)` (chrono `None`), the same with U+2003, U+202F and an ASCII space, `-\u{00a0}0001-01-01 00:00 (UTC)` (chrono `None`), `2025-05-15T03:55:12+02\u{00a0}00` (chrono `Some(1747274112)`), the same with U+2003, ASCII space, `+02 : 00` and `+02::00` (chrono values captured), and the still-rejected `+02`, `+02:6`, `+02:60`, `+02:00:00`, `Z`. Spot reference: `date -u -d '2025-05-15 03:55' +%s` = `1747281300`.
- `timezone_label_matches_previous_rules`: pure table over `(offset_seconds, tz_env)`: `(0, None)` → `UTC`, `(7200, Some("Europe/Berlin"))` → `UTC+2`, `(-9000, None)` → `UTC-2:30`, `(20700, None)` → `UTC+5:45`, `(3600, Some("CET"))` → `CET`, `(-18000, Some("EST5EDT"))` → `UTC-5`, `(7200, Some("Etc/GMT-2"))` → `UTC+2`, `(32400, Some("ROK"))` → `ROK`, `(0, Some(""))` → `UTC`.
- `local_dates_match_golden_across_time_zones` (child process): the parent runs `std::env::current_exe()` once per zone with `env("TZ", zone)` (never with `TZ` removed, because the unset result depends on the host), `ATK_DATE_CHILD=1` and args `["aur::comments::tests::local_date_child", "--exact", "--ignored", "--nocapture", "--test-threads=1"]`. The `#[ignore]` child test returns immediately unless `ATK_DATE_CHILD` is set. Otherwise it prints `input\toutput` for each AUR input through `LocalZone::from_environment()` + `convert_utc_to_local_date`; on the chrono tree in step 1, call the old one-argument function. The parent compares against `&[(zone, input, expected)]`. Zones: hermetic POSIX strings that need no tzdb (`UTC0`, `<+0330>-3:30`, `EST5EDT,M3.2.0,M11.1.0`, `CET-1CEST,M3.5.0,M10.5.0/3`, `<+0545>-5:45`, `<-0230>2:30`), plus `""` and `UTC`. Inputs: the `(UTC)` rows from 7.2, including `-9999-01-02 01:59 (UTC)` (OPEN-3 row) and `-9999-01-02 02:00 (UTC)` (must agree), `+\u{00a0}2025-05-15 03:55 (UTC)` (chrono: original string), `2025-05-15\u{00a0}03:55 (UTC)` (chrono under `EST5`-style zones gives the converted local time, not the original), including DST edges `2025-03-30 00:59/01:00` and `2025-10-26 00:59/01:00`, year end `2025-12-31 23:30`, and `2025-01-01 00:00`. A second pass for tzdb names (`CET`, `EST`, `ROK`, `Europe/Berlin`, `America/St_Johns`, `Asia/Kathmandu`, `Pacific/Chatham`) runs only when `/usr/share/zoneinfo/<name>` exists, and otherwise prints a skip line. Arch and the GitHub Ubuntu runners have tzdata.
- `invalid_tz_falls_back_to_localtime_fixture` (W10-R1-4, deterministic): `LocalZone::from_environment()` delegates to a private seam `fn resolve_zone(system: Result<TimeZone, jiff::Error>, read_localtime: impl FnOnce() -> io::Result<Vec<u8>>) -> TimeZone`. The test passes a forced `Err` for the system zone and the TZif bytes of a committed non-UTC fixture (`tests/fixtures/tz/Asia_Kolkata.tzif`, copied from `/usr/share/zoneinfo/Asia/Kolkata`, tzdata is public domain) and asserts that `2025-05-15 03:55 (UTC)` converts to `2025-05-15 09:25 (UTC+5:30)` (independent: `TZ=Asia/Kolkata date -d '2025-05-15 03:55 UTC'`). It fails when the localtime fallback is removed. A second case passes an unreadable-file `Err` and asserts the UTC result.
- `invalid_tz_matches_system_zone` (optional host check, child process): the output with `TZ=Invalid/Zone` equals the output with `TZ=:/etc/localtime` when `/etc/localtime` exists. On a UTC host this cannot detect a missing fallback; the fixture test above is the gate.
- `nbsp_comment_date_keeps_timestamp` (W10-R1-1): an AUR comment fixture whose date anchor text is `2025-05-15&nbsp;03:55 (UTC)` → `date_timestamp == Some(1747281300)` (chrono-captured).
- `realistic_page_dates_match_golden` (child process, `TZ=CET-1CEST,M3.5.0,M10.5.0/3` and `UTC0`): run `parse_comments_html` on wave 8's `realistic_page_exact_output` fixture and assert each comment's `(id, date, date_timestamp)`. This is the end-to-end golden wave 8 left to this wave.

### 7.3 Dependency gate checks (commands, recorded in the PR file)

`cargo tree -i chrono --all-features -e all` must fail with "did not match any packages". `cargo audit --deny warnings` exits 0 with only `RUSTSEC-2026-0441` ignored. Removing that remaining ignore must still fail the gate, which shows the gate is live.

## 8. Verification

Run through `t3-build`, one heavy Rust job at a time, with the default `CARGO_BUILD_JOBS`:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo check
cargo test -- --test-threads=1
cargo test --all-features -- --test-threads=1
cargo test --no-default-features --features news -- --test-threads=1
cargo test --no-default-features --features aur -- --test-threads=1
cargo check --no-default-features
cargo check --no-default-features --features aur,deps,index,install,news,sandbox   # Pacsea's set
cargo +1.91 check --locked --all-features
cargo +1.91 check --locked --no-default-features --features aur,deps,index,install,news,sandbox
cargo build --examples --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo test --doc --all-features
cargo audit --deny warnings
cargo semver-checks check-release --release-type minor --default-features
cargo semver-checks check-release --release-type minor --all-features
cargo semver-checks check-release --release-type minor --only-explicit-features --features aur,deps,index,install,news,sandbox
```

Expected: all green. Golden tests pass on commit 1 (chrono) **and unchanged** on the final commit (jiff); show both runs in the PR file. Semver-checks reports no change. The step 4 dependency checks pass. Run `t3-build bash dev/scripts/complexity_selftest.sh` (validates the analyzer) and `t3-build bash dev/scripts/complexity_report.sh --threshold 25 src/news/date.rs src/aur/comments.rs src/date_format.rs tests/news_date_golden.rs` (W10-R1-6) and record cyclomatic and data-flow values for every new function in the PR file; each must be < 25, and any pre-existing violation is listed separately.

## 9. CHANGELOG and PR file

Under `## [Unreleased]` (wave 0's skeleton, renamed to `[0.4.0]` at release):

```markdown
### Changed
- Replaced the unmaintained `chrono` dependency (RUSTSEC-2026-0543) with `jiff` 1.0 for feed date normalization and AUR comment dates. Output is unchanged for all real dates: `normalize_feed_date` returns the same `YYYY-MM-DD` values, and `AurComment::date` keeps its `YYYY-MM-DD HH:MM (<TZ name or UTC±H[:MM]>)` form, now also following `/etc/localtime` when `TZ` is invalid, as before. Dates outside jiff's range are no longer parsed: years outside −9999..=9999, and instants after `9999-12-30T22:00:00Z` or before `-9999-01-02T01:59:59Z` on the RFC 2822 feed path and for AUR comment timestamps and local display. Feed dates fall back to the stripped input string, comment timestamps become `None` and the comment date is shown as written. (Only under the OPEN-3 "accept" answer.) No API change; crates that enable `aur` or `news` no longer pull in `chrono`.
```

Security section: none (the advisory is "unmaintained", not a vulnerability). No migration hint is needed.

PR file: `dev/PR/PR_wave10-replace-chrono.md` from `.github/PULL_REQUEST_TEMPLATE.md`. Type: refactor + chore. Summary: the swap, crate choice table (short), parity method. How to test: section 8 commands. Notes for reviewers: commit-1 vs final golden runs, GNU `date` spot checks, the OPEN-3 answer and the 5.3 boundary rows, the dead `%Z` branch finding, binary-size numbers, audit output before and after.

## 10. Cross-wave dependencies and file ownership

Files this wave edits: `Cargo.toml` (features `aur`/`news`, dependency line `:47-48`), `Cargo.lock`, `.cargo/audit.toml`, `src/news/date.rs`, `src/aur/comments.rs` (imports, `parse_comments_html` setup line, `CommentExtractionContext` field, the three date functions, tests), `src/date_format.rs` (new, `pub(crate)`), `src/lib.rs` (one `mod` line), `examples/aur_example.rs`, `tests/news_date_golden.rs` (new), `CHANGELOG.md`, `dev/PR/PR_wave10-replace-chrono.md`.

Order and ownership:
- **Wave 0 → wave 10.** Needs wave 0's green clippy gate, `.cargo/audit.toml` with the temporary chrono entry, the CHANGELOG `[Unreleased]` skeleton and `cargo semver-checks`. Wave 0's plan states that wave 10 removes `RUSTSEC-2026-0543` (its section 10).
- **Wave 1 → wave 10.** Wave 1 owns the SOL-01 guard in `news/date.rs:62-71`. This wave moves it verbatim into `strip_time_and_zone` and must keep wave 1's tests passing. The SOL-01 inputs are in the golden table.
- **Wave 8 → wave 10.** Wave 8 owns comment structure parsing and shrinks `CommentExtractionContext`; it explicitly leaves `convert_utc_to_local_date`, `get_timezone_abbreviation`, `parse_date_to_timestamp` and the chrono import to this wave. This wave adds one context field and reuses wave 8's `realistic_page_exact_output` fixture.
- **Waves 6 and 7** edit other functions of `aur/comments.rs` (request path, `drop(permit)`). Disjoint code, but no concurrent writers on the file.
- Wave 10 must not run concurrently with waves 1, 6, 7 or 8 on these files. It is otherwise independent of waves 2-5 and 9.
- **Wave 11 (Pacsea):** no code change is needed for this wave; all formats in 5.4 stay the same. Pacsea still depends on `chrono` itself (`Cargo.toml:63`, used in about ten files, e.g. `src/sources/feeds/helpers.rs:522`), so its own `cargo audit` keeps flagging RUSTSEC-2026-0543. That is Pacsea's decision and outside this wave; mention it in wave 11 as a possible follow-up.

Provides: `pub(crate) format_ymd` for any later internal date formatting. Needs nothing else.

## 11. Risks and rollback

| Risk | Mitigation |
| --- | --- |
| A chrono acceptance quirk not in the corpus changes output for some feed | The corpus covers every guard branch, and real Arch feeds use exactly two formats (both pinned). An unknown quirk could only turn a fallback string into a real date, or the reverse, for malformed input. Add the row to the golden table if one turns up. |
| jiff 1.0 is new (OPEN-1) | Exact floor `1.0.3` including the 1.0.2 strptime panic fix. Golden tests catch behavior drift on any jiff upgrade. Switching back to 0.2.39 needs only the `to_zoned` naming. |
| Local zone detection differs on unusual hosts (no `/etc/localtime`, containers) | Both chrono and the port fall back to UTC there. `invalid_tz_matches_system_zone` pins the invalid-`TZ` path. |
| A runtime change of `TZ` or `/etc/localtime` inside a long-running process takes effect later | jiff caches the system zone for 5 minutes. Pacsea does not change `TZ` at runtime. Accepted. |
| Larger binaries (about +0.34 MB stripped for Pacsea) | Measured, accepted. Non-default features only save 30 KB. |
| Child-process tests are flaky or slow | Each child runs one ignored test, filtered with `--exact`, about 10 children in total. No network, and no tzdb for the mandatory zones. |

Rollback: revert the wave's merge commit on `release/0.4.0`. That restores chrono, the lock entries and the audit ignore together. Commit 1 (golden tests) can stay, because it passes on chrono.

## 12. Acceptance criteria

- [ ] Golden tests were committed before the switch and pass on chrono (CI or local log in the PR file).
- [ ] The same golden tests pass unchanged after the switch; the diff of the test tables between commit 1 and the final commit is empty, except the separate 5.3 test.
- [ ] No chrono dependency or code use (step 4 checks); `chrono` gone from `.cargo/audit.toml`; `cargo tree -i chrono --all-features -e all` finds nothing.
- [ ] `.cargo/audit.toml` ignores only `RUSTSEC-2026-0441`, and `cargo audit --deny warnings` exits 0.
- [ ] `jiff` is pinned in `Cargo.lock` at the chosen version (1.0.3 by default). MSRV 1.91 checks pass for all features and for Pacsea's feature set.
- [ ] SOL-01 inputs and wave 1's parser tests pass; wave 8's realistic page has date goldens.
- [ ] `invalid_tz_falls_back_to_localtime_fixture` (both cases) is green; the optional host check and the tzdb pass (where tzdata exists) are green.
- [ ] OPEN-3 was answered by the maintainer before implementation, and the boundary rows follow that answer.
- [ ] clippy `-D warnings` is clean; new helpers have What/Inputs/Output/Details rustdoc; the complexity report shows cyclomatic and data-flow < 25 for every new function.
- [ ] The three `--release-type minor` semver-checks runs report no API change; examples build.
- [ ] CHANGELOG entry and `dev/PR/PR_wave10-replace-chrono.md` are present.

## 13. Branch

`wave10/replace-chrono`, from `release/0.4.0` after waves 0, 1 and 8 are merged, and merged back into `release/0.4.0`.

## Discovered while planning

- **Doc/behavior mismatch in AUR comment dates (not fixed here).** The rustdoc of `convert_utc_to_local_date` (`comments.rs:455`) and `get_timezone_abbreviation` (`:493-501`) promises abbreviations like `CEST`. chrono's `%Z` on `DateTime<Local>` yields the numeric offset, so the alphabetic branch never runs, and users see `UTC+2` unless `TZ` is a bare short name like `CET`. Evidence: the scratch probe tags that branch's output and never hit it under 18 `TZ` settings. Output stays the same in this wave and only the private rustdoc is corrected. Switching to real abbreviations (jiff offers `ZonedDateTime` `%Z`) would be a visible change for Pacsea's comment view and is a maintainer decision for a later release.
- **`parse_date_to_timestamp` rustdoc claims `...Z` support** (`comments.rs:594-595` comment). chrono's `%z` rejects `Z`, so `2025-05-15T03:55:12Z` returns `None` today. Kept as is for parity, and the comment is corrected.
