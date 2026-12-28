//! AUR package comments fetching via web scraping.

use crate::aur::validation::validate_package_name;
use crate::cache::cache_key_comments;
use crate::client::{
    ArchClient, extract_retry_after, is_archlinux_url, note_archlinux_request_start,
    rate_limit_archlinux, record_archlinux_response, retry_archlinux_with_policy,
};
use crate::date_format::{ascii_whitespace, format_ymd, signed_year_has_gap};
use crate::error::{ArchToolkitError, Result};
use crate::types::AurComment;
use jiff::{Timestamp, civil, tz::TimeZone};
use reqwest::Client as ReqwestClient;
use reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, HeaderMap, HeaderValue};
use scraper::{ElementRef, Html, Selector};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::LazyLock;
use tracing::debug;

/// Maximum accepted AUR comments response body size in bytes.
const MAX_AUR_COMMENTS_RESPONSE_BYTES: usize = 10 * 1024 * 1024;

/// Context for extracting comment data from HTML elements.
struct CommentExtractionContext<'a> {
    /// Selector for date elements
    date_selector: &'a Selector,
    /// Package name for URL construction
    pkgname: &'a str,
    /// Precomputed package page base URL (`https://aur.archlinux.org/packages/<pkgname>`).
    base_url: String,
    /// Local time zone for comment dates, read once per page
    local_zone: &'a LocalZone,
}

/// What: Local time zone used to display AUR comment dates.
///
/// Inputs:
/// - Built by `LocalZone::from_environment` from `TZ` and `/etc/localtime`;
///   tests build it directly with a fixed zone.
///
/// Output:
/// - `zone` converts UTC comment instants to local civil time; `tz_env`
///   feeds the short-name rule of `timezone_label`.
///
/// Details:
/// - `zone` is jiff's system zone (`TimeZone::try_system`, which honours `TZ`),
///   else the `TZif` data of `/etc/localtime`, else UTC; see `resolve_zone`.
/// - `tz_env` keeps the raw `TZ` text even when `zone` came from a fallback,
///   because 0.3.0 labelled dates from `TZ` alone.
/// - Read once per comments page so every comment uses the same zone.
struct LocalZone {
    /// Zone from `TZ`, else `/etc/localtime`, else UTC
    zone: TimeZone,
    /// Raw `TZ` value, used for the short-name label rule
    tz_env: Option<String>,
}

impl LocalZone {
    /// What: Read the local time zone the way chrono's `Local` did.
    ///
    /// Inputs:
    /// - None (reads `TZ` and `/etc/localtime`).
    ///
    /// Output:
    /// - The resolved zone and the raw `TZ` value.
    ///
    /// Details:
    /// - chrono fell back to `/etc/localtime` for an invalid `TZ`; jiff's
    ///   `TimeZone::system()` falls back to UTC, so `resolve_zone` restores
    ///   the chrono order.
    fn from_environment() -> Self {
        Self {
            zone: resolve_zone(TimeZone::try_system(), || std::fs::read("/etc/localtime")),
            tz_env: std::env::var("TZ").ok(),
        }
    }
}

/// What: Pick the local zone: system zone, else `/etc/localtime`, else UTC.
///
/// Inputs:
/// - `system`: Result of `TimeZone::try_system()`.
/// - `read_localtime`: Reads the `TZif` bytes of `/etc/localtime`.
///
/// Output:
/// - The first zone that could be built.
///
/// Details:
/// - A seam so tests can force the fallback with a fixture instead of the host zone.
fn resolve_zone(
    system: std::result::Result<TimeZone, jiff::Error>,
    read_localtime: impl FnOnce() -> io::Result<Vec<u8>>,
) -> TimeZone {
    let system_error = match system {
        Ok(zone) => return zone,
        Err(error) => error,
    };
    debug!(error = %system_error, "system time zone unavailable, trying /etc/localtime");
    read_localtime()
        .ok()
        .and_then(|bytes| TimeZone::tzif("Local", &bytes).ok())
        .unwrap_or(TimeZone::UTC)
}

/// What: Fetch AUR package comments by scraping the AUR package page.
///
/// Inputs:
/// - `client`: `ArchClient` to use for requests.
/// - `pkgname`: Package name to fetch comments for.
///
/// Output:
/// - `Result<Vec<AurComment>>` with parsed comments sorted by date (latest first); `Err` on failure.
///
/// Details:
/// - Fetches HTML from `https://aur.archlinux.org/packages/<pkgname>`
/// - Uses `scraper` to parse HTML and extract comment elements
/// - Parses dates to Unix timestamps for sorting
/// - Sorts comments by date descending (latest first)
/// - Marks comments under the "Pinned Comments" heading, before "Latest Comments", as pinned
/// - Uses retry policy if enabled for comments operations.
/// - Checks cache before making network request if caching is enabled.
///
/// # Errors
/// - Returns `Err(ArchToolkitError::Network)` if the HTTP request fails
/// - Returns `Err(ArchToolkitError::InvalidInput)` if the URL is not from archlinux.org
/// - Returns `Err(ArchToolkitError::Parse)` if HTML parsing fails
/// - Returns `Err(ArchToolkitError::EmptyInput)` if package name is empty and strict mode is enabled
/// - Returns `Err(ArchToolkitError::InvalidPackageName)` if package name is invalid
/// - Returns `Err(ArchToolkitError::InputTooLong)` if package name exceeds maximum length
pub async fn comments(client: &ArchClient, pkgname: &str) -> Result<Vec<AurComment>> {
    // Validate input
    let validation_config = client.validation_config();
    validate_package_name(pkgname, Some(validation_config))?;
    // Check cache if enabled
    if let Some(cache_config) = client.cache_config()
        && cache_config.enable_comments
        && let Some(cache) = client.cache()
    {
        let cache_key = cache_key_comments(pkgname);
        if let Some(cached) = cache.get::<Vec<AurComment>>(&cache_key) {
            debug!(pkgname = %pkgname, "cache hit for comments");
            return Ok(cached);
        }
    }

    let url = format!("https://aur.archlinux.org/packages/{pkgname}");

    debug!(pkgname = %pkgname, url = %url, "fetching AUR comments");

    // Apply rate limiting for archlinux.org
    let permit = if is_archlinux_url(&url) {
        rate_limit_archlinux().await
    } else {
        return Err(ArchToolkitError::InvalidInput(format!(
            "Unexpected URL domain: {url}"
        )));
    };

    let retry_policy = client.retry_policy();
    let http_client = client.http_client();

    // Wrap the request in retry logic if enabled
    let html_text = if retry_policy.enabled && retry_policy.retry_comments {
        retry_archlinux_with_policy(retry_policy, "comments", pkgname, || async {
            perform_comments_request(http_client, &url, pkgname).await
        })
        .await?
    } else {
        perform_comments_request(http_client, &url, pkgname).await?
    };
    // The permit only serializes HTTP requests; release it before parsing and cache I/O.
    drop(permit);

    // Parse HTML
    let result = parse_comments_html(&html_text, pkgname)?;

    // Store in cache if enabled
    if let Some(cache_config) = client.cache_config()
        && cache_config.enable_comments
        && let Some(cache) = client.cache()
    {
        let cache_key = cache_key_comments(pkgname);
        let _ = cache.set(&cache_key, &result, cache_config.comments_ttl);
    }

    Ok(result)
}

/// What: Perform the actual comments request without retry logic.
///
/// Inputs:
/// - `client`: HTTP client to use for requests.
/// - `url`: URL to request.
/// - `pkgname`: Package name retained in every operation error.
///
/// Output:
/// - `Result<String>` containing HTML text, or an error.
///
/// Details:
/// - Internal helper function that performs the HTTP request
/// - Used by both retry and non-retry code paths
async fn perform_comments_request(
    client: &ReqwestClient,
    url: &str,
    pkgname: &str,
) -> Result<String> {
    // Create request with browser-like headers
    let mut headers = HeaderMap::new();
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
    );
    headers.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.5"));

    note_archlinux_request_start();
    let response = match client.get(url).headers(headers).send().await {
        Ok(resp) => resp,
        Err(e) => {
            debug!(error = %e, pkgname = %pkgname, "AUR comments request failed");
            return Err(ArchToolkitError::comments_failed(pkgname, e));
        }
    };

    // error_for_status() consumes the response, so read Retry-After first.
    let retry_after = extract_retry_after(&response);
    record_archlinux_response(response.status(), retry_after);

    let response = match response.error_for_status() {
        Ok(resp) => resp,
        Err(e) => {
            debug!(error = %e, pkgname = %pkgname, "AUR comments returned non-success status");
            return Err(ArchToolkitError::comments_failed(pkgname, e));
        }
    };

    let resource_label = format!("AUR comments for package '{pkgname}'");
    crate::http::read_bounded_response_text(
        response,
        MAX_AUR_COMMENTS_RESPONSE_BYTES,
        &resource_label,
        |error| ArchToolkitError::comments_failed(pkgname, error),
    )
    .await
}

/// What: Section of the comments page a comment header belongs to.
///
/// Inputs:
/// - None (value type).
///
/// Output:
/// - Used to decide `AurComment::pinned`.
///
/// Details:
/// - `Unsectioned` covers headers before any recognized section heading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommentSection {
    /// Before any recognized section heading.
    Unsectioned,
    /// After a "Pinned Comments" heading.
    Pinned,
    /// After a "Latest Comments" heading.
    Latest,
}

/// Compiled static page-level selectors cached across calls.
static PAGE_SELECTORS: LazyLock<std::result::Result<CommentSelectors, (&'static str, String)>> =
    LazyLock::new(|| {
        let compile = |kind: &'static str, css: &str| {
            Selector::parse(css).map_err(|error| (kind, error.to_string()))
        };
        Ok(CommentSelectors {
            header: compile("header", "h4.comment-header")?,
            date: compile("date", "a.date")?,
            content: compile("content", "div.article-content")?,
        })
    });

/// Compiled static formatting selectors cached across paragraphs and calls.
struct FormatSelectors {
    /// `p`
    p: Option<Selector>,
    /// `pre`
    pre: Option<Selector>,
    /// `a`
    a: Option<Selector>,
    /// `strong, b`
    strong: Option<Selector>,
    /// `em, i`
    em: Option<Selector>,
    /// `code`
    code: Option<Selector>,
}

