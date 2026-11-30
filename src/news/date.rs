//! Feed date normalization utilities.

use crate::date_format::{ascii_whitespace, format_ymd, signed_year_has_gap};
use jiff::civil::{Date, DateTime};

/// What: Normalize a feed date string to `YYYY-MM-DD`.
///
/// Inputs:
/// - `raw`: Date string in RFC 2822 (RSS), RFC 3339/ISO 8601 (Atom), or
///   already-normalized `YYYY-MM-DD` form.
///
/// Output:
/// - `YYYY-MM-DD` string on successful parse; otherwise the input with time
///   and timezone components stripped best-effort.
///
/// Details:
/// - Ported from Pacsea's `strip_time_and_tz()`.
/// - Normalized dates sort lexicographically, which the cutoff-date filtering
///   in the parsers relies on.
/// - Inputs are accepted exactly as in 0.3.0; years outside 0000-9999 fall
///   back to string stripping (years −9999..=−1 keep a signed form), and on
///   the RFC 2822 path so do instants after `9999-12-30T22:00:00Z`.
///
/// # Example
///
/// ```
/// use arch_toolkit::news::normalize_feed_date;
///
/// assert_eq!(normalize_feed_date("Thu, 21 Aug 2025 12:34:56 +0000"), "2025-08-21");
/// assert_eq!(normalize_feed_date("2025-12-07T14:00:00Z"), "2025-12-07");
/// assert_eq!(normalize_feed_date("2025-12-07"), "2025-12-07");
/// ```
#[must_use]
pub fn normalize_feed_date(raw: &str) -> String {
    let trimmed = raw.trim();
    let ascii = ascii_whitespace(trimmed);

    // RFC 2822 (RSS pubDate: "Thu, 21 Aug 2025 12:34:56 +0000")
    if let Some(date) = parse_rfc2822_date(&ascii) {
        return date;
    }

    // RFC 3339 (Atom updated/published: "2025-12-07T14:00:00Z")
    if let Some(date) = parse_rfc3339_date(trimmed) {
        return date;
    }

    if !signed_year_has_gap(trimmed) {
        // ISO 8601 without timezone
        if let Ok(dt) = DateTime::strptime("%Y-%m-%dT%H:%M:%S", &*ascii) {
            return format_ymd(dt.date());
        }

        // Already date-only
        if Date::strptime("%Y-%m-%d", &*ascii).is_ok() {
            return trimmed.to_string();
        }
    }

    // Partial RFC 2822 without timezone ("Thu, 21 Aug 2025" / "... 12:34:56")
    if let Some(date) = parse_partial_rfc2822(&ascii) {
        return date;
    }

    strip_time_and_zone(trimmed)
}

/// What: Strip a trailing ` +ZZZZ` zone and ` HH:MM:SS` time from unparsed text.
///
/// Inputs:
/// - `trimmed`: The trimmed original feed date that no parser accepted.
///
/// Output:
/// - The text without those suffixes, trailing whitespace removed.
///
/// Details:
/// - Last-resort fallback kept verbatim from 0.3.0, including the SOL-01
///   multi-byte guard.
fn strip_time_and_zone(trimmed: &str) -> String {
    let mut t = trimmed.to_string();
    if let Some(pos) = t.rfind(" +") {
        t.truncate(pos);
        t = t.trim_end().to_string();
    }
    if t.len() >= 9 {
        let n = t.len();
        // A non-boundary at n-8 means the suffix cannot be ASCII "HH:MM:SS".
        if let Some(time_part) = t.get(n - 8..) {
            let looks_time = time_part.chars().enumerate().all(|(i, c)| match i {
                2 | 5 => c == ':',
                _ => c.is_ascii_digit(),
            });
            // Byte n-9 is safe: it is only read after 8 ASCII bytes were matched.
            if looks_time && t.as_bytes()[n - 9] == b' ' {
                t.truncate(n - 9);
            }
        }
    }
    t.trim_end().to_string()
}

