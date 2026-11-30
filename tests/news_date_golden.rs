//! Golden tests for `normalize_feed_date`.
//!
//! Every expected value was captured from the chrono implementation at commit
//! 2d3f14d (chrono 0.4.45 from its lockfile; arch-toolkit 0.3.0 behavior)
//! before the switch to jiff, so the tables are an oracle independent of the
//! current implementation. Never edit an expected value to match new output.

#[cfg(feature = "news")]
mod tests {
    use arch_toolkit::news::{normalize_feed_date, parse_advisories_atom, parse_arch_news_rss};

    /// `(input, normalize_feed_date output)` captured from chrono 0.4.45 (arch-toolkit 0.3.0 behavior).
    const FEED_DATE_GOLDEN: &[(&str, &str)] = &[
        ("Thu, 21 Aug 2025 12:34:56 +0000", "2025-08-21"),
        ("Mon, 04 Aug 2025 09:00:00 +0000", "2025-08-04"),
        ("Wed, 01 Jan 2025 00:00:00 +0000", "2025-01-01"),
        ("Thu, 21 Aug 2025 23:30:00 -0500", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 -0000", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 GMT", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 UT", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 EST", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 PDT", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 Z", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 A", "2025-08-21"),
        (
            "Thu, 21 Aug 2025 12:34:56 CEST",
            "Thu, 21 Aug 2025 12:34:56 CEST",
        ),
        ("21 Aug 2025 12:34:56 +0000", "2025-08-21"),
        ("Thu, 1 Aug 2025 12:34:56 +0000", "Thu, 1 Aug 2025"),
        ("Fri, 01 Aug 2025 12:34:56 +0000", "2025-08-01"),
        ("Thu, 21 Aug 25 12:34:56 +0000", "2025-08-21"),
        ("Thu, 21 Aug 125 12:34:56 +0000", "2025-08-21"),
        ("Fri, 21 Aug 2025 12:34:56 +0000", "Fri, 21 Aug 2025"),
        ("Thu, 21 Aug 2025 12:34 +0000", "2025-08-21"),
        ("Thu,21 Aug 2025 12:34:56 +0000", "2025-08-21"),
        ("Thu, 21 aug 2025 12:34:56 +0000", "2025-08-21"),
        ("Thu, 21 AUG 2025 12:34:56 +0000", "2025-08-21"),
        ("thu, 21 Aug 2025 12:34:56 +0000", "2025-08-21"),
        ("Thu, 21 August 2025 12:34:56 +0000", "Thu, 21 August 2025"),
        ("Thu, 21 Aug 2025 12:34:56 +0000 (UTC)", "2025-08-21"),
        ("Thu,  21  Aug  2025  12:34:56  +0000", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:60 +0000", "2025-08-21"),
        ("Thu, 21 Aug 2025 24:00:00 +0000", "Thu, 21 Aug 2025"),
        ("Thu, 21 Aug 2025 12:34:56 +2400", "Thu, 21 Aug 2025"),
        ("Thu, 21 Aug 2025 12:34:56 +0060", "Thu, 21 Aug 2025"),
        ("Thu, 21 Aug 2025 12:34:56 +00", "Thu, 21 Aug 2025"),
        ("2025-05-18T23:32:35.759771+00:00", "2025-05-18"),
        ("2025-12-07T14:00:00Z", "2025-12-07"),
        ("2026-06-20T08:30:00Z", "2026-06-20"),
        ("2025-12-07T23:30:00-05:00", "2025-12-07"),
        ("2025-12-07t14:00:00z", "2025-12-07"),
        ("2025-12-07 14:00:00Z", "2025-12-07"),
        ("2025-12-07T14:00Z", "2025-12-07T14:00Z"),
        ("2025-12-07T14:00:00+0100", "2025-12-07T14:00:00+0100"),
        ("2025-12-07T14:00:00+01", "2025-12-07T14:00:00+01"),
        ("2025-12-07T23:59:60Z", "2025-12-07"),
        ("2025-12-07T14:00:00,5Z", "2025-12-07T14:00:00,5Z"),
        ("2025-12-07T14:00:00.123456789123Z", "2025-12-07"),
        (
            "2025-12-07T14:00:00Z[Europe/Paris]",
            "2025-12-07T14:00:00Z[Europe/Paris]",
        ),
        (
            "2025-12-07T14:00:00+01:00[Europe/Paris]",
            "2025-12-07T14:00:00+01:00[Europe/Paris]",
        ),
        ("20251207T140000Z", "20251207T140000Z"),
        ("+002025-12-07T14:00:00Z", "+002025-12-07T14:00:00Z"),
        ("2025-12-07T14:00:00", "2025-12-07"),
        ("2025-12-07T14:00:00.5", "2025-12-07T14:00:00.5"),
        ("2025-12-07T14:00", "2025-12-07T14:00"),
        ("2025-12-07 14:00:00", "2025-12-07"),
        ("2025-12-07", "2025-12-07"),
        ("2025-1-7", "2025-1-7"),
        ("2025-12-7", "2025-12-7"),
        ("02025-12-07", "02025-12-07"),
        ("2025-02-30", "2025-02-30"),
        ("2025-12-07x", "2025-12-07x"),
        ("Thu, 21 Aug 2025", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56", "2025-08-21"),
        ("Thu, 1 Aug 2025", "2025-08-01"),
        ("21 Aug 2025", "2025-08-21"),
        ("Thu, 21 aug 2025", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34", "Thu, 21 Aug 2025 12:34"),
        ("Thu, 21 Aug 2025 12:34:56 +0100 extra", "Thu, 21 Aug 2025"),
        ("someday 12:34:56 +0100", "someday"),
        ("not a date", "not a date"),
        ("\u{e9}1234567", "\u{e9}1234567"),
        (
            "21 ao\u{fb}t 2025 \u{e0} 12h",
            "21 ao\u{fb}t 2025 \u{e0} 12h",
        ),
        (
            "Lun, 21 ao\u{fb}t 2025 12:34:56 +0000",
            "Lun, 21 ao\u{fb}t 2025",
        ),
        ("Thu, 21 Aug 2025 12:34:56 +0000x", "Thu, 21 Aug 2025"),
        (" Thu, 21 Aug 2025 12:34:56 +0000 ", "2025-08-21"),
        (
            "Thu, 21 Aug 2025 12:34:56 UTC",
            "Thu, 21 Aug 2025 12:34:56 UTC",
        ),
        ("Thu, 21 Aug 2025 12:34:56 J", "Thu, 21 Aug 2025 12:34:56 J"),
        ("Thu, 21 Aug 2025 12:34:56 j", "Thu, 21 Aug 2025 12:34:56 j"),
        ("Thu, 21 Aug 2025 12:34:56 est", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 +2359", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 -2359", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 +9900", "Thu, 21 Aug 2025"),
        (
            "Thu, 21 Aug 2025 12:34:56 +0000 (Coordinated (nested) Universal Time)",
            "2025-08-21",
        ),
        ("Thu, 21 Aug 2025 12:34:56 +0000 (a) (b)", "2025-08-21"),
        (
            "Thu, 21 Aug 2025 12:34:56 +0000 trailing",
            "Thu, 21 Aug 2025",
        ),
        ("Thu, 21 Aug 49 12:34:56 +0000", "Thu, 21 Aug 49"),
        ("Thu, 21 Aug 0049 12:34:56 +0000", "Thu, 21 Aug 0049"),
        ("Sat, 21 Aug 1999 12:34:56 +0000", "1999-08-21"),
        (
            "Thu, 21 Aug 2025 12 : 34 : 56 +0000",
            "Thu, 21 Aug 2025 12 : 34 : 56",
        ),
        ("Thu, 21 Aug 2025 12:34:56\t+0000", "2025-08-21"),
        ("Thu, 31 Feb 2025 12:34:56 +0000", "Thu, 31 Feb 2025"),
        ("2025-12-07T14:00:60Z", "2025-12-07"),
        ("2025-12-07T24:00:00Z", "2025-12-07T24:00:00Z"),
        ("2025-12-07T14:60:00Z", "2025-12-07T14:60:00Z"),
        ("2025-12-07T14:00:00+24:00", "2025-12-07T14:00:00+24:00"),
        ("2025-12-07T14:00:00+23:59", "2025-12-07"),
        ("2025-12-07T14:00:00-00:00", "2025-12-07"),
        ("2025-12-07T14:00:00.Z", "2025-12-07T14:00:00.Z"),
        ("2025-02-29T14:00:00Z", "2025-02-29T14:00:00Z"),
        ("2024-02-29T14:00:00Z", "2024-02-29"),
        ("2025-13-01T14:00:00Z", "2025-13-01T14:00:00Z"),
        ("2025-12-07T14:00:00\u{2212}01:00", "2025-12-07"),
        ("2025-12-07T14:00:00Z ", "2025-12-07"),
        ("2025-12-07 14:00:00+01:00", "2025-12-07"),
        ("Thu, 21 Aug 2025 12:34:56 +0000 (oops", "Thu, 21 Aug 2025"),
        ("Thu, 21 Aug 2025 12:34:56 +0000 (a\\) b)", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 +0000 ()x", "Thu, 21 Aug 2025"),
        ("Thu, 21 Aug 2025 12:34 GMT", "2025-08-21"),
        ("Thu, 21 Aug 2025 1:34:56 +0000", "Thu, 21 Aug 2025 1:34:56"),
        ("Thu, 21 Aug 2025 12:34:5 +0000", "Thu, 21 Aug 2025 12:34:5"),
        ("Thu , 21 Aug 2025 12:34:56 +0000", "Thu , 21 Aug 2025"),
        ("Thu, 21 Aug 2025 12:34:56 +0000(UTC)", "2025-08-21"),
        ("01 Jan 0654 00:00:00 +0000", "0654-01-01"),
        ("0001-01-01T00:00:00Z", "0001-01-01"),
        ("0654-03-01T00:00:00+01:00", "0654-03-01"),
        ("Thu, 21 Aug 2025 12:34:56 +0000 (UTC)  ", "2025-08-21"),
        ("1 Jan 50 00:00:00 +0000", "1950-01-01"),
        ("1 Jan 049 00:00:00 +0000", "1949-01-01"),
        ("0000-01-01T00:00:00Z", "0000-01-01"),
        ("0000-01-01", "0000-01-01"),
        ("-0001-01-01T00:00:00", "-0001-01-01"),
        ("Mon, 30 Jun 2025 10:00:00 +0000", "2025-06-30"),
        ("Thu, 21 Aug 2025 12:00:00 +0000", "2025-08-21"),
        ("Tue, 01 Jul 2025 10:00:00 +0000", "2025-07-01"),
        ("2026-01-01T00:00:00Z", "2026-01-01"),
        ("2026-07-01T00:00:00Z", "2026-07-01"),
        ("2026-07-01T12:00:00Z", "2026-07-01"),
        ("2026-07-02T00:00:00Z", "2026-07-02"),
        ("", ""),
        ("Thu, 21 Aug 50 12:34:56 +0000", "Thu, 21 Aug 50"),
        ("Thu, 21 Aug 2025 12:34:56 +0000(UTC)(x)", "2025-08-21"),
        ("Thu,\u{a0}21 Aug 2025 12:34:56 +0000", "2025-08-21"),
        ("Thu,\u{2003}21 Aug 2025 12:34:56 +0000", "2025-08-21"),
        ("Thu,\u{202f}21 Aug 2025 12:34:56 +0000", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56\u{a0}+0000", "2025-08-21"),
        ("Thu, 21\u{a0}Aug 2025", "2025-08-21"),
        ("Thu, 21 Aug 2025\u{a0}12:34:56", "2025-08-21"),
        ("2025-12-07\u{a0}14:00:00Z", "2025-12-07\u{a0}14:00:00Z"),
        ("2025- 12-07", "2025- 12-07"),
        ("2025-\u{a0}12-07", "2025-\u{a0}12-07"),
        ("2025-12- 7", "2025-12- 7"),
        ("2025-12-07T 14:00:00", "2025-12-07"),
        ("21 Aug  2025", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34:56 +0000 (\u{a0})", "2025-08-21"),
        ("+\u{a0}2025-05-15T03:55:12", "+\u{a0}2025-05-15T03:55:12"),
        (
            "+\u{2003}2025-05-15T03:55:12",
            "+\u{2003}2025-05-15T03:55:12",
        ),
        (
            "+\u{202f}2025-05-15T03:55:12",
            "+\u{202f}2025-05-15T03:55:12",
        ),
        ("+ 2025-05-15T03:55:12", "+ 2025-05-15T03:55:12"),
        ("-\u{a0}0001-01-01", "-\u{a0}0001-01-01"),
        ("+2025-05-15T03:55:12", "2025-05-15"),
        ("+2025-05-15", "+2025-05-15"),
        ("-0001-01-01", "-0001-01-01"),
        ("+ 2025-05-15", "+ 2025-05-15"),
        ("21 Aug +2025", "2025-08-21"),
        ("21 Aug -0001 00:00:00", "-0001-08-21"),
        ("30 Dec 9999 21:59:59 +0000", "9999-12-30"),
        ("9999-12-30T21:59:59Z", "9999-12-30"),
        ("-9999-01-01T00:00:00", "-9999-01-01"),
        ("-9999-01-01", "-9999-01-01"),
        // Round-1 review rows (W10-I1-1..3), captured from chrono 0.4.45 at 2d3f14d:
        // RFC 2822 time whitespace, zero-padded years and signed-year gaps.
        ("Thu, 21 Aug 2025 12 :34:56 +0000", "2025-08-21"),
        ("Thu, 21 Aug 2025 12: 34:56 +0000", "2025-08-21"),
        ("Thu, 21 Aug 2025 12 : 34:56 +0000", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:34 :56 +0000", "2025-08-21"),
        (
            "Thu, 21 Aug 2025 12:34: 56 +0000",
            "Thu, 21 Aug 2025 12:34: 56",
        ),
        ("Thu, 21 Aug 2025 12 : 34 :56 +0000", "2025-08-21"),
        (
            "Thu, 21 Aug 2025 12:34 : 56 +0000",
            "Thu, 21 Aug 2025 12:34 : 56",
        ),
        ("Thu, 21 Aug 2025 12 :34 +0000", "2025-08-21"),
        ("Thu, 21 Aug 2025 12: 34 +0000", "2025-08-21"),
        ("Thu, 21 Aug 2025 12 : 34 +0000", "2025-08-21"),
        ("Thu, 21 Aug 2025 12\t:34:56 +0000", "2025-08-21"),
        (
            "Thu, 21 Aug 2025 12\u{a0}:\u{a0}34\u{a0}:56 +0000",
            "2025-08-21",
        ),
        ("Thu, 21 Aug 2025 12\u{2003}:34:56 +0000", "2025-08-21"),
        ("Thu, 21 Aug 2025 12:\u{202f}34:56 +0000", "2025-08-21"),
        (
            "Thu, 21 Aug 2025 12:34\u{a0}:\u{a0}56 +0000",
            "Thu, 21 Aug 2025 12:34\u{a0}:\u{a0}56",
        ),
        (
            "Thu, 21 Aug 2025 12:34:\t56 +0000",
            "Thu, 21 Aug 2025 12:34:\t56",
        ),
        ("Thu, 21 Aug 2025 12 :34 :56 GMT", "2025-08-21"),
        ("21 Aug 2025 12 :34:56 +0000", "2025-08-21"),
        (
            "Thu, 21 Aug 2025 12 :34:5 +0000",
            "Thu, 21 Aug 2025 12 :34:5",
        ),
        (
            "Thu, 21 Aug 2025 1 2:34:56 +0000",
            "Thu, 21 Aug 2025 1 2:34:56",
        ),
        (
            "Thu, 21 Aug 2025 12:3 4:56 +0000",
            "Thu, 21 Aug 2025 12:3 4:56",
        ),
        (
            "Thu, 21 Aug 2025 12 :34:56+0000",
            "Thu, 21 Aug 2025 12 :34:56+0000",
        ),
        (
            "Thu, 21 Aug 2025 12:34:56:00 +0000",
            "Thu, 21 Aug 2025 12:34:56:00",
        ),
        ("Thu, 21 Aug 2025 12 :34 :56 +0000 (UTC)", "2025-08-21"),
        (
            "Thu, 21 Aug 2025 12::34:56 +0000",
            "Thu, 21 Aug 2025 12::34:56",
        ),
        (
            "Thu, 21 Aug 2025 12 :34 : +0000",
            "Thu, 21 Aug 2025 12 :34 :",
        ),
        (
            "Thu, 21 Aug 2025 24 :00:00 +0000",
            "Thu, 21 Aug 2025 24 :00:00",
        ),
        ("Thu, 21 Aug 02025 12:34:56 +0000", "2025-08-21"),
        ("21 Aug 00049 12:34:56 +0000", "0049-08-21"),
        ("21 Aug 00025 12:34:56 +0000", "0025-08-21"),
        ("21 Aug 000025 12:34:56 +0000", "0025-08-21"),
        ("21 Aug 0025 12:34:56 +0000", "0025-08-21"),
        ("21 Aug 025 12:34:56 +0000", "1925-08-21"),
        ("21 Aug 0000 12:34:56 +0000", "0000-08-21"),
        ("21 Aug 00000 12:34:56 +0000", "0000-08-21"),
        ("21 Aug 09999 12:34:56 +0000", "9999-08-21"),
        ("Sat, 21 Aug 01999 12:34:56 +0000", "1999-08-21"),
        ("Thu, 21 Aug 02025 12:34 GMT", "2025-08-21"),
        ("Thu, 21 Aug 0002025 12:34:56 +0000", "2025-08-21"),
        (
            "21 Aug 99999999999999999999 12:34:56 +0000",
            "21 Aug 99999999999999999999",
        ),
        ("21 Aug 00 12:34:56 +0000", "2000-08-21"),
        ("21 Aug 000 12:34:56 +0000", "1900-08-21"),
        ("Fri, 21 Aug 02025 12:34:56 +0000", "Fri, 21 Aug 02025"),
        ("21 Aug 2 12:34:56 +0000", "21 Aug 2"),
        ("21 Aug + 2025", "21 Aug"),
        ("21 Aug + 2025 12:34:56", "21 Aug"),
        ("21 Aug +\u{a0}2025 12:34:56", "21 Aug"),
        ("Thu, 21 Aug + 2025 12:34:56", "Thu, 21 Aug"),
        ("21 Aug - 0001", "21 Aug - 0001"),
        ("21 Aug -\u{2003}0001 00:00:00", "21 Aug -\u{2003}0001"),
        ("Thu, 21 Aug +2025", "2025-08-21"),
        ("21 Aug +2025 12:34:56", "2025-08-21"),
        ("21 Aug  +2025", "2025-08-21"),
        ("21 Aug -0001", "-0001-08-21"),
        ("Thu, 21 Aug + 2025 12:34:56 +0000", "Thu, 21 Aug + 2025"),
        ("21 Aug \u{a0}+2025", "2025-08-21"),
        ("21 Aug +\t2025", "21 Aug"),
        ("Thu, 21 Aug - 2025 12:34:56", "Thu, 21 Aug - 2025"),
        ("21 Aug 2025 12: 34: 56", "2025-08-21"),
        ("21 Aug 2025 12 :34:56", "21 Aug 2025 12 :34:56"),
        ("21 Aug -2025 12:34:56", "-2025-08-21"),
    ];

    /// Boundary rows (OPEN-3): `(input, output)` captured from chrono 0.4.45.
    const FEED_DATE_OUT_OF_RANGE_CHRONO: &[(&str, &str)] = &[
        ("9999-12-31", "9999-12-31"),
        ("9999-12-31T23:59:59Z", "9999-12-31"),
        ("9999-12-31T00:00:00", "9999-12-31"),
        ("31 Dec 9999 00:00:00 +0000", "9999-12-31"),
        ("Fri, 31 Dec 9999", "9999-12-31"),
        ("21 Aug 99999 00:00:00 +0000", "+99999-08-21"),
        ("-10000-01-01", "-10000-01-01"),
        ("-10000-01-01T00:00:00", "-10000-01-01"),
        ("10000-01-01", "10000-01-01"),
        ("10000-01-01T00:00:00Z", "10000-01-01T00:00:00Z"),
        ("+10000-01-01T00:00:00", "+10000-01-01"),
        ("21 Aug 10000", "21 Aug 10000"),
        ("21 Aug 10000 12:00:00", "21 Aug 10000"),
        ("31 Dec 9999 23:59:59 -2359", "9999-12-31"),
        ("-9999-01-01T00:00:00Z", "-9999-01-01T00:00:00Z"),
        ("01 Jan -9999 00:00:00", "-9999-01-01"),
    ];

    /// Boundary rows (OPEN-3, "accept"): `(input, output)` of the jiff implementation,
    /// in `FEED_DATE_OUT_OF_RANGE_CHRONO` order.
    const FEED_DATE_OUT_OF_RANGE_JIFF: &[(&str, &str)] = &[
        ("9999-12-31", "9999-12-31"),
        ("9999-12-31T23:59:59Z", "9999-12-31"),
        ("9999-12-31T00:00:00", "9999-12-31"),
        ("31 Dec 9999 00:00:00 +0000", "31 Dec 9999"),
        ("Fri, 31 Dec 9999", "9999-12-31"),
        ("21 Aug 99999 00:00:00 +0000", "21 Aug 99999"),
        ("-10000-01-01", "-10000-01-01"),
        ("-10000-01-01T00:00:00", "-10000-01-01T00:00:00"),
        ("10000-01-01", "10000-01-01"),
        ("10000-01-01T00:00:00Z", "10000-01-01T00:00:00Z"),
        ("+10000-01-01T00:00:00", "+10000-01-01T00:00:00"),
        ("21 Aug 10000", "21 Aug 10000"),
        ("21 Aug 10000 12:00:00", "21 Aug 10000"),
        ("31 Dec 9999 23:59:59 -2359", "31 Dec 9999 23:59:59 -2359"),
        ("-9999-01-01T00:00:00Z", "-9999-01-01T00:00:00Z"),
        ("01 Jan -9999 00:00:00", "-9999-01-01"),
    ];

    /// What: Collect every row whose output differs from its expected value.
    ///
    /// Inputs:
    /// - `rows`: `(input, expected)` pairs.
    ///
    /// Output:
    /// - `(input, expected, actual)` for each mismatch.
    ///
    /// Details:
    /// - Collecting instead of asserting per row shows all differences in one run.
    fn mismatches<'a>(rows: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str, String)> {
        rows.iter()
            .filter_map(|&(input, expected)| {
                let actual = normalize_feed_date(input);
                (actual != expected).then_some((input, expected, actual))
            })
            .collect()
    }

    #[test]
    /// What: Feed dates normalize exactly as chrono 0.4.45 did.
    ///
    /// Inputs:
    /// - `FEED_DATE_GOLDEN`: real feed dates, accepted and rejected RFC 2822 and
    ///   RFC 3339 forms, naive and partial forms, fallbacks, SOL-01 inputs and
    ///   Unicode whitespace.
    ///
    /// Output:
    /// - No mismatches.
    ///
    /// Details:
    /// - Expected values come from the 0.3.0 code, not from the implementation under test.
    fn feed_dates_match_chrono_golden() {
        let mismatches = mismatches(FEED_DATE_GOLDEN);
        assert!(mismatches.is_empty(), "{mismatches:#?}");
    }

    #[test]
    /// What: Boundary dates follow the OPEN-3 "accept the narrowing" decision.
    ///
    /// Inputs:
    /// - `FEED_DATE_OUT_OF_RANGE_CHRONO` (0.3.0 values, unchanged since capture)
    ///   and `FEED_DATE_OUT_OF_RANGE_JIFF` (same inputs, same order).
    ///
    /// Output:
    /// - Output equals the jiff column for every row.
    ///
    /// Details:
    /// - Rows whose two columns differ are the documented "Changed" set: years
    ///   outside −9999..=9999, and RFC 2822 instants after `9999-12-30T22:00:00Z`,
    ///   now fall back to string stripping.
    fn out_of_range_dates_changed() {
        assert_eq!(
            FEED_DATE_OUT_OF_RANGE_CHRONO.len(),
            FEED_DATE_OUT_OF_RANGE_JIFF.len()
        );
        for (chrono_row, jiff_row) in FEED_DATE_OUT_OF_RANGE_CHRONO
            .iter()
            .zip(FEED_DATE_OUT_OF_RANGE_JIFF)
        {
            assert_eq!(chrono_row.0, jiff_row.0, "tables out of order");
        }
        let mismatches = mismatches(FEED_DATE_OUT_OF_RANGE_JIFF);
        assert!(mismatches.is_empty(), "{mismatches:#?}");
    }

    #[test]
    /// What: Dates survive the public RSS and Atom parsers unchanged.
    ///
    /// Inputs:
    /// - Two RSS items (`+0000` and a no-break space after the weekday), one with
    ///   an undecoded `&#160;` entity, and one Atom entry with microseconds.
    ///
    /// Output:
    /// - Exact `date` fields captured from chrono 0.4.45.
    ///
    /// Details:
    /// - Pacsea sorts and filters on these strings.
    fn feed_parsers_keep_dates() {
        let rss = "<rss><channel>\
            <item><title>a</title><link>https://archlinux.org/news/a/</link>\
            <pubDate>Mon, 04 Aug 2025 09:00:00 +0000</pubDate></item>\
            <item><title>b</title><link>https://archlinux.org/news/b/</link>\
            <pubDate>Thu,\u{a0}21 Aug 2025 12:34:56 +0000</pubDate></item>\
            <item><title>c</title><link>https://archlinux.org/news/c/</link>\
            <pubDate>Thu,&#160;21 Aug 2025 12:34:56 +0000</pubDate></item>\
            </channel></rss>";
        let dates: Vec<_> = parse_arch_news_rss(rss, 10, None)
            .into_iter()
            .map(|item| item.date)
            .collect();
        assert_eq!(dates, ["2025-08-04", "2025-08-21", "Thu,&#160;21 Aug 2025"]);

        let atom = "<entry><title>[ASA-1] x: y</title>\
            <link href=\"https://security.archlinux.org/ASA-1\"/>\
            <updated>2025-05-18T23:32:35.759771+00:00</updated></entry>";
        let advisories = parse_advisories_atom(atom, 10, None);
        assert_eq!(advisories.len(), 1);
        assert_eq!(advisories[0].date, "2025-05-18");
    }

    #[test]
    /// What: Round-1 review dates survive the public RSS parser as chrono left them.
    ///
    /// Inputs:
    /// - RSS items whose `pubDate` has a space before the first time colon,
    ///   a zero-padded year, and a signed year followed by a space.
    ///
    /// Output:
    /// - `2025-08-21`, `2025-08-21` and `21 Aug`, captured from chrono 0.4.45.
    ///
    /// Details:
    /// - W10-I1-1, W10-I1-2 and W10-I1-3; Pacsea sorts and filters on these strings.
    fn rss_parser_keeps_review_round1_dates() {
        let rss = "<rss><channel>\
            <item><title>a</title><link>https://archlinux.org/news/a/</link>\
            <pubDate>Thu, 21 Aug 2025 12 :34:56 +0000</pubDate></item>\
            <item><title>b</title><link>https://archlinux.org/news/b/</link>\
            <pubDate>Thu, 21 Aug 02025 12:34:56 +0000</pubDate></item>\
            <item><title>c</title><link>https://archlinux.org/news/c/</link>\
            <pubDate>21 Aug + 2025</pubDate></item>\
            </channel></rss>";
        let dates: Vec<_> = parse_arch_news_rss(rss, 10, None)
            .into_iter()
            .map(|item| item.date)
            .collect();
        assert_eq!(dates, ["2025-08-21", "2025-08-21", "21 Aug"]);
    }
}