/// Cached formatting selectors for `html_to_formatted_text` and `format_text_node`.
static FORMAT_SELECTORS: LazyLock<FormatSelectors> = LazyLock::new(|| FormatSelectors {
    p: Selector::parse("p").ok(),
    pre: Selector::parse("pre").ok(),
    a: Selector::parse("a").ok(),
    strong: Selector::parse("strong, b").ok(),
    em: Selector::parse("em, i").ok(),
    code: Selector::parse("code").ok(),
});

/// What: Compiled selectors used while parsing a comments page.
///
/// Inputs:
/// - Built once inside `PAGE_SELECTORS`.
///
/// Output:
/// - Selectors shared by the page walk and the per-comment extraction.
///
/// Details:
/// - Cached globally so parsing a comments page never re-compiles static CSS selectors.
struct CommentSelectors {
    /// `h4.comment-header`
    header: Selector,
    /// `a.date`
    date: Selector,
    /// `div.article-content`
    content: Selector,
}

/// What: Everything `parse_comments_html` needs from one document walk.
///
/// Inputs:
/// - Built by `index_comment_page`.
///
/// Output:
/// - Headers in document order with their section, content divs by comment id, and
///   which section headings exist.
///
/// Details:
/// - `contents` keys strip the trailing `"-content"` suffix so comment header ids look up
///   directly without allocating `format!("{id}-content")`.
/// - `contents` keeps the first div for a duplicated id (matches the old
///   `select(..).next()` behavior).
struct CommentPageIndex<'a> {
    /// Comment headers in tree order with the section they sit in.
    headers: Vec<(ElementRef<'a>, CommentSection)>,
    /// Content divs keyed by their `comment-<n>` prefix (stripped of `-content`).
    contents: HashMap<&'a str, ElementRef<'a>>,
    /// Whether a "Pinned Comments" section heading exists.
    has_pinned_heading: bool,
    /// Whether a "Latest Comments" section heading exists.
    has_latest_heading: bool,
}

/// What: Return the cached selectors needed to parse a comments page.
///
/// Inputs:
/// - `pkgname`: Package name for error context.
///
/// Output:
/// - `Ok(&'static CommentSelectors)`, or `Err(ArchToolkitError::Parse)` naming the selector.
///
/// Details:
/// - The selectors are constants compiled once via `LazyLock`.
fn comment_selectors(pkgname: &str) -> Result<&'static CommentSelectors> {
    PAGE_SELECTORS.as_ref().map_err(|(kind, error)| {
        ArchToolkitError::Parse(format!(
            "failed to parse AUR comments for package '{pkgname}' {kind} selector: {error}"
        ))
    })
}

/// What: Classify a heading's text as a comments section title.
///
/// Inputs:
/// - `text`: Heading text.
///
/// Output:
/// - `Some(Pinned)` / `Some(Latest)` for section titles, otherwise `None`.
///
/// Details:
/// - Trimmed, ASCII-case-insensitive `contains`; "pinned comments" wins when
///   both phrases appear.
fn section_heading_kind(text: &str) -> Option<CommentSection> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.contains("pinned comments") {
        Some(CommentSection::Pinned)
    } else if lower.contains("latest comments") {
        Some(CommentSection::Latest)
    } else {
        None
    }
}

/// What: Decide whether an element is a comments section heading.
///
/// Inputs:
/// - `element`: Element matched by the walk selector.
/// - `selectors`: Compiled page selectors.
///
/// Output:
/// - The section the heading starts, or `None`.
///
/// Details:
/// - Only `h2`/`h3`/`h4` count, and never one inside a comment body, so a
///   markdown heading in a comment cannot switch sections.
fn heading_section(
    element: ElementRef<'_>,
    selectors: &CommentSelectors,
) -> Option<CommentSection> {
    if !matches!(element.value().name(), "h2" | "h3" | "h4") {
        return None;
    }
    let inside_content = element
        .ancestors()
        .filter_map(ElementRef::wrap)
        .any(|ancestor| selectors.content.matches(&ancestor));
    if inside_content {
        return None;
    }
    section_heading_kind(&element.text().collect::<String>())
}

/// What: Return the `comment-<n>` prefix of a comment content div id.
///
/// Inputs:
/// - `element`: Candidate `div` element.
///
/// Output:
/// - `Some("comment-<n>")` for a `div` whose id is `comment-…-content`, otherwise `None`.
///
/// Details:
/// - Stripping `"-content"` here avoids allocating `format!("{id}-content")` per comment.
fn content_div_comment_id(element: ElementRef<'_>) -> Option<&str> {
    element
        .value()
        .id()
        .filter(|id| id.starts_with("comment-"))
        .and_then(|id| id.strip_suffix("-content"))
}

/// What: Walk the parsed page once and index headers, sections and contents.
///
/// Inputs:
/// - `document`: Parsed comments page.
/// - `selectors`: Compiled page selectors.
///
/// Output:
/// - `CommentPageIndex` with headers in tree order and their sections.
///
/// Details:
/// - Uses `tree.root().descendants()` (tree preorder). `Html::select` iterates
///   in node insertion order, which differs from tree order after HTML table
///   repair moves a node before an existing sibling.
/// - Dispatches by element tag name directly instead of running a compound CSS
///   selector over every element in the document.
/// - A comment header is never treated as a section heading.
fn index_comment_page<'a>(
    document: &'a Html,
    selectors: &CommentSelectors,
) -> CommentPageIndex<'a> {
    let mut index = CommentPageIndex {
        headers: Vec::new(),
        contents: HashMap::new(),
        has_pinned_heading: false,
        has_latest_heading: false,
    };
    let mut section = CommentSection::Unsectioned;
    for element in document
        .tree
        .root()
        .descendants()
        .filter_map(ElementRef::wrap)
    {
        match element.value().name() {
            "div" => {
                if let Some(id) = content_div_comment_id(element) {
                    index.contents.entry(id).or_insert(element);
                }
            }
            "h4" => {
                if selectors.header.matches(&element) {
                    index.headers.push((element, section));
                } else if let Some(kind) = heading_section(element, selectors) {
                    section = kind;
                    index.has_pinned_heading |= kind == CommentSection::Pinned;
                    index.has_latest_heading |= kind == CommentSection::Latest;
                }
            }
            "h2" | "h3" => {
                if let Some(kind) = heading_section(element, selectors) {
                    section = kind;
                    index.has_pinned_heading |= kind == CommentSection::Pinned;
                    index.has_latest_heading |= kind == CommentSection::Latest;
                }
            }
            _ => {}
        }
    }
    index
}

/// What: Parse HTML and extract comments.
///
/// Inputs:
/// - `html_text`: HTML text to parse.
/// - `pkgname`: Package name for context.
///
/// Output:
/// - `Result<Vec<AurComment>>` with parsed comments.
///
/// Details:
/// - Internal helper function that parses HTML and extracts comments
/// - Separated from request logic for reuse
/// - Pinned status comes from the section heading a header sits under; a
///   comment is pinned only when the page has both a "Pinned Comments" and a
///   "Latest Comments" heading and the header sits under the former.
/// - Duplicate comment ids keep their first occurrence.
fn parse_comments_html(html_text: &str, pkgname: &str) -> Result<Vec<AurComment>> {
    let document = Html::parse_document(html_text);

    // AUR comments structure:
    // - Each comment has an <h4 class="comment-header"> with author and date
    // - The content is in a <div class="article-content"> with id "comment-{id}-content"
    // - Section headings "Pinned Comments" / "Latest Comments" split the page
    let selectors = comment_selectors(pkgname)?;
    let index = index_comment_page(&document, selectors);
    let pinning_enabled = index.has_pinned_heading && index.has_latest_heading;
    let local_zone = LocalZone::from_environment();
    let context = CommentExtractionContext {
        date_selector: &selectors.date,
        pkgname,
        base_url: format!("https://aur.archlinux.org/packages/{pkgname}"),
        local_zone: &local_zone,
    };

    let mut seen_comment_ids = HashSet::with_capacity(index.headers.len());
    let mut comments = Vec::with_capacity(index.headers.len());
    for (header, section) in &index.headers {
        let comment_id = header.value().attr("id");
        if let Some(id) = comment_id
            && !seen_comment_ids.insert(id)
        {
            continue;
        }
        let content_div = comment_id
            .filter(|id| id.starts_with("comment-"))
            .and_then(|id| index.contents.get(id))
            .copied();
        let pinned = pinning_enabled && *section == CommentSection::Pinned;
        if let Some(comment) =
            extract_comment_from_header(header, comment_id, content_div, pinned, &context)
        {
            comments.push(comment);
        }
    }

    Ok(separate_and_sort_comments(comments))
}

/// What: Extract comment data from a header element.
///
/// Inputs:
/// - `header`: Header element containing comment metadata
/// - `comment_id`: Optional comment ID from header attribute
/// - `content_div`: The comment's content div, if one was found
/// - `pinned`: Pinned status decided from the page's section headings
/// - `context`: Extraction context with the date selector and package name
///
/// Output:
/// - `Some(AurComment)` if comment is valid; `None` if empty/invalid
///
/// Details:
/// - Extracts author, date, URL and formatted content
/// - Skips empty comments with unknown authors
fn extract_comment_from_header(
    header: &ElementRef,
    comment_id: Option<&str>,
    content_div: Option<ElementRef>,
    pinned: bool,
    context: &CommentExtractionContext,
) -> Option<AurComment> {
    // Extract the full header text to parse author
    let header_text = header.text().collect::<String>();

    // Extract author: text before " commented on"
    let author = header_text.find(" commented on ").map_or_else(
        || {
            // Fallback: try to find author in links or text nodes
            header_text
                .split_whitespace()
                .next()
                .unwrap_or("Unknown")
                .to_string()
        },
        |pos| header_text[..pos].trim().to_string(),
    );

    // Extract date and URL from <a class="date"> inside the header
    let base_url = context.base_url.as_str();
    let (date_text, date_url) = header.select(context.date_selector).next().map_or_else(
        || (String::new(), None),
        |e| {
            let text = e.text().collect::<String>().trim().to_string();
            let url = e.value().attr("href").map(|href| {
                // Convert relative URLs to absolute
                if href.starts_with("http://") || href.starts_with("https://") {
                    href.to_string()
                } else if href.starts_with('#') {
                    // Fragment-only URL: combine with package page URL
                    format!("{base_url}{href}")
                } else {
                    // Relative path: prepend AUR domain
                    format!("https://aur.archlinux.org{href}")
                }
            });
            (text, url)
        },
    );

    let comment_content = content_div.map_or_else(String::new, html_to_formatted_text);

    // Skip empty comments
    if comment_content.is_empty() && author == "Unknown" {
        return None;
    }

    // Parse standard AUR date once for both timestamp and local display; fall back for
    // other formats or out-of-Timestamp-range dates.
    let (date_timestamp, local_date) = parse_aur_date_pair(&date_text, context.local_zone);
    if date_timestamp.is_none() && !date_text.is_empty() {
        debug!(
            pkgname = %context.pkgname,
            author = %author,
            date_text = %date_text,
            "Failed to parse comment date to timestamp"
        );
    }

    let stable_id = comment_id.map(str::to_string).or_else(|| date_url.clone());
    Some(AurComment {
        id: stable_id,
        author,
        date: local_date,
        date_timestamp,
        date_url,
        content: comment_content,
        pinned,
    })
}