/// What: Parse an RFC 2822-like date lacking a timezone into `YYYY-MM-DD`.
///
/// Inputs:
/// - `s`: String like "Thu, 21 Aug 2025" or "Thu, 21 Aug 2025 12:34:56",
///   with Unicode whitespace already mapped to ASCII spaces.
///
/// Output:
/// - `Some("YYYY-MM-DD")` on success, `None` otherwise.
///
/// Details:
/// - Handles feeds that omit the timezone, which the full RFC 2822 parser rejects.
/// - Mirrors chrono 0.4.45 acceptance; the feed golden tests pin it.
fn parse_partial_rfc2822(s: &str) -> Option<String> {
    let without_weekday = s.split_once(',').map_or(s, |(_, rest)| rest).trim();
    if partial_year_has_gap(without_weekday) {
        return None;
    }
    for fmt in ["%d %b %Y %H:%M:%S", "%d %b %Y"] {
        if let Ok(dt) = DateTime::strptime(fmt, without_weekday) {
            return Some(format_ymd(dt.date()));
        }
        if let Ok(d) = Date::strptime(fmt, without_weekday) {
            return Some(format_ymd(d));
        }
    }
    None
}

/// What: Detect a signed year followed by whitespace in `D Mon ±YYYY`.
///
/// Inputs:
/// - `s`: Partial RFC 2822 date without its weekday.
///
/// Output:
/// - `true` when the text after the day digits and month letters starts
///   with `+` or `-` followed by whitespace (`21 Aug + 2025`).
///
/// Details:
/// - chrono read `%Y` digits right after the sign; jiff skips whitespace
///   there and would accept it. Adjacent signs (`21 Aug +2025`) stay valid.
fn partial_year_has_gap(s: &str) -> bool {
    let after_month = s
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .trim_start()
        .trim_start_matches(char::is_alphabetic);
    signed_year_has_gap(after_month)
}

/// What: Parse a full RFC 2822 date into the `YYYY-MM-DD` of its written date.
///
/// Inputs:
/// - `s`: Trimmed feed date with Unicode whitespace mapped to ASCII spaces.
///
/// Output:
/// - `Some("YYYY-MM-DD")` when chrono 0.4.45's `parse_from_rfc2822` accepted
///   the input and jiff can represent it, otherwise `None`.
///
/// Details:
/// - jiff is more lenient (several comments, `CEST`, `UTC`, `+2400`,
///   `12 : 34 : 56`) and stricter (`12 :34`, `02025`), so
///   `canonical_rfc2822` scans chrono's grammar and rebuilds the text in a
///   form jiff reads the same way; jiff then does all calendar, weekday and
///   range validation.
/// - Mirrors chrono 0.4.45 acceptance; the feed golden tests pin it.
fn parse_rfc2822_date(s: &str) -> Option<String> {
    let body = strip_rfc2822_comments(s)?;
    let canonical = canonical_rfc2822(body)?;
    jiff::fmt::rfc2822::parse(&canonical)
        .ok()
        .map(|zoned| format_ymd(zoned.date()))
}

/// What: Remove trailing RFC 2822 comments such as `(UTC)`.
///
/// Inputs:
/// - `s`: Feed date text.
///
/// Output:
/// - The text before the first `(`, trailing whitespace removed, when
///   everything from there on is balanced comments and whitespace; `None`
///   for an unbalanced comment or other text after a comment.
///
/// Details:
/// - Nested comments and `\` escapes inside comments are allowed.
/// - Mirrors chrono 0.4.45 acceptance; the feed golden tests pin it.
fn strip_rfc2822_comments(s: &str) -> Option<&str> {
    let Some(start) = s.find('(') else {
        return Some(s);
    };
    let mut depth = 0u32;
    let mut escaped = false;
    for c in s[start..].chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if depth > 0 => escaped = true,
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth > 0 || c.is_whitespace() => {}
            _ => return None,
        }
    }
    (depth == 0).then(|| s[..start].trim_end())
}

