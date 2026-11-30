//! Shared date helpers for feed dates (`news`) and AUR comment dates (`aur`).
//!
//! Both callers moved from chrono 0.4.45 to jiff and must keep the exact
//! 0.3.0 output; these helpers hold the pieces of chrono behavior that jiff
//! does not reproduce on its own. Golden tests in `tests/news_date_golden.rs`
//! and `src/aur/comments/date_golden.rs` pin them.

use jiff::civil::Date;
use std::borrow::Cow;

/// What: Format a civil date as `YYYY-MM-DD` the way chrono's `%Y-%m-%d` did.
///
/// Inputs:
/// - `date`: Civil date to format.
///
/// Output:
/// - `YYYY-MM-DD` for years 0..=9999, otherwise a signed year with at least
///   four digits (`-0001-01-01`).
///
/// Details:
/// - jiff's `strftime("%Y")` prints `-001` for year −1; chrono printed
///   `-0001`, and consumers sort these strings, so the format is built by hand.
pub fn format_ymd(date: Date) -> String {
    let (year, month, day) = (date.year(), date.month(), date.day());
    if (0..=9999).contains(&year) {
        format!("{year:04}-{month:02}-{day:02}")
    } else {
        format!("{year:+05}-{month:02}-{day:02}")
    }
}

/// What: Map every Unicode whitespace character to one ASCII space.
///
/// Inputs:
/// - `input`: Text about to be handed to a jiff parser.
///
/// Output:
/// - The input with each `char::is_whitespace` character replaced one-for-one
///   by `' '`; borrowed when nothing changes.
///
/// Details:
/// - chrono 0.4.45 skipped Unicode whitespace where its format allowed
///   whitespace; jiff only skips ASCII whitespace. No collapsing or trimming,
///   so positions of non-whitespace characters keep their order.
pub fn ascii_whitespace(input: &str) -> Cow<'_, str> {
    if input.chars().all(|c| c == ' ' || !c.is_whitespace()) {
        return Cow::Borrowed(input);
    }
    Cow::Owned(
        input
            .chars()
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect(),
    )
}

/// What: Detect a signed year followed by whitespace (`+ 2025-...`).
///
/// Inputs:
/// - `input`: Text about to be parsed with a `%Y`-leading format.
///
/// Output:
/// - `true` when, after leading whitespace, the text starts with `+` or `-`
///   followed by a whitespace character.
///
/// Details:
/// - chrono 0.4.45 read the year digits right after the sign and rejected
///   such input; jiff skips whitespace after the sign and would accept it.
///   Callers skip their `%Y`-leading attempts when this returns `true`.
pub fn signed_year_has_gap(input: &str) -> bool {
    let mut chars = input.trim_start().chars();
    matches!(chars.next(), Some('+' | '-')) && chars.next().is_some_and(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    /// What: `format_ymd` reproduces chrono's `%Y-%m-%d`.
    ///
    /// Inputs:
    /// - Years 2025, 654, 0, −1, −9999 and 9999.
    ///
    /// Output:
    /// - Four-digit years, a sign only outside 0..=9999.
    ///
    /// Details:
    /// - Values match the chrono-captured feed goldens.
    fn format_ymd_matches_chrono() {
        let cases = [
            (2025, 8, 21, "2025-08-21"),
            (654, 1, 1, "0654-01-01"),
            (0, 1, 1, "0000-01-01"),
            (-1, 1, 1, "-0001-01-01"),
            (-9999, 1, 1, "-9999-01-01"),
            (9999, 12, 31, "9999-12-31"),
        ];
        for (year, month, day, expected) in cases {
            let date = Date::new(year, month, day).expect("valid date");
            assert_eq!(format_ymd(date), expected);
        }
    }

    #[test]
    /// What: `ascii_whitespace` maps one-for-one and borrows when clean.
    ///
    /// Inputs:
    /// - Plain ASCII, NBSP, em space and tab.
    ///
    /// Output:
    /// - Same char count, every whitespace char a space.
    ///
    /// Details:
    /// - No collapsing: two whitespace chars become two spaces.
    fn ascii_whitespace_maps_one_for_one() {
        assert!(matches!(ascii_whitespace("a b"), Cow::Borrowed("a b")));
        assert_eq!(ascii_whitespace("a\u{a0}\u{2003}b\tc"), "a  b c");
    }

    #[test]
    /// What: `signed_year_has_gap` only flags a sign directly followed by whitespace.
    ///
    /// Inputs:
    /// - Signed and unsigned years with and without a gap.
    ///
    /// Output:
    /// - `true` only for the gap forms.
    ///
    /// Details:
    /// - Leading whitespace before the sign is ignored.
    fn signed_year_gap_detection() {
        assert!(signed_year_has_gap("+\u{a0}2025-05-15"));
        assert!(signed_year_has_gap(" - 0001-01-01"));
        assert!(!signed_year_has_gap("+2025-05-15"));
        assert!(!signed_year_has_gap("2025-05-15"));
        assert!(!signed_year_has_gap("+"));
    }
}