/// What: Separate pinned and regular comments, sort them, and combine.
///
/// Inputs:
/// - `comments`: Vector of all comments
///
/// Output:
/// - Vector with pinned comments first, then regular, both sorted by date descending
///
/// Details:
/// - Separates comments into pinned and regular
/// - Sorts each group by date descending (latest first)
/// - Combines with pinned first
fn separate_and_sort_comments(comments: Vec<AurComment>) -> Vec<AurComment> {
    let (mut pinned_comments, mut regular_comments): (Vec<AurComment>, Vec<AurComment>) =
        comments.into_iter().partition(|c| c.pinned);

    // Sort both groups by date descending
    sort_comments_by_date(&mut pinned_comments);
    sort_comments_by_date(&mut regular_comments);

    // Combine: pinned first, then regular
    pinned_comments.extend(regular_comments);
    pinned_comments
}

/// What: Sort comments by date descending (latest first).
///
/// Inputs:
/// - `comments`: Mutable reference to comments vector to sort
///
/// Output:
/// - Comments are sorted in-place by date descending
///
/// Details:
/// - Uses timestamp for sorting if available
/// - Falls back to string comparison if timestamp is missing
fn sort_comments_by_date(comments: &mut [AurComment]) {
    comments.sort_by(|a, b| {
        match (a.date_timestamp, b.date_timestamp) {
            (Some(ts_a), Some(ts_b)) => ts_b.cmp(&ts_a), // Descending order
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b.date.cmp(&a.date), // Fallback to string comparison
        }
    });
}

/// What: Parse a comment date once into both Unix timestamp and local display text.
///
/// Inputs:
/// - `date_str`: Raw date string from `<a class="date">`.
/// - `local`: Local time zone to convert into.
///
/// Output:
/// - `(date_timestamp, local_date)` matching `(parse_date_to_timestamp, convert_utc_to_local_date)`.
///
/// Details:
/// - Standard AUR dates (`YYYY-MM-DD HH:MM (TZ)`) parse `DateTime::strptime` once instead of twice;
///   all other formats or out-of-range dates fall back to `parse_date_to_timestamp`.
fn parse_aur_date_pair(date_str: &str, local: &LocalZone) -> (Option<i64>, String) {
    let trimmed = date_str.trim();
    if trimmed.is_empty() {
        return (None, String::new());
    }
    if let Some((timestamp, formatted)) = to_local_date_with_timestamp(trimmed, local) {
        return (Some(timestamp), formatted);
    }
    (parse_date_to_timestamp(trimmed), trimmed.to_string())
}

/// What: Convert UTC date string from AUR to local timezone string.
///
/// Inputs:
/// - `utc_date_str`: UTC date string from AUR page (e.g., "2025-05-15 03:55 (UTC)").
/// - `local`: Local time zone to convert into.
///
/// Output:
/// - Local date string formatted as "YYYY-MM-DD HH:MM (TZ)" where TZ is the
///   `TZ` short name or a `UTC±H[:MM]` offset (see `timezone_label`).
/// - Returns the trimmed original string if parsing fails.
///
/// Details:
/// - Parses the date/time before the last `(` as UTC, as chrono 0.4.45 did;
///   the comment-date golden tests pin the output.
#[cfg(test)]
fn convert_utc_to_local_date(utc_date_str: &str, local: &LocalZone) -> String {
    let utc_date_str = utc_date_str.trim();
    to_local_date_with_timestamp(utc_date_str, local)
        .map_or_else(|| utc_date_str.to_string(), |(_, formatted)| formatted)
}

/// What: Parse an AUR `YYYY-MM-DD HH:MM (TZ)` date into `(utc_seconds, local_display)`.
///
/// Inputs:
/// - `utc_date_str`: Trimmed AUR date text.
/// - `local`: Local time zone to convert into.
///
/// Output:
/// - `Some((timestamp, local_display))`, or `None` when the text does not parse or the
///   instant is outside jiff's range.
///
/// Details:
/// - Unicode whitespace is mapped to ASCII spaces and signed years followed by
///   whitespace are rejected, both to match chrono 0.4.45.
fn to_local_date_with_timestamp(utc_date_str: &str, local: &LocalZone) -> Option<(i64, String)> {
    let ascii = ascii_whitespace(utc_date_str);
    let tz_start = ascii.rfind('(')?;
    let date_time_part = ascii[..tz_start].trim();
    if signed_year_has_gap(date_time_part) {
        return None;
    }
    let dt = civil::DateTime::strptime("%Y-%m-%d %H:%M", date_time_part).ok()?;
    let utc = dt.to_zoned_datetime(TimeZone::UTC).ok()?;
    let zoned = utc.timestamp().to_zoned_datetime(local.zone.clone());
    let formatted = format!(
        "{} {:02}:{:02} ({})",
        format_ymd(zoned.date()),
        zoned.hour(),
        zoned.minute(),
        timezone_label(zoned.offset().seconds(), local.tz_env.as_deref())
    );
    Some((utc_seconds(dt), formatted))
}

/// What: Label for the local zone shown after a comment date.
///
/// Inputs:
/// - `offset_seconds`: UTC offset of the converted date in seconds.
/// - `tz_env`: Raw `TZ` value, if set.
///
/// Output:
/// - The `TZ` short name when `TZ` (after the last `/`) is 3-6 uppercase
///   letters or `-` with an alphabetic prefix of at least 3 (e.g. `CET`,
///   `ROK`); otherwise `UTC`, `UTC+2` or `UTC-3:30` from the offset.
///
/// Details:
/// - Real abbreviations such as `CEST` are never produced: chrono 0.4.45's
///   `%Z` printed the numeric offset, so 0.3.0 only ever used these two rules.
fn timezone_label(offset_seconds: i32, tz_env: Option<&str>) -> String {
    if let Some(tz_name) = tz_env.and_then(|tz| tz.rsplit('/').next())
        && tz_name.len() >= 3
        && tz_name.len() <= 6
        && tz_name.chars().all(|c| c.is_uppercase() || c == '-')
    {
        let abbr = tz_name.split('-').next().unwrap_or(tz_name);
        if abbr.len() >= 3 && abbr.chars().all(char::is_alphabetic) {
            return abbr.to_string();
        }
    }

    let hours = offset_seconds / 3600;
    let minutes = (offset_seconds.abs() % 3600) / 60;
    if offset_seconds == 0 {
        "UTC".to_string()
    } else if minutes == 0 {
        format!("UTC{hours:+}")
    } else {
        format!("UTC{hours:+}:{minutes:02}")
    }
}

/// Unix epoch as a civil date-time, for UTC second counts beyond `Timestamp`'s range.
const UNIX_EPOCH: civil::DateTime = civil::date(1970, 1, 1).at(0, 0, 0, 0);

/// What: Seconds since the Unix epoch of a civil date-time read as UTC.
///
/// Inputs:
/// - `dt`: Civil date-time.
///
/// Output:
/// - Signed seconds.
///
/// Details:
/// - Uses civil arithmetic, not `Timestamp`, because `Timestamp` ends before
///   `9999-12-31 23:59 UTC`, which chrono still accepted.
fn utc_seconds(dt: civil::DateTime) -> i64 {
    dt.duration_since(UNIX_EPOCH).as_secs()
}

/// What: Parse a date string to Unix timestamp.
///
/// Inputs:
/// - `date_str`: Date string from AUR page (e.g., "2025-05-15 03:55 (UTC)").
///
/// Output:
/// - `Some(i64)` with Unix timestamp if parsing succeeds; `None` otherwise.
///
/// Details:
/// - Attempts to parse common AUR date formats
/// - AUR uses format: "YYYY-MM-DD HH:MM (TZ)"; the zone text is ignored and
///   the time read as UTC
/// - Also accepts `YYYY-MM-DD HH:MM:SS`, `YYYY-MM-DDTHH:MM:SS`,
///   `YYYY-MM-DDTHH:MM:SS±HH[:]MM` (not `Z`), `YYYY-MM-DD` and Unix seconds
///   between 2000 and 2100
/// - Mirrors chrono 0.4.45 acceptance; the comment-date golden tests pin it
/// - Returns None if parsing fails (will use string comparison for sorting)
fn parse_date_to_timestamp(date_str: &str) -> Option<i64> {
    let date_str = date_str.trim();

    // Skip empty strings early
    if date_str.is_empty() {
        return None;
    }
    let ascii = ascii_whitespace(date_str);
    let year_ok = !signed_year_has_gap(date_str);

    // AUR format: "YYYY-MM-DD HH:MM (UTC)" or "YYYY-MM-DD HH:MM (CEST)" etc.
    if year_ok && let Some(tz_start) = ascii.rfind('(') {
        let date_time_part = ascii[..tz_start].trim();
        for format in ["%Y-%m-%d %H:%M", "%Y-%m-%d %H:%M:%S"] {
            if let Ok(dt) = civil::DateTime::strptime(format, date_time_part) {
                return Some(utc_seconds(dt));
            }
        }
    }

    if year_ok {
        // ISO 8601-like without zone, with space or T separator
        for format in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"] {
            if let Ok(dt) = civil::DateTime::strptime(format, &*ascii) {
                return Some(utc_seconds(dt));
            }
        }

        // ISO 8601 with numeric offset: "YYYY-MM-DDTHH:MM:SS+HH:MM" or "+HHMM"
        if let Some(ts) = parse_numeric_offset_timestamp(&ascii) {
            return Some(ts);
        }

        // Date-only format: "YYYY-MM-DD"
        if let Ok(d) = civil::Date::strptime("%Y-%m-%d", &*ascii) {
            return Some(utc_seconds(d.to_datetime(civil::Time::midnight())));
        }
    }

    // Try Unix timestamp as string
    if let Ok(ts) = date_str.parse::<i64>() {
        // Validate it's a reasonable timestamp (between 2000 and 2100)
        if ts > 946_684_800 && ts < 4_102_444_800 {
            return Some(ts);
        }
    }

    None
}