/// What: Rebuild an RFC 2822 date (comments removed) in canonical form.
///
/// Inputs:
/// - `body`: RFC 2822 date with Unicode whitespace mapped to ASCII spaces
///   and comments removed.
///
/// Output:
/// - `Some("[Www, ]D Mon YYYY HH:MM[:SS] ZONE")` when `body` follows the
///   grammar chrono 0.4.45 scanned and its year is in 0..=9999; `None`
///   otherwise.
///
/// Details:
/// - Grammar: optional `weekday,` (no whitespace before the comma), day of
///   1-2 digits, whitespace, three-letter month, whitespace, a year of two or
///   more digits, whitespace, `HH *S ":" *S MM [*S ":" SS]`, whitespace,
///   zone. Whitespace after the second time colon is not allowed.
/// - Years follow chrono: two digits below 50 add 2000, other two- and
///   three-digit years add 1900, longer years (`02025`, `00049`) are read
///   literally. The year is written with four digits so jiff applies no
///   rule of its own; years above 9999 return `None` (OPEN-3).
/// - Weekday and month names are validated by jiff.
fn canonical_rfc2822(body: &str) -> Option<String> {
    let (weekday, rest) = match body.split_once(',') {
        Some((head, _)) if head.ends_with(char::is_whitespace) => return None,
        Some((head, rest)) => (Some(head), rest),
        None => (None, body),
    };
    let (day, s) = take_digits(rest.trim_start(), 1, 2)?;
    let s = skip_required_space(s)?;
    let month = s.get(..3)?;
    let s = skip_required_space(&s[3..])?;
    let (year_digits, s) = take_digits(s, 2, usize::MAX)?;
    let year = rfc2822_year(year_digits)?;
    let (time, s) = rfc2822_time(skip_required_space(s)?)?;
    let zone = skip_required_space(s)?;
    if !rfc2822_zone_ok(zone) {
        return None;
    }
    let date_time = format!("{day} {month} {year:04} {time} {zone}");
    Some(match weekday {
        Some(name) => format!("{name}, {date_time}"),
        None => date_time,
    })
}

/// What: Scan chrono's RFC 2822 `time-of-day` and rebuild it as `HH:MM[:SS]`.
///
/// Inputs:
/// - `s`: Text starting at the hour.
///
/// Output:
/// - `Some((time, rest))` with the canonical time and the text after it;
///   `None` when the time does not follow chrono's grammar.
///
/// Details:
/// - Whitespace is allowed around the first colon and before the second
///   colon, never after the second colon. Ranges are checked by jiff.
fn rfc2822_time(s: &str) -> Option<(String, &str)> {
    let (hour, s) = take_digits(s, 2, 2)?;
    let s = s.trim_start().strip_prefix(':')?.trim_start();
    let (minute, s) = take_digits(s, 2, 2)?;
    if let Some(after_colon) = s.trim_start().strip_prefix(':') {
        let (second, rest) = take_digits(after_colon, 2, 2)?;
        return Some((format!("{hour}:{minute}:{second}"), rest));
    }
    Some((format!("{hour}:{minute}"), s))
}

/// What: Apply chrono's RFC 2822 year rules to a run of ASCII digits.
///
/// Inputs:
/// - `digits`: Two or more ASCII digits.
///
/// Output:
/// - The year when it is in 0..=9999; `None` otherwise.
///
/// Details:
/// - Two digits below 50 add 2000, other two- and three-digit years add
///   1900; longer runs are read literally, so `00049` is year 49 and
///   `02025` is 2025. Digit runs too long for `i64` return `None`, as
///   chrono's scanner overflowed on them.
fn rfc2822_year(digits: &str) -> Option<i64> {
    let value: i64 = digits.parse().ok()?;
    let year = match (digits.len(), value) {
        (2, 0..=49) => value + 2000,
        (2 | 3, _) => value + 1900,
        _ => value,
    };
    (0..=9999).contains(&year).then_some(year)
}

/// What: Split a leading run of ASCII digits.
///
/// Inputs:
/// - `s`: Text to scan.
/// - `min`, `max`: Required and maximum number of digits.
///
/// Output:
/// - `Some((digits, rest))` with at most `max` digits when at least `min`
///   were found; `None` otherwise.
///
/// Details:
/// - Like chrono's scanner, stops after `max` digits even when more follow.
fn take_digits(s: &str, min: usize, max: usize) -> Option<(&str, &str)> {
    let count = s.bytes().take(max).take_while(u8::is_ascii_digit).count();
    (count >= min).then(|| s.split_at(count))
}

/// What: Skip mandatory whitespace.
///
/// Inputs:
/// - `s`: Text that must start with whitespace.
///
/// Output:
/// - The text after all leading whitespace, or `None` if there was none.
///
/// Details:
/// - Mirrors chrono's `scan::space`.
fn skip_required_space(s: &str) -> Option<&str> {
    let rest = s.trim_start();
    (rest.len() < s.len()).then_some(rest)
}