/// What: Parse `YYYY-MM-DDTHH:MM:SS` followed by a numeric UTC offset.
///
/// Inputs:
/// - `s`: Trimmed date text with Unicode whitespace mapped to ASCII spaces.
///
/// Output:
/// - `Some(unix_seconds)` when chrono 0.4.45's `%Y-%m-%dT%H:%M:%S%z` accepted
///   the text and the instant is in jiff's `Timestamp` range; `None` otherwise.
///
/// Details:
/// - The offset is the text after the last `+`, `-` or U+2212: two hour digits
///   (≤ 23), any run of `:` or whitespace, then exactly two minute digits
///   (first ≤ 5). `Z` and offset seconds are rejected, as chrono did.
/// - Whitespace before the sign is allowed.
/// - U+2212 is a minus only at that offset sign; `compact_numeric_offset`
///   rewrites it there. A U+2212 in the date head stays, so jiff rejects it as
///   chrono did.
fn parse_numeric_offset_timestamp(s: &str) -> Option<i64> {
    let sign_at = s.rfind(['+', '-', '\u{2212}'])?;
    let (head, offset) = s.split_at(sign_at);
    let compact = compact_numeric_offset(offset)?;
    let candidate = format!("{}{compact}", head.trim_end());
    Timestamp::strptime("%Y-%m-%dT%H:%M:%S%z", &candidate)
        .ok()
        .map(Timestamp::as_second)
}

/// What: Rewrite a chrono-style `%z` offset as `±HHMM`.
///
/// Inputs:
/// - `offset`: Text starting at the sign, e.g. `+02:00`, `+0200`, `+02 : 00`.
///
/// Output:
/// - `Some("±HHMM")` when chrono 0.4.45 accepted the offset; `None` otherwise.
///
/// Details:
/// - Hours ≤ 23 and the first minute digit ≤ 5; between hours and minutes any
///   run of `:` or whitespace is allowed (chrono's colon-or-whitespace rule).
/// - A U+2212 sign is written as `-`.
fn compact_numeric_offset(offset: &str) -> Option<String> {
    let mut chars = offset.chars();
    let sign = match chars.next()? {
        '+' => '+',
        '-' | '\u{2212}' => '-',
        _ => return None,
    };
    let rest = chars.as_str();
    let hours = rest.get(..2)?;
    let minutes = rest[2..].trim_start_matches(|c: char| c == ':' || c.is_whitespace());
    let hours_ok = hours.bytes().all(|c| c.is_ascii_digit()) && hours <= "23";
    let minutes_ok = minutes.len() == 2
        && minutes.bytes().all(|c| c.is_ascii_digit())
        && minutes.as_bytes()[0] <= b'5';
    (hours_ok && minutes_ok).then(|| format!("{sign}{hours}{minutes}"))
}

/// What: Convert HTML content to formatted text preserving markdown-like structures.
///
/// Inputs:
/// - `element`: HTML element to parse
///
/// Output:
/// - Formatted text string with markdown-like syntax for bold, italic, code, etc.
///
/// Details:
/// - Converts HTML tags to markdown-like syntax:
///   - `<strong>`, `<b>` → `**text**`
///   - `<em>`, `<i>` → `*text*`
///   - `<code>` → `` `text` ``
///   - `<pre>` → preserves code blocks with triple backticks
///   - `<a>` → preserves links as `[text](url)`
///   - `<p>` → newlines between paragraphs
fn html_to_formatted_text(element: ElementRef) -> String {
    let mut result = String::new();

    // Process paragraphs to preserve structure
    if let Some(ref p_sel) = FORMAT_SELECTORS.p {
        let mut paragraphs = element.select(p_sel).peekable();
        if paragraphs.peek().is_some() {
            for (i, p) in paragraphs.enumerate() {
                if i > 0 {
                    result.push_str("\n\n");
                }
                result.push_str(&format_text_node(&p));
            }
            return result;
        }
    }

    // If no paragraphs, process as a single text node
    format_text_node(&element)
}

/// What: Format a single HTML element to text with markdown-like syntax.
///
/// Inputs:
/// - `element`: HTML element to format.
///
/// Output:
/// - Text with markdown-like syntax for code blocks, links, bold, italic and code.
///
/// Details:
/// - An element without child elements is its own text. A carriage return still takes the
///   full path, because parsing the serialized element turns it into a line feed.
fn format_text_node(element: &ElementRef) -> String {
    let plain = element
        .child_elements()
        .next()
        .is_none()
        .then(|| element.text().collect::<String>())
        .filter(|text| !text.contains('\r'));
    plain
        .unwrap_or_else(|| format_nested_text(element))
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
}

/// What: Text of an element with formatted child elements.
///
/// Inputs:
/// - `element`: HTML element to format.
///
/// Output:
/// - Text in which `<pre>`, `<a>`, `<strong>`, `<em>` and `<code>` became markdown.
///
/// Details:
/// - Replaces the tags in the serialized element and parses the result again.
fn format_nested_text(element: &ElementRef) -> String {
    let selectors = &*FORMAT_SELECTORS;
    let mut result = element.html();

    if let Some(ref pre_sel) = selectors.pre {
        for pre in element.select(pre_sel) {
            let text = pre.text().collect::<String>();
            let pre_html = pre.html();
            let replacement = format!("```\n{}\n```", text.trim());
            result = result.replace(&pre_html, &replacement);
        }
    }

    if let Some(ref a_sel) = selectors.a {
        for link in element.select(a_sel) {
            let text = link.text().collect::<String>().trim().to_string();
            if let Some(href) = link.value().attr("href") {
                let link_html = link.html();
                let replacement = format!("[{text}]({href})");
                result = result.replace(&link_html, &replacement);
            }
        }
    }

    if let Some(ref strong_sel) = selectors.strong {
        for bold in element.select(strong_sel) {
            let text = bold.text().collect::<String>().trim().to_string();
            if !text.is_empty() {
                let bold_html = bold.html();
                let replacement = format!("**{text}**");
                result = result.replace(&bold_html, &replacement);
            }
        }
    }

    if let Some(ref em_sel) = selectors.em {
        for italic in element.select(em_sel) {
            let text = italic.text().collect::<String>().trim().to_string();
            if !text.is_empty() {
                let italic_html = italic.html();
                let replacement = format!("*{text}*");
                result = result.replace(&italic_html, &replacement);
            }
        }
    }

    if let Some(ref code_sel) = selectors.code {
        for code in element.select(code_sel) {
            let text = code.text().collect::<String>().trim().to_string();
            if !text.is_empty() {
                let code_html = code.html();
                let replacement = format!("`{text}`");
                result = result.replace(&code_html, &replacement);
            }
        }
    }

    let temp_doc = Html::parse_fragment(&result);
    temp_doc.root_element().text().collect()
}