/// What: Check the zone of an RFC 2822 date.
///
/// Inputs:
/// - `zone`: Text after the time and its whitespace.
///
/// Output:
/// - `true` when the zone is `[+-]HHMM` (hours ≤ 23, minutes' first digit
///   ≤ 5), one of the RFC 2822 names, or a single military letter other
///   than `J`.
///
/// Details:
/// - Mirrors chrono 0.4.45 acceptance; the feed golden tests pin it.
fn rfc2822_zone_ok(zone: &str) -> bool {
    const NAMED_ZONES: [&str; 11] = [
        "GMT", "UT", "Z", "EDT", "EST", "CDT", "CST", "MDT", "MST", "PDT", "PST",
    ];
    match zone.as_bytes() {
        [b'+' | b'-', h1, h2, m1, m2] => {
            [h1, h2, m1, m2].iter().all(|c| c.is_ascii_digit())
                && two_digits(*h1, *h2) <= 23
                && *m1 <= b'5'
        }
        [letter] => letter.is_ascii_alphabetic() && !letter.eq_ignore_ascii_case(&b'j'),
        _ => NAMED_ZONES
            .iter()
            .any(|name| name.eq_ignore_ascii_case(zone)),
    }
}

/// What: Parse an RFC 3339 date-time into the `YYYY-MM-DD` of its written date.
///
/// Inputs:
/// - `s`: Trimmed original feed date (not whitespace-mapped).
///
/// Output:
/// - `Some("YYYY-MM-DD")` when chrono 0.4.45's `parse_from_rfc3339` accepted
///   the input, otherwise `None`.
///
/// Details:
/// - A syntax check accepts only `YYYY-MM-DD[Tt ]HH:MM:SS[.f+](Z|z|±HH:MM)`
///   (U+2212 accepted as minus, hours ≤ 23); the fraction is cut to nine
///   digits because jiff rejects more. jiff's `Pieces` then validates the
///   calendar date and time.
/// - Mirrors chrono 0.4.45 acceptance; the feed golden tests pin it.
fn parse_rfc3339_date(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if !rfc3339_head_ok(bytes) {
        return None;
    }
    let mut rest = &s[19..];
    let mut fraction = "";
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        fraction = &after_dot[..digits.min(9)];
        rest = &after_dot[digits..];
    }
    let offset = rfc3339_offset(rest)?;
    let dot = if fraction.is_empty() { "" } else { "." };
    let canonical = format!("{}T{}{dot}{fraction}{offset}", &s[..10], &s[11..19]);
    let pieces = jiff::fmt::temporal::Pieces::parse(&canonical).ok()?;
    Some(format_ymd(pieces.date()))
}

/// What: Check the fixed `YYYY-MM-DD[Tt ]HH:MM:SS` head of an RFC 3339 date.
///
/// Inputs:
/// - `b`: Bytes of the trimmed feed date.
///
/// Output:
/// - `true` when the first 19 bytes have that shape.
///
/// Details:
/// - Digits only; ranges are validated by jiff afterwards.
fn rfc3339_head_ok(b: &[u8]) -> bool {
    const DIGITS: [usize; 14] = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    b.len() >= 20
        && DIGITS.iter().all(|&i| b[i].is_ascii_digit())
        && b[4] == b'-'
        && b[7] == b'-'
        && matches!(b[10], b'T' | b't' | b' ')
        && b[13] == b':'
        && b[16] == b':'
}

/// What: Validate and canonicalize an RFC 3339 offset.
///
/// Inputs:
/// - `rest`: Everything after the seconds and optional fraction.
///
/// Output:
/// - `Some("Z")` or `Some("±HH:MM")` when it is exactly an offset chrono
///   accepted; `None` otherwise.
///
/// Details:
/// - U+2212 (minus sign) is rewritten to `-`; hours must be ≤ 23 and the
///   first minute digit ≤ 5.
fn rfc3339_offset(rest: &str) -> Option<String> {
    let rest = rest
        .strip_prefix('\u{2212}')
        .map_or_else(|| rest.to_string(), |r| format!("-{r}"));
    match rest.as_bytes() {
        [b'Z' | b'z'] => Some("Z".to_string()),
        [b'+' | b'-', h1, h2, b':', m1, m2]
            if [h1, h2, m1, m2].iter().all(|c| c.is_ascii_digit())
                && two_digits(*h1, *h2) <= 23
                && *m1 <= b'5' =>
        {
            Some(rest)
        }
        _ => None,
    }
}