#[cfg(test)]
mod date_golden;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ArchToolkitError;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    /// What: The shortcut for paragraphs without child elements changes no text.
    ///
    /// Inputs:
    /// - A nested `<textarea>` with leading line feeds, a carriage return reference, a literal
    ///   `<br>` written with entities, and a plain paragraph.
    ///
    /// Output:
    /// - The text that serializing and parsing the paragraph again gives.
    ///
    /// Details:
    /// - Expected values were recorded from 0.4.0.
    fn plain_paragraph_shortcut_keeps_text() {
        for (html, expected) in [
            ("<div><p>A<textarea>\n\nB</textarea>C</p></div>", "ABC"),
            ("<div><p>a&#13;b</p></div>", "a\nb"),
            ("<div><p>a&lt;br&gt;b &amp; c</p></div>", "a\nb & c"),
            ("<div><p>one</p><p>two</p></div>", "one\n\ntwo"),
        ] {
            let page = Html::parse_document(html);
            let div = Selector::parse("div").expect("selector");
            let element = page.select(&div).next().expect("div");
            assert_eq!(html_to_formatted_text(element), expected, "{html:?}");
        }
    }

    #[test]
    fn test_comments_error_includes_package_context() {
        // Test that CommentsFailed error includes the package name
        let package = "yay";
        let mock_error = crate::aur::utils::mock_reqwest_error();
        let error = ArchToolkitError::comments_failed(package, mock_error);
        let error_msg = format!("{error}");
        assert!(
            error_msg.contains(package),
            "Error message should include package name: {error_msg}"
        );
        assert!(
            error_msg.contains("AUR comments fetch failed"),
            "Error message should indicate comments operation: {error_msg}"
        );
    }

    #[tokio::test]
    /// What: Verify an oversized AUR comments body is rejected while reading.
    ///
    /// Inputs:
    /// - A local HTML response one byte above the approved 10 MiB ceiling.
    ///
    /// Output:
    /// - `InputTooLong` retaining comments-operation and package context.
    ///
    /// Details:
    /// - The local fixture exercises the request helper without live AUR traffic.
    async fn oversized_aur_comments_response_is_rejected() {
        let _limiter = crate::client::LimiterReset::new();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![
                b'x';
                MAX_AUR_COMMENTS_RESPONSE_BYTES
                    + 1
            ]))
            .mount(&server)
            .await;

        let error = perform_comments_request(
            &ReqwestClient::new(),
            &format!("{}/comments", server.uri()),
            "yay",
        )
        .await
        .expect_err("oversized comments response must fail");
        let message = error.to_string();

        assert!(matches!(
            error,
            ArchToolkitError::InputTooLong {
                max_length: MAX_AUR_COMMENTS_RESPONSE_BYTES,
                ..
            }
        ));
        assert!(message.contains("comments"));
        assert!(message.contains("yay"));
    }

    #[tokio::test]
    /// What: Preserve comments-operation context for status and UTF-8 body failures.
    ///
    /// Inputs:
    /// - Local HTTP 503 and invalid UTF-8 responses for package `yay`.
    ///
    /// Output:
    /// - Contextual errors identifying comments and the package.
    ///
    /// Details:
    /// - Status rejection precedes body reading; UTF-8 validation follows the byte bound.
    async fn aur_comments_status_and_utf8_errors_are_contextual() {
        let _limiter = crate::client::LimiterReset::new();
        for (path_value, template) in [
            ("/status", ResponseTemplate::new(503)),
            (
                "/utf8",
                ResponseTemplate::new(200).set_body_bytes([0xf0, 0x28, 0x8c]),
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path(path_value))
                .respond_with(template)
                .mount(&server)
                .await;

            let error = perform_comments_request(
                &ReqwestClient::new(),
                &format!("{}{path_value}", server.uri()),
                "yay",
            )
            .await
            .expect_err("invalid comments response must fail");
            let message = error.to_string();

            assert!(message.contains("comments"));
            assert!(message.contains("yay"));
        }
    }

    #[tokio::test]
    /// What: Return a normal bounded AUR comments HTML fixture unchanged.
    ///
    /// Inputs:
    /// - A small local HTML package page.
    ///
    /// Output:
    /// - The exact UTF-8 response body.
    ///
    /// Details:
    /// - HTML parsing remains a separate, non-executing operation.
    async fn normal_aur_comments_fixture_is_read() {
        let _limiter = crate::client::LimiterReset::new();
        let server = MockServer::start().await;
        let html = "<html><body><h3>Latest Comments</h3></body></html>";
        Mock::given(method("GET"))
            .and(path("/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_string(html))
            .mount(&server)
            .await;

        let body = perform_comments_request(
            &ReqwestClient::new(),
            &format!("{}/comments", server.uri()),
            "yay",
        )
        .await
        .expect("normal comments fixture");

        assert_eq!(body, html);
    }

    #[tokio::test]
    /// What: SOL-05: a 429 with `Retry-After: 1` raises the shared backoff to 1 s.
    ///
    /// Inputs:
    /// - Loopback 429 with `Retry-After: 1` for `perform_comments_request`.
    ///
    /// Output:
    /// - `Err`, limiter snapshot `(1000, 1)`.
    ///
    /// Details:
    /// - 0.3.0 reset the backoff on any response and never raised it.
    async fn comments_429_retry_after_raises_shared_backoff() {
        let _limiter = crate::client::LimiterReset::new();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
            .mount(&server)
            .await;
        let client = crate::client::loopback_test_client(std::time::Duration::from_secs(5));
        let result = perform_comments_request(&client, &server.uri(), "yay").await;
        assert!(result.is_err());
        assert_eq!(crate::client::archlinux_limiter_snapshot(), (1000, 1));
    }

    #[tokio::test]
    /// What: A 503 without `Retry-After` leaves the shared backoff unchanged.
    ///
    /// Inputs:
    /// - Loopback 503 without headers.
    ///
    /// Output:
    /// - `Err`, limiter snapshot `(500, 0)`.
    ///
    /// Details:
    /// - RFC 9110 §15.6.4: only a 503 that names a delay asks the client to slow down.
    async fn comments_503_without_retry_after_keeps_backoff() {
        let _limiter = crate::client::LimiterReset::new();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let client = crate::client::loopback_test_client(std::time::Duration::from_secs(5));
        let result = perform_comments_request(&client, &server.uri(), "yay").await;
        assert!(result.is_err());
        assert_eq!(crate::client::archlinux_limiter_snapshot(), (500, 0));
    }

    /// What: Render one aurweb-style comment header and content div.
    ///
    /// Inputs:
    /// - `id`: Numeric comment id; `author`/`date`: header text; `body`: content HTML.
    ///
    /// Output:
    /// - HTML fragment: comment header `h4` plus its content `div` (id `comment-<id>-content`).
    ///
    /// Details:
    /// - Mirrors the markup `parse_comments_html` relies on.
    fn comment_html(id: u32, author: &str, date: &str, body: &str) -> String {
        format!(
            "<h4 id=\"comment-{id}\" class=\"comment-header\">{author} commented on \
             <a class=\"date\" href=\"#comment-{id}\">{date}</a></h4>\
             <div id=\"comment-{id}-content\" class=\"article-content\">{body}</div>"
        )
    }

    /// What: Wrap fragments in a minimal document.
    ///
    /// Inputs:
    /// - `parts`: HTML fragments in document order.
    ///
    /// Output:
    /// - Full HTML page string.
    ///
    /// Details:
    /// - Keeps fixtures short and readable.
    fn page_of(parts: &[String]) -> String {
        format!("<html><body>{}</body></html>", parts.concat())
    }

    /// What: Project parsed comments onto `(id, pinned, content)` in result order.
    ///
    /// Inputs:
    /// - `comments`: Parsed comments.
    ///
    /// Output:
    /// - Tuples comparable with `assert_eq!`.
    ///
    /// Details:
    /// - Omits `date` (local time, owned by wave 10).
    fn summary(comments: &[AurComment]) -> Vec<(Option<&str>, bool, &str)> {
        comments
            .iter()
            .map(|c| (c.id.as_deref(), c.pinned, c.content.as_str()))
            .collect()
    }

    const PINNED_H: &str = "<h3>Pinned Comments</h3>";
    const LATEST_H: &str = "<h3>Latest Comments</h3>";
    const D1: &str = "2025-05-15 03:55 (UTC)";
    const D2: &str = "2024-05-15 03:55 (UTC)";
    const D3: &str = "2023-05-15 03:55 (UTC)";

    #[test]
    /// What: SOL-V-02: a pinned comment linking to a regular one does not pin it.
    ///
    /// Inputs:
    /// - Pinned 900 links to `#comment-555`; 555 sits under Latest Comments.
    ///
    /// Output:
    /// - 900 pinned, 555 regular.
    ///
    /// Details:
    /// - 0.3.0 found `comment-555` first inside 900's link, before the heading.
    fn pinned_comment_linking_to_regular_comment_does_not_pin_it() {
        let html = page_of(&[
            PINNED_H.into(),
            comment_html(
                900,
                "m",
                D1,
                "<p>see <a href=\"https://aur.archlinux.org/packages/yay#comment-555\">this</a></p>",
            ),
            LATEST_H.into(),
            comment_html(555, "b", D2, "<p>regular</p>"),
        ]);
        let parsed = parse_comments_html(&html, "yay").expect("parse");
        assert_eq!(
            summary(&parsed),
            vec![
                (
                    Some("comment-900"),
                    true,
                    "see [this](https://aur.archlinux.org/packages/yay#comment-555)"
                ),
                (Some("comment-555"), false, "regular"),
            ]
        );
    }

    #[test]
    /// What: SOL-V-02: an id that is a prefix of a pinned id is not pinned.
    ///
    /// Inputs:
    /// - Pinned 1234, regular 123.
    ///
    /// Output:
    /// - 1234 pinned, 123 regular.
    ///
    /// Details:
    /// - 0.3.0 matched `comment-123` inside `comment-1234`.
    fn regular_id_prefix_of_pinned_id_is_not_pinned() {
        let html = page_of(&[
            PINNED_H.into(),
            comment_html(1234, "a", D1, "<p>pinned</p>"),
            LATEST_H.into(),
            comment_html(123, "b", D2, "<p>regular</p>"),
        ]);
        let parsed = parse_comments_html(&html, "yay").expect("parse");
        assert_eq!(
            summary(&parsed),
            vec![
                (Some("comment-1234"), true, "pinned"),
                (Some("comment-123"), false, "regular"),
            ]
        );
    }

    #[test]
    /// What: SOL-V-02: "latest comments" in pinned text keeps later pins.
    ///
    /// Inputs:
    /// - Two pinned comments, the first mentioning "the latest comments".
    ///
    /// Output:
    /// - Both pinned, the regular one not.
    ///
    /// Details:
    /// - 0.3.0 took the first textual "latest comments" as the boundary.
    fn latest_comments_text_in_pinned_content_keeps_later_pins() {
        let html = page_of(&[
            PINNED_H.into(),
            comment_html(10, "a", D1, "<p>see the latest comments below</p>"),
            comment_html(11, "b", D2, "<p>second pin</p>"),
            LATEST_H.into(),
            comment_html(12, "c", D3, "<p>regular</p>"),
        ]);
        let parsed = parse_comments_html(&html, "yay").expect("parse");
        assert_eq!(
            summary(&parsed),
            vec![
                (Some("comment-10"), true, "see the latest comments below"),
                (Some("comment-11"), true, "second pin"),
                (Some("comment-12"), false, "regular"),
            ]
        );
    }

    #[test]
    /// What: SOL-V-02: a markdown heading inside a comment is not a section heading.
    ///
    /// Inputs:
    /// - First pinned content contains `<h3>Latest Comments</h3>`.
    ///
    /// Output:
    /// - Both pinned comments stay pinned; the regular one is not.
    ///
    /// Details:
    /// - Headings inside `div.article-content` are ignored.
    fn markdown_heading_in_comment_is_not_a_section_heading() {
        let html = page_of(&[
            PINNED_H.into(),
            comment_html(10, "a", D1, "<h3>Latest Comments</h3><p>intro</p>"),
            comment_html(11, "b", D2, "<p>second pin</p>"),
            LATEST_H.into(),
            comment_html(12, "c", D3, "<p>regular</p>"),
        ]);
        let parsed = parse_comments_html(&html, "yay").expect("parse");
        let flags: Vec<_> = parsed.iter().map(|c| (c.id.as_deref(), c.pinned)).collect();
        assert_eq!(
            flags,
            vec![
                (Some("comment-10"), true),
                (Some("comment-11"), true),
                (Some("comment-12"), false),
            ]
        );
    }

    #[test]
    /// What: W08-R1-1: section state follows the parsed tree, not insertion order.
    ///
    /// Inputs:
    /// - A Latest heading inside a table after the comment; table repair moves it
    ///   before the table.
    ///
    /// Output:
    /// - `comment-1` is not pinned.
    ///
    /// Details:
    /// - In the parsed tree the order is Pinned, Latest, comment-1.
    fn reparented_latest_heading_is_respected() {
        let html = "<h3>Pinned Comments</h3><table><tr><td><h4 class=\"comment-header\" id=\"comment-1\">u commented on <a class=\"date\" href=\"#comment-1\">2025-05-15 03:55 (UTC)</a></h4><div class=\"article-content\" id=\"comment-1-content\"><p>one</p></div></td></tr><h3>Latest Comments</h3></table>";
        let parsed = parse_comments_html(html, "yay").expect("parse");
        assert_eq!(summary(&parsed), vec![(Some("comment-1"), false, "one")]);
    }

    #[test]
    /// What: SOL-V-02: non-ASCII text before the heading does not shift the boundary.
    ///
    /// Inputs:
    /// - 64 × `İ` (2 bytes, lowercases to 3 bytes) in pinned content, then Latest
    ///   heading directly followed by a regular header.
    ///
    /// Output:
    /// - The regular comment is not pinned.
    ///
    /// Details:
    /// - 0.3.0 compared offsets from the lowercased copy with the original text.
    fn non_ascii_before_heading_does_not_shift_boundary() {
        let html = page_of(&[
            PINNED_H.into(),
            comment_html(1, "a", D1, &format!("<p>{}</p>", "İ".repeat(64))),
            LATEST_H.into(),
            comment_html(2, "b", D2, "<p>regular</p>"),
        ]);
        let parsed = parse_comments_html(&html, "yay").expect("parse");
        let flags: Vec<_> = parsed.iter().map(|c| (c.id.as_deref(), c.pinned)).collect();
        assert_eq!(
            flags,
            vec![(Some("comment-1"), true), (Some("comment-2"), false)]
        );
    }

    #[test]
    /// What: Without a "Pinned Comments" heading nothing is pinned.
    ///
    /// Inputs:
    /// - Latest heading and three comments.
    ///
    /// Output:
    /// - All `pinned == false`, newest first.
    ///
    /// Details:
    /// - Regression pin for 0.3.0 behavior.
    fn no_pinned_heading_pins_nothing() {
        let html = page_of(&[
            LATEST_H.into(),
            comment_html(1, "a", D3, "<p>one</p>"),
            comment_html(2, "b", D1, "<p>two</p>"),
            comment_html(3, "c", D2, "<p>three</p>"),
        ]);
        let parsed = parse_comments_html(&html, "yay").expect("parse");
        assert_eq!(
            summary(&parsed),
            vec![
                (Some("comment-2"), false, "two"),
                (Some("comment-3"), false, "three"),
                (Some("comment-1"), false, "one"),
            ]
        );
    }

    #[test]
    /// What: OPEN-1: a Pinned heading without a Latest heading pins nothing.
    ///
    /// Inputs:
    /// - Pinned heading and two comments, no Latest heading.
    ///
    /// Output:
    /// - All `pinned == false`.
    ///
    /// Details:
    /// - Keeps the 0.3.0 result for this unobserved page shape.
    fn pinned_heading_without_latest_heading_pins_nothing() {
        let html = page_of(&[
            PINNED_H.into(),
            comment_html(1, "a", D1, "<p>one</p>"),
            comment_html(2, "b", D2, "<p>two</p>"),
        ]);
        let parsed = parse_comments_html(&html, "yay").expect("parse");
        assert_eq!(
            summary(&parsed),
            vec![
                (Some("comment-1"), false, "one"),
                (Some("comment-2"), false, "two"),
            ]
        );
    }

    #[test]
    /// What: A pinned comment repeated under Latest is reported once, pinned.
    ///
    /// Inputs:
    /// - Comment 7 under Pinned, again under Latest with different content.
    ///
    /// Output:
    /// - One `comment-7`, pinned, content of the first div.
    ///
    /// Details:
    /// - Regression pin for first-occurrence dedup and first content div.
    fn pinned_comment_repeated_in_latest_section_is_kept_once() {
        let html = page_of(&[
            PINNED_H.into(),
            comment_html(7, "a", D1, "<p>first</p>"),
            LATEST_H.into(),
            comment_html(7, "a", D1, "<p>second</p>"),
            comment_html(8, "b", D2, "<p>regular</p>"),
        ]);
        let parsed = parse_comments_html(&html, "yay").expect("parse");
        assert_eq!(
            summary(&parsed),
            vec![
                (Some("comment-7"), true, "first"),
                (Some("comment-8"), false, "regular"),
            ]
        );
    }

    #[test]
    /// What: A comment header without `id` follows the section it sits in.
    ///
    /// Inputs:
    /// - Both headings, then a header without `id` under Latest.
    ///
    /// Output:
    /// - That comment is not pinned.
    ///
    /// Details:
    /// - 0.3.0 pinned any id-less header among the first ten.
    fn header_without_id_follows_its_section() {
        let html = page_of(&[
            PINNED_H.into(),
            comment_html(1, "a", D1, "<p>pinned</p>"),
            LATEST_H.into(),
            format!(
                "<h4 class=\"comment-header\">nobody commented on \
                 <a class=\"date\" href=\"#x\">{D2}</a></h4>"
            ),
        ]);
        let parsed = parse_comments_html(&html, "yay").expect("parse");
        let flags: Vec<_> = parsed
            .iter()
            .map(|c| (c.author.as_str(), c.pinned))
            .collect();
        assert_eq!(flags, vec![("a", true), ("nobody", false)]);
    }

    /// What: Build wave 8's realistic comment page fixture.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Two pinned and three regular comments with bold, code, relative links
    ///   and fragment date links.
    ///
    /// Details:
    /// - Shared by `realistic_page_exact_output` and the date golden test.
    fn realistic_page_html() -> String {
        page_of(&[
            "<div id=\"pkgdetails\"><h2>Package Details: foo 1.0-1</h2></div>".into(),
            "<div class=\"comments package-comments\"><div class=\"comments-header\">".into(),
            PINNED_H.into(),
            "</div>".into(),
            comment_html(
                41,
                "maint",
                "2025-01-02 10:00 (UTC)",
                "<p>Please read <strong>before</strong> reporting.</p><p>Use <code>makepkg -si</code>.</p>",
            ),
            comment_html(
                40,
                "maint",
                "2025-03-04 11:30 (UTC)",
                "<p>See <a href=\"/packages/foo\">foo</a> for details.</p>",
            ),
            "</div><div class=\"comments package-comments\"><div class=\"comments-header\">".into(),
            LATEST_H.into(),
            "</div>".into(),
            comment_html(
                52,
                "alice",
                "2025-06-01 08:15 (UTC)",
                "<p>Build fails with <code>gcc 15</code>.</p>",
            ),
            comment_html(
                51,
                "bob",
                "2025-05-20 23:59 (UTC)",
                "<p><strong>Works</strong> for me.</p>",
            ),
            comment_html(
                50,
                "carol",
                "2024-12-31 00:00 (UTC)",
                "<p>Patch at <a href=\"/packages/foo-git\">foo-git</a>.</p>",
            ),
            "</div>".into(),
        ])
    }

    #[test]
    /// What: Golden output for a realistic page (captured from 0.3.0 parsing).
    ///
    /// Inputs:
    /// - Two pinned and three regular comments with bold, code, relative links
    ///   and fragment date links.
    ///
    /// Output:
    /// - Exact ids, pinned flags, contents, timestamps and date URLs.
    ///
    /// Details:
    /// - Values match the `html_to_formatted_text` rules; `date` is not asserted.
    fn realistic_page_exact_output() {
        let html = realistic_page_html();
        let parsed = parse_comments_html(&html, "foo").expect("parse");
        assert_eq!(summary(&parsed), GOLDEN_SUMMARY.to_vec());
        let times: Vec<_> = parsed
            .iter()
            .map(|c| (c.date_timestamp, c.date_url.as_deref()))
            .collect();
        assert_eq!(times, GOLDEN_TIMES.to_vec());
    }

    #[test]
    /// What: SOL-19: each of 500 comments gets its own content div.
    ///
    /// Inputs:
    /// - Generated page: both headings first, then 500 headers, then 500 divs.
    ///
    /// Output:
    /// - 500 regular comments, `comment-{i}` has content `c{i}`.
    ///
    /// Details:
    /// - Pins content matching through the id map; no timing assertion.
    fn many_comments_each_get_their_own_content() {
        let html = scaling_page(500);
        let parsed = parse_comments_html(&html, "yay").expect("parse");
        assert_eq!(parsed.len(), 500);
        for comment in &parsed {
            let id = comment.id.as_deref().expect("id");
            let index = id.strip_prefix("comment-").expect("prefix");
            assert_eq!(comment.content, format!("c{index}"));
            assert!(!comment.pinned, "{id} pinned");
        }
    }

    /// What: Build the SOL-19 scaling page.
    ///
    /// Inputs:
    /// - `count`: Number of comments.
    ///
    /// Output:
    /// - Page with both headings, then all headers, then all content divs.
    ///
    /// Details:
    /// - Ported from the verifier repro `page(count)`, with distinct contents.
    fn scaling_page(count: usize) -> String {
        use std::fmt::Write as _;
        let mut html = String::from("<html><body>");
        html.push_str(PINNED_H);
        html.push_str(LATEST_H);
        for index in 0..count {
            let _ = write!(
                html,
                "<h4 id=\"comment-{index}\" class=\"comment-header\">u commented on <a class=\"date\" href=\"#comment-{index}\">2025-05-15 03:55 (UTC)</a></h4>"
            );
        }
        for index in 0..count {
            let _ = write!(
                html,
                "<div id=\"comment-{index}-content\" class=\"article-content\"><p>c{index}</p></div>"
            );
        }
        html.push_str("</body></html>");
        html
    }

    #[test]
    #[ignore = "measurement; run with --release --ignored --nocapture"]
    /// What: SOL-19 measurement: parse time for growing comment counts.
    ///
    /// Inputs:
    /// - Scaling pages with 2000..16000 comments.
    ///
    /// Output:
    /// - Timings on stderr; no assertion on time.
    ///
    /// Details:
    /// - Expect roughly linear growth after the one-pass index.
    fn sol19_comment_parse_scaling() {
        for count in [2_000usize, 4_000, 8_000, 16_000] {
            let html = scaling_page(count);
            assert!(html.len() <= MAX_AUR_COMMENTS_RESPONSE_BYTES);
            let start = std::time::Instant::now();
            let parsed = parse_comments_html(&html, "yay").expect("parse");
            eprintln!(
                "comments n={count} bytes={} parsed={} elapsed={:?}",
                html.len(),
                parsed.len(),
                start.elapsed()
            );
        }
    }

    /// Captured from the 0.3.0 parser; checked by hand against the
    /// `html_to_formatted_text` rules (relative hrefs are kept verbatim).
    const GOLDEN_SUMMARY: [(Option<&str>, bool, &str); 5] = [
        (
            Some("comment-40"),
            true,
            "See [foo](/packages/foo) for details.",
        ),
        (
            Some("comment-41"),
            true,
            "Please read **before** reporting.\n\nUse `makepkg -si`.",
        ),
        (Some("comment-52"), false, "Build fails with `gcc 15`."),
        (Some("comment-51"), false, "**Works** for me."),
        (
            Some("comment-50"),
            false,
            "Patch at [foo-git](/packages/foo-git).",
        ),
    ];
    /// UTC timestamps computed independently from the fixture dates.
    const GOLDEN_TIMES: [(Option<i64>, Option<&str>); 5] = [
        (
            Some(1_741_087_800),
            Some("https://aur.archlinux.org/packages/foo#comment-40"),
        ),
        (
            Some(1_735_812_000),
            Some("https://aur.archlinux.org/packages/foo#comment-41"),
        ),
        (
            Some(1_748_765_700),
            Some("https://aur.archlinux.org/packages/foo#comment-52"),
        ),
        (
            Some(1_747_785_540),
            Some("https://aur.archlinux.org/packages/foo#comment-51"),
        ),
        (
            Some(1_735_603_200),
            Some("https://aur.archlinux.org/packages/foo#comment-50"),
        ),
    ];

    use super::date_golden::{
        COMMENT_TIMESTAMP_GOLDEN, COMMENT_TIMESTAMP_OUT_OF_RANGE_CHRONO,
        COMMENT_TIMESTAMP_OUT_OF_RANGE_JIFF, LOCAL_DATE_GOLDEN_HERMETIC, LOCAL_DATE_GOLDEN_TZDB,
        LOCAL_DATE_INPUTS, LOCAL_DATE_OUT_OF_RANGE_CHRONO, LOCAL_DATE_OUT_OF_RANGE_INPUTS,
        LOCAL_DATE_OUT_OF_RANGE_JIFF,
    };

    /// Environment variable that turns an ignored child test into a real run.
    const DATE_CHILD_ENV: &str = "ATK_DATE_CHILD";
    /// Prefix that marks child output lines among libtest's own output.
    const DATE_CHILD_PREFIX: &str = "ATK_DATE\t";

    /// What: Convert one AUR comment date with the local zone from the environment.
    ///
    /// Inputs:
    /// - `input`: Comment date text as found on the AUR page.
    ///
    /// Output:
    /// - The string `AurComment::date` would hold.
    ///
    /// Details:
    /// - Single place the child tests call, so the golden tables do not depend
    ///   on the conversion function's signature.
    fn local_date_from_environment(input: &str) -> String {
        convert_utc_to_local_date(input, &LocalZone::from_environment())
    }

    /// What: Run one ignored child test of this binary with a given `TZ`.
    ///
    /// Inputs:
    /// - `test`: Full test path, e.g. `aur::comments::tests::local_date_child`.
    /// - `tz`: Value for the child's `TZ` variable.
    ///
    /// Output:
    /// - The child's output lines that carry `DATE_CHILD_PREFIX`, without the
    ///   prefix and anything before it (libtest prints its `test ...` header on
    ///   the same line as the first child line).
    ///
    /// Details:
    /// - The parent environment is never changed; every child gets its own `TZ`.
    fn run_date_child(test: &str, tz: &str) -> Vec<String> {
        let exe = std::env::current_exe().expect("test binary path");
        let output = std::process::Command::new(exe)
            .env("TZ", tz)
            .env(DATE_CHILD_ENV, "1")
            .args([
                test,
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .output()
            .expect("spawn child test");
        assert!(
            output.status.success(),
            "child {test} with TZ={tz:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("utf-8 child output")
            .lines()
            .filter_map(|line| line.split_once(DATE_CHILD_PREFIX).map(|(_, rest)| rest))
            .map(str::to_owned)
            .collect()
    }

    /// What: Compare child local-date output for each zone with a golden table.
    ///
    /// Inputs:
    /// - `table`: `(TZ, expected outputs)` rows.
    /// - `inputs`: Inputs the expected outputs belong to.
    /// - `offset`: Index of the first relevant child output line.
    ///
    /// Output:
    /// - `(TZ, input, expected, actual)` for each mismatch.
    ///
    /// Details:
    /// - The child prints parity inputs first, then the boundary inputs.
    fn local_date_mismatches(
        table: &[(&str, &[&str])],
        inputs: &[&str],
        offset: usize,
    ) -> Vec<(String, String, String, String)> {
        let mut mismatches = Vec::new();
        for &(zone, expected) in table {
            let lines = run_date_child("aur::comments::tests::local_date_child", zone);
            assert_eq!(
                lines.len(),
                LOCAL_DATE_INPUTS.len() + LOCAL_DATE_OUT_OF_RANGE_INPUTS.len()
            );
            for ((input, expected), actual) in inputs.iter().zip(expected).zip(&lines[offset..]) {
                if actual != expected {
                    mismatches.push((
                        zone.to_string(),
                        (*input).to_string(),
                        (*expected).to_string(),
                        actual.clone(),
                    ));
                }
            }
        }
        mismatches
    }

    #[test]
    #[ignore = "child process of the local-date golden tests"]
    /// What: Child: print the local date for every golden input.
    ///
    /// Inputs:
    /// - `TZ` set by the parent; `ATK_DATE_CHILD` must be set.
    ///
    /// Output:
    /// - One prefixed line per input, parity inputs first.
    ///
    /// Details:
    /// - Returns immediately when run outside a parent test.
    fn local_date_child() {
        if std::env::var_os(DATE_CHILD_ENV).is_none() {
            return;
        }
        for input in LOCAL_DATE_INPUTS
            .iter()
            .chain(LOCAL_DATE_OUT_OF_RANGE_INPUTS)
        {
            println!("{DATE_CHILD_PREFIX}{}", local_date_from_environment(input));
        }
    }

    #[test]
    /// What: Comment timestamps match the chrono 0.4.45 golden table.
    ///
    /// Inputs:
    /// - `COMMENT_TIMESTAMP_GOLDEN`.
    ///
    /// Output:
    /// - No mismatches.
    ///
    /// Details:
    /// - Spot reference: `date -u -d '2025-05-15 03:55' +%s` = 1747281300.
    fn comment_timestamps_match_chrono_golden() {
        let mismatches: Vec<_> = COMMENT_TIMESTAMP_GOLDEN
            .iter()
            .filter(|(input, expected)| parse_date_to_timestamp(input) != *expected)
            .map(|(input, expected)| (*input, *expected, parse_date_to_timestamp(input)))
            .collect();
        assert!(mismatches.is_empty(), "{mismatches:#?}");
    }

    #[test]
    /// What: Boundary comment timestamps follow the OPEN-3 "accept" decision.
    ///
    /// Inputs:
    /// - `COMMENT_TIMESTAMP_OUT_OF_RANGE_CHRONO` (0.3.0 values) and
    ///   `COMMENT_TIMESTAMP_OUT_OF_RANGE_JIFF` (same inputs, same order).
    ///
    /// Output:
    /// - Output equals the jiff column for every row.
    ///
    /// Details:
    /// - Changed rows: numeric-offset instants outside jiff's `Timestamp` range
    ///   and years outside −9999..=9999 now give `None`.
    fn comment_timestamps_out_of_range_changed() {
        assert_eq!(
            COMMENT_TIMESTAMP_OUT_OF_RANGE_CHRONO.len(),
            COMMENT_TIMESTAMP_OUT_OF_RANGE_JIFF.len()
        );
        let mismatches: Vec<_> = COMMENT_TIMESTAMP_OUT_OF_RANGE_CHRONO
            .iter()
            .zip(COMMENT_TIMESTAMP_OUT_OF_RANGE_JIFF)
            .filter(|((chrono_input, _), (input, expected))| {
                chrono_input != input || parse_date_to_timestamp(input) != *expected
            })
            .map(|(chrono_row, (input, expected))| {
                (*chrono_row, *expected, parse_date_to_timestamp(input))
            })
            .collect();
        assert!(mismatches.is_empty(), "{mismatches:#?}");
    }

    #[test]
    /// What: Local comment dates match the chrono golden table in every zone.
    ///
    /// Inputs:
    /// - Hermetic POSIX `TZ` strings (no tzdb needed), then tzdb names when
    ///   `/usr/share/zoneinfo/<name>` exists.
    ///
    /// Output:
    /// - No mismatches.
    ///
    /// Details:
    /// - Runs one child process per zone; the parent's `TZ` is never touched.
    fn local_dates_match_golden_across_time_zones() {
        let mut mismatches =
            local_date_mismatches(LOCAL_DATE_GOLDEN_HERMETIC, LOCAL_DATE_INPUTS, 0);
        let tzdb: Vec<_> = LOCAL_DATE_GOLDEN_TZDB
            .iter()
            .copied()
            .filter(|(zone, _)| {
                let present = std::path::Path::new("/usr/share/zoneinfo")
                    .join(zone)
                    .exists();
                if !present {
                    println!("skipping TZ={zone}: no tzdb entry");
                }
                present
            })
            .collect();
        mismatches.extend(local_date_mismatches(&tzdb, LOCAL_DATE_INPUTS, 0));
        assert!(mismatches.is_empty(), "{mismatches:#?}");
    }

    #[test]
    /// What: Boundary local dates follow the OPEN-3 "accept" decision.
    ///
    /// Inputs:
    /// - `LOCAL_DATE_OUT_OF_RANGE_CHRONO` (0.3.0 values) and
    ///   `LOCAL_DATE_OUT_OF_RANGE_JIFF` (same zones and inputs, same order).
    ///
    /// Output:
    /// - Output equals the jiff column in every hermetic zone.
    ///
    /// Details:
    /// - Changed rows: instants outside jiff's `Timestamp` range and years
    ///   outside −9999..=9999 are now shown as written.
    fn local_dates_out_of_range_changed() {
        assert_eq!(
            LOCAL_DATE_OUT_OF_RANGE_CHRONO.len(),
            LOCAL_DATE_OUT_OF_RANGE_JIFF.len()
        );
        for (chrono_row, jiff_row) in LOCAL_DATE_OUT_OF_RANGE_CHRONO
            .iter()
            .zip(LOCAL_DATE_OUT_OF_RANGE_JIFF)
        {
            assert_eq!(chrono_row.0, jiff_row.0, "tables out of order");
        }
        let mismatches = local_date_mismatches(
            LOCAL_DATE_OUT_OF_RANGE_JIFF,
            LOCAL_DATE_OUT_OF_RANGE_INPUTS,
            LOCAL_DATE_INPUTS.len(),
        );
        assert!(mismatches.is_empty(), "{mismatches:#?}");
    }

    #[test]
    /// What: `timezone_label` keeps the 0.3.0 `TZ`-name and offset rules.
    ///
    /// Inputs:
    /// - `(offset_seconds, TZ)` pairs covering both rules.
    ///
    /// Output:
    /// - Short `TZ` names only for bare uppercase names, otherwise `UTC±H[:MM]`.
    ///
    /// Details:
    /// - Values follow the rules as written in 0.3.0 (the `%Z` branch never fired).
    fn timezone_label_matches_previous_rules() {
        let cases = [
            (0, None, "UTC"),
            (7200, Some("Europe/Berlin"), "UTC+2"),
            (-9000, None, "UTC-2:30"),
            (20700, None, "UTC+5:45"),
            (3600, Some("CET"), "CET"),
            (-18000, Some("EST5EDT"), "UTC-5"),
            (7200, Some("Etc/GMT-2"), "UTC+2"),
            (32400, Some("ROK"), "ROK"),
            (0, Some(""), "UTC"),
        ];
        for (offset, tz_env, expected) in cases {
            assert_eq!(
                timezone_label(offset, tz_env),
                expected,
                "{offset} {tz_env:?}"
            );
        }
    }

    #[test]
    /// What: Without a usable system zone, `/etc/localtime` is used, then UTC.
    ///
    /// Inputs:
    /// - A forced system-zone error plus the committed `Asia/Kolkata` `TZif`
    ///   fixture, then a forced read error.
    ///
    /// Output:
    /// - `2025-05-15 09:25 (UTC+5:30)` with the fixture
    ///   (`TZ=Asia/Kolkata date -d '2025-05-15 03:55 UTC'`), the UTC date without it.
    ///
    /// Details:
    /// - chrono fell back to `/etc/localtime` for an invalid `TZ`; jiff's
    ///   `system()` would use UTC. Fails if the fallback is removed.
    fn invalid_tz_falls_back_to_localtime_fixture() {
        let kolkata: &[u8] = include_bytes!("../../tests/fixtures/tz/Asia_Kolkata.tzif");
        let system_error = || TimeZone::get("Invalid/Zone").map(|_| TimeZone::UTC);
        assert!(system_error().is_err());

        let zone = resolve_zone(system_error(), || Ok(kolkata.to_vec()));
        let local = LocalZone {
            zone,
            tz_env: Some("Invalid/Zone".to_string()),
        };
        assert_eq!(
            convert_utc_to_local_date("2025-05-15 03:55 (UTC)", &local),
            "2025-05-15 09:25 (UTC+5:30)"
        );

        let zone = resolve_zone(system_error(), || {
            Err(io::Error::new(io::ErrorKind::NotFound, "no /etc/localtime"))
        });
        let local = LocalZone {
            zone,
            tz_env: Some("Invalid/Zone".to_string()),
        };
        assert_eq!(
            convert_utc_to_local_date("2025-05-15 03:55 (UTC)", &local),
            "2025-05-15 03:55 (UTC)"
        );
    }

    #[test]
    /// What: An invalid `TZ` gives the same local dates as the system zone.
    ///
    /// Inputs:
    /// - `TZ=Invalid/Zone` and `TZ=:/etc/localtime` child runs.
    ///
    /// Output:
    /// - Identical output lines.
    ///
    /// Details:
    /// - Host check, skipped without `/etc/localtime`; on a UTC host it cannot
    ///   detect a missing fallback.
    fn invalid_tz_matches_system_zone() {
        if !std::path::Path::new("/etc/localtime").exists() {
            println!("skipping: no /etc/localtime");
            return;
        }
        let test = "aur::comments::tests::local_date_child";
        assert_eq!(
            run_date_child(test, "Invalid/Zone"),
            run_date_child(test, ":/etc/localtime")
        );
    }

    #[test]
    /// What: A no-break space in the comment date keeps its timestamp.
    ///
    /// Inputs:
    /// - A comment whose date anchor text is `2025-05-15&nbsp;03:55 (UTC)`.
    ///
    /// Output:
    /// - `date_timestamp == Some(1747281300)` (chrono 0.4.45 value).
    ///
    /// Details:
    /// - The HTML parser decodes `&nbsp;` to U+00A0.
    fn nbsp_comment_date_keeps_timestamp() {
        let html = page_of(&[comment_html(
            1,
            "a",
            "2025-05-15&nbsp;03:55 (UTC)",
            "<p>x</p>",
        )]);
        let parsed = parse_comments_html(&html, "foo").expect("parse");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].date_timestamp, Some(1_747_281_300));
    }

    #[test]
    /// What: U+2212 counts as a minus only at the offset sign of a comment date.
    ///
    /// Inputs:
    /// - Comment dates with U+2212 as date separators, as a year sign, and as
    ///   the offset sign.
    ///
    /// Output:
    /// - `None`, `None` and `Some(1747288512)`, captured from chrono 0.4.45.
    ///
    /// Details:
    /// - W10-I1-4: rewriting every U+2212 to `-` fabricated timestamps that
    ///   changed comment sorting.
    fn unicode_minus_only_at_offset_sign() {
        let html = page_of(&[
            comment_html(1, "a", "2025\u{2212}05\u{2212}15T03:55:12+0000", "<p>x</p>"),
            comment_html(2, "b", "\u{2212}0001-01-01T00:00:00+0000", "<p>y</p>"),
            comment_html(3, "c", "2025-05-15T03:55:12\u{2212}0200", "<p>z</p>"),
        ]);
        let parsed = parse_comments_html(&html, "foo").expect("parse");
        let stamp_of = |author: &str| {
            parsed
                .iter()
                .find(|c| c.author == author)
                .map(|c| c.date_timestamp)
        };
        assert_eq!(parsed.len(), 3);
        assert_eq!(stamp_of("a"), Some(None));
        assert_eq!(stamp_of("b"), Some(None));
        assert_eq!(stamp_of("c"), Some(Some(1_747_288_512)));
    }

    #[test]
    #[ignore = "child process of realistic_page_dates_match_golden"]
    /// What: Child: print `(id, date, timestamp)` of the realistic page.
    ///
    /// Inputs:
    /// - `TZ` set by the parent; `ATK_DATE_CHILD` must be set.
    ///
    /// Output:
    /// - One prefixed tab-separated line per parsed comment.
    ///
    /// Details:
    /// - Returns immediately when run outside a parent test.
    fn realistic_page_child() {
        if std::env::var_os(DATE_CHILD_ENV).is_none() {
            return;
        }
        let parsed = parse_comments_html(&realistic_page_html(), "foo").expect("parse");
        for comment in parsed {
            println!(
                "{DATE_CHILD_PREFIX}{}\t{}\t{:?}",
                comment.id.unwrap_or_default(),
                comment.date,
                comment.date_timestamp
            );
        }
    }

    #[test]
    /// What: End-to-end comment dates of wave 8's realistic page.
    ///
    /// Inputs:
    /// - `realistic_page_html()` parsed under `TZ=UTC0` and
    ///   `TZ=CET-1CEST,M3.5.0,M10.5.0/3`.
    ///
    /// Output:
    /// - Exact `(id, date, date_timestamp)` per comment, captured from chrono 0.4.45.
    ///
    /// Details:
    /// - Cross-checked with `TZ=Europe/Berlin date -d '<utc> UTC'`.
    fn realistic_page_dates_match_golden() {
        let test = "aur::comments::tests::realistic_page_child";
        for (zone, expected) in REALISTIC_PAGE_DATES {
            assert_eq!(run_date_child(test, zone), *expected, "TZ={zone}");
        }
    }

    /// `(TZ, "id\tdate\ttimestamp" lines)` for the realistic page, captured from chrono 0.4.45.
    const REALISTIC_PAGE_DATES: &[(&str, &[&str])] = &[
        (
            "UTC0",
            &[
                "comment-40\t2025-03-04 11:30 (UTC)\tSome(1741087800)",
                "comment-41\t2025-01-02 10:00 (UTC)\tSome(1735812000)",
                "comment-52\t2025-06-01 08:15 (UTC)\tSome(1748765700)",
                "comment-51\t2025-05-20 23:59 (UTC)\tSome(1747785540)",
                "comment-50\t2024-12-31 00:00 (UTC)\tSome(1735603200)",
            ],
        ),
        (
            "CET-1CEST,M3.5.0,M10.5.0/3",
            &[
                "comment-40\t2025-03-04 12:30 (UTC+1)\tSome(1741087800)",
                "comment-41\t2025-01-02 11:00 (UTC+1)\tSome(1735812000)",
                "comment-52\t2025-06-01 10:15 (UTC+2)\tSome(1748765700)",
                "comment-51\t2025-05-21 01:59 (UTC+2)\tSome(1747785540)",
                "comment-50\t2024-12-31 01:00 (UTC+1)\tSome(1735603200)",
            ],
        ),
    ];
}