/// What: Value of two ASCII digits.
///
/// Inputs:
/// - `tens`, `ones`: ASCII digit bytes (checked by the caller).
///
/// Output:
/// - `10 * tens + ones`.
///
/// Details:
/// - Callers check `is_ascii_digit` first, so the subtraction cannot wrap.
const fn two_digits(tens: u8, ones: u8) -> u8 {
    (tens - b'0') * 10 + (ones - b'0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    /// What: Verify all supported date formats normalize to `YYYY-MM-DD`.
    ///
    /// Inputs:
    /// - RFC 2822, RFC 3339, ISO 8601, date-only, and partial formats.
    ///
    /// Output:
    /// - Consistent `YYYY-MM-DD` output for each.
    ///
    /// Details:
    /// - Mirrors Pacsea's `strip_time_and_tz()` behavior.
    fn all_formats() {
        assert_eq!(
            normalize_feed_date("Thu, 21 Aug 2025 12:34:56 +0000"),
            "2025-08-21"
        );
        assert_eq!(normalize_feed_date("2025-12-07T14:00:00Z"), "2025-12-07");
        assert_eq!(normalize_feed_date("2025-12-07T14:00:00"), "2025-12-07");
        assert_eq!(normalize_feed_date("2025-12-07"), "2025-12-07");
        assert_eq!(normalize_feed_date("Thu, 21 Aug 2025"), "2025-08-21");
        assert_eq!(
            normalize_feed_date("Thu, 21 Aug 2025 12:34:56"),
            "2025-08-21"
        );
    }

    #[test]
    /// What: Verify unparseable input degrades gracefully.
    ///
    /// Inputs:
    /// - Arbitrary text with trailing time/timezone patterns.
    ///
    /// Output:
    /// - Time and timezone stripped; text otherwise preserved.
    ///
    /// Details:
    /// - Matches Pacsea's manual-strip fallback for resilience.
    fn fallback_stripping() {
        assert_eq!(normalize_feed_date("someday 12:34:56 +0100"), "someday");
        assert_eq!(normalize_feed_date("not a date"), "not a date");
        assert_eq!(normalize_feed_date(""), "");
    }

    #[test]
    /// What: SOL-01 reproduction: a multi-byte character near the end does not panic.
    ///
    /// Inputs:
    /// - `"é1234567"` (9 bytes; byte `n-8` is inside `é`).
    ///
    /// Output:
    /// - The input unchanged (no ` +` zone and no `HH:MM:SS` suffix to strip).
    ///
    /// Details:
    /// - 0.3.0 sliced `&t[n - 8..n]` and panicked on the non-char boundary.
    fn sol01_non_ascii_date_does_not_panic() {
        assert_eq!(normalize_feed_date("é1234567"), "é1234567");
    }

    #[test]
    /// What: SOL-01 reproduction through the RSS parser.
    ///
    /// Inputs:
    /// - One RSS item with `<pubDate>é1234567</pubDate>`.
    ///
    /// Output:
    /// - One item whose date is `"é1234567"`.
    ///
    /// Details:
    /// - Pacsea calls `parse_arch_news_rss` directly.
    fn sol01_rss_parser_survives_non_ascii_pubdate() {
        let rss = "<item><title>t</title><link>https://archlinux.org/news/x/</link><pubDate>é1234567</pubDate></item>";
        let items = crate::news::parse_arch_news_rss(rss, 10, None);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].date, "é1234567");
    }

    #[test]
    /// What: SOL-01 reproduction through the advisories Atom parser.
    ///
    /// Inputs:
    /// - One Atom entry with `<updated>é1234567</updated>`.
    ///
    /// Output:
    /// - One advisory whose date is `"é1234567"`.
    ///
    /// Details:
    /// - Pacsea calls `parse_advisories_atom` directly.
    fn fable_atom_parser_survives_boundary_splitting_updated() {
        let atom = "<entry><title>[ASA-1] x: y</title><link href=\"https://security.archlinux.org/ASA-1\"/><updated>é1234567</updated></entry>";
        let items = crate::news::parse_advisories_atom(atom, 10, None);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].date, "é1234567");
    }

    #[test]
    /// What: Regression: ordinary and non-ASCII dates normalize as in 0.3.0.
    ///
    /// Inputs:
    /// - Full RFC 2822 date and the French `"21 août 2025 à 12h"`.
    ///
    /// Output:
    /// - `"2025-08-21"` and the French string unchanged.
    ///
    /// Details:
    /// - Expected values observed on the unmodified 0.3.0 code.
    fn sol01_regular_dates_unchanged() {
        assert_eq!(
            normalize_feed_date("Thu, 21 Aug 2025 12:34:56 +0000"),
            "2025-08-21"
        );
        assert_eq!(
            normalize_feed_date("21 août 2025 à 12h"),
            "21 août 2025 à 12h"
        );
    }
}
