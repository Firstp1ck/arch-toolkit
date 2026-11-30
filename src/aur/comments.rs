//! AUR package comments fetching via web scraping.

use crate::aur::validation::validate_package_name;
use crate::cache::cache_key_comments;
use crate::client::{
    ArchClient, extract_retry_after, is_archlinux_url, note_archlinux_request_start,
    rate_limit_archlinux, record_archlinux_response, retry_archlinux_with_policy,
};
use crate::error::{ArchToolkitError, Result};
use crate::types::AurComment;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime};
use reqwest::Client as ReqwestClient;
use reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, HeaderMap, HeaderValue};
use scraper::{ElementRef, Html, Selector};
use std::collections::{HashMap, HashSet};
use tracing::debug;

/// Maximum accepted AUR comments response body size in bytes.
const MAX_AUR_COMMENTS_RESPONSE_BYTES: usize = 10 * 1024 * 1024;

/// Context for extracting comment data from HTML elements.
struct CommentExtractionContext<'a> {
    /// Selector for date elements
    date_selector: &'a Selector,
    /// Package name for URL construction
    pkgname: &'a str,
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

/// What: Compiled selectors used while parsing a comments page.
///
/// Inputs:
/// - Built by `compile_comment_selectors`.
///
/// Output:
/// - Selectors shared by the page walk and the per-comment extraction.
///
/// Details:
/// - `walk` limits the page walk to section headings and content divs.
struct CommentSelectors {
    /// `h4.comment-header`
    header: Selector,
    /// `a.date`
    date: Selector,
    /// `h2, h3, h4, div[id]`
    walk: Selector,
    /// `div.article-content`
    content: Selector,
}

/// What: Everything `parse_comments_html` needs from one document walk.
///
/// Inputs:
/// - Built by `index_comment_page`.
///
/// Output:
/// - Headers in document order with their section, content divs by id, and
///   which section headings exist.
///
/// Details:
/// - `contents` keeps the first div for a duplicated id (matches the old
///   `select(..).next()` behavior).
struct CommentPageIndex<'a> {
    /// Comment headers in tree order with the section they sit in.
    headers: Vec<(ElementRef<'a>, CommentSection)>,
    /// Content divs keyed by their `comment-<n>-content` id.
    contents: HashMap<&'a str, ElementRef<'a>>,
    /// Whether a "Pinned Comments" section heading exists.
    has_pinned_heading: bool,
    /// Whether a "Latest Comments" section heading exists.
    has_latest_heading: bool,
}

/// What: Compile the selectors needed to parse a comments page.
///
/// Inputs:
/// - `pkgname`: Package name for error context.
///
/// Output:
/// - `Ok(CommentSelectors)`, or `Err(ArchToolkitError::Parse)` naming the selector.
///
/// Details:
/// - The selectors are constants; an error here indicates a scraper regression.
fn compile_comment_selectors(pkgname: &str) -> Result<CommentSelectors> {
    let compile = |kind: &str, css: &str| {
        Selector::parse(css).map_err(|error| {
            ArchToolkitError::Parse(format!(
                "failed to parse AUR comments for package '{pkgname}' {kind} selector: {error}"
            ))
        })
    };
    Ok(CommentSelectors {
        header: compile("header", "h4.comment-header")?,
        date: compile("date", "a.date")?,
        walk: compile("heading", "h2, h3, h4, div[id]")?,
        content: compile("content", "div.article-content")?,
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

/// What: Return the id of a comment content div.
///
/// Inputs:
/// - `element`: Element matched by the walk selector.
///
/// Output:
/// - `Some(id)` for a `div` whose id is `comment-…-content`, otherwise `None`.
///
/// Details:
/// - Matches by id only, like the per-comment id selector it replaces.
fn content_div_id(element: ElementRef<'_>) -> Option<&str> {
    let value = element.value();
    if value.name() != "div" {
        return None;
    }
    value
        .id()
        .filter(|id| id.starts_with("comment-") && id.ends_with("-content"))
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
    let elements = document
        .tree
        .root()
        .descendants()
        .filter_map(ElementRef::wrap);
    for element in elements.filter(|element| selectors.walk.matches(element)) {
        if let Some(id) = content_div_id(element) {
            index.contents.entry(id).or_insert(element);
        } else if selectors.header.matches(&element) {
            index.headers.push((element, section));
        } else if let Some(kind) = heading_section(element, selectors) {
            section = kind;
            index.has_pinned_heading |= kind == CommentSection::Pinned;
            index.has_latest_heading |= kind == CommentSection::Latest;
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
    let selectors = compile_comment_selectors(pkgname)?;
    let index = index_comment_page(&document, &selectors);
    let pinning_enabled = index.has_pinned_heading && index.has_latest_heading;
    let context = CommentExtractionContext {
        date_selector: &selectors.date,
        pkgname,
    };

    let mut seen_comment_ids = HashSet::new();
    let mut comments = Vec::new();
    for (header, section) in &index.headers {
        let comment_id = header.value().attr("id");
        if let Some(id) = comment_id
            && !seen_comment_ids.insert(id)
        {
            continue;
        }
        let content_div = comment_id
            .filter(|id| id.starts_with("comment-"))
            .and_then(|id| index.contents.get(format!("{id}-content").as_str()))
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
    let base_url = format!("https://aur.archlinux.org/packages/{}", context.pkgname);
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

    // Parse date to timestamp
    let date_timestamp = parse_date_to_timestamp(&date_text);
    if date_timestamp.is_none() && !date_text.is_empty() {
        debug!(
            pkgname = %context.pkgname,
            author = %author,
            date_text = %date_text,
            "Failed to parse comment date to timestamp"
        );
    }

    // Convert UTC date to local timezone for display
    let local_date = convert_utc_to_local_date(&date_text);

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
    // Separate pinned and regular comments
    let mut pinned_comments: Vec<AurComment> =
        comments.iter().filter(|c| c.pinned).cloned().collect();
    let mut regular_comments: Vec<AurComment> =
        comments.into_iter().filter(|c| !c.pinned).collect();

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

/// What: Convert UTC date string from AUR to local timezone string.
///
/// Inputs:
/// - `utc_date_str`: UTC date string from AUR page (e.g., "2025-05-15 03:55 (UTC)").
///
/// Output:
/// - Local timezone date string formatted as "YYYY-MM-DD HH:MM (TZ)" where TZ is local timezone abbreviation.
/// - Returns original string if parsing fails.
///
/// Details:
/// - Parses UTC date from AUR format
/// - Converts to local timezone using system timezone
/// - Formats with local timezone abbreviation
fn convert_utc_to_local_date(utc_date_str: &str) -> String {
    let utc_date_str = utc_date_str.trim();

    // AUR format: "YYYY-MM-DD HH:MM (UTC)" or "YYYY-MM-DD HH:MM (CEST)" etc.
    // Try to parse the date/time part before the timezone
    if let Some(tz_start) = utc_date_str.rfind('(') {
        let date_time_part = utc_date_str[..tz_start].trim();

        // Try parsing "YYYY-MM-DD HH:MM" format as UTC
        if let Ok(naive_dt) = NaiveDateTime::parse_from_str(date_time_part, "%Y-%m-%d %H:%M") {
            // Treat as UTC and convert to local timezone
            let utc_dt = naive_dt.and_utc();
            let local_dt = utc_dt.with_timezone(&Local);

            // Format with local timezone
            let formatted = local_dt.format("%Y-%m-%d %H:%M");

            // Get timezone abbreviation
            let tz_abbr = get_timezone_abbreviation(&local_dt);

            return format!("{formatted} ({tz_abbr})");
        }
    }

    // If parsing fails, return original string
    utc_date_str.to_string()
}

/// What: Get timezone abbreviation (CEST, CET, PST, etc.) for a local datetime.
///
/// Inputs:
/// - `local_dt`: Local datetime to get timezone for.
///
/// Output:
/// - Timezone abbreviation string (e.g., "CEST", "CET", "UTC+2").
///
/// Details:
/// - First tries chrono's %Z format specifier
/// - Falls back to TZ environment variable parsing
/// - Finally falls back to UTC offset format
fn get_timezone_abbreviation(local_dt: &DateTime<Local>) -> String {
    // Try chrono's %Z format specifier first
    let tz_from_format = local_dt.format("%Z").to_string();

    // Check if %Z gave us a valid abbreviation (3-6 chars, alphabetic)
    if !tz_from_format.is_empty()
        && tz_from_format.len() >= 3
        && tz_from_format.len() <= 6
        && tz_from_format.chars().all(char::is_alphabetic)
        && !tz_from_format.starts_with("UTC")
    {
        return tz_from_format;
    }

    // Try to get timezone from TZ environment variable
    if let Ok(tz_env) = std::env::var("TZ") {
        // Extract timezone abbreviation from TZ variable
        if let Some(tz_name) = tz_env.rsplit('/').next() {
            // Check if it looks like a timezone abbreviation (3-6 uppercase letters)
            if tz_name.len() >= 3
                && tz_name.len() <= 6
                && tz_name.chars().all(|c| c.is_uppercase() || c == '-')
            {
                // Extract just the abbreviation part (before any offset)
                let abbr = tz_name.split('-').next().unwrap_or(tz_name);
                if abbr.len() >= 3 && abbr.chars().all(char::is_alphabetic) {
                    return abbr.to_string();
                }
            }
        }
    }

    // Fallback: Use UTC offset format
    let offset_secs = local_dt.offset().local_minus_utc();
    let hours = offset_secs / 3600;
    let minutes = (offset_secs.abs() % 3600) / 60;

    if offset_secs == 0 {
        "UTC".to_string()
    } else if minutes == 0 {
        format!("UTC{hours:+}")
    } else {
        format!("UTC{hours:+}:{minutes:02}")
    }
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
/// - AUR uses format: "YYYY-MM-DD HH:MM (TZ)" where TZ is timezone abbreviation
/// - Returns None if parsing fails (will use string comparison for sorting)
fn parse_date_to_timestamp(date_str: &str) -> Option<i64> {
    let date_str = date_str.trim();

    // Skip empty strings early
    if date_str.is_empty() {
        return None;
    }

    // AUR format: "YYYY-MM-DD HH:MM (UTC)" or "YYYY-MM-DD HH:MM (CEST)" etc.
    // Try to parse the date/time part before the timezone
    if let Some(tz_start) = date_str.rfind('(') {
        let date_time_part = date_str[..tz_start].trim();

        // Try parsing "YYYY-MM-DD HH:MM" format
        if let Ok(dt) = NaiveDateTime::parse_from_str(date_time_part, "%Y-%m-%d %H:%M") {
            // AUR dates are in UTC, so we can treat them as UTC
            return Some(dt.and_utc().timestamp());
        }

        // Try with seconds: "YYYY-MM-DD HH:MM:SS"
        if let Ok(dt) = NaiveDateTime::parse_from_str(date_time_part, "%Y-%m-%d %H:%M:%S") {
            return Some(dt.and_utc().timestamp());
        }
    }

    // Try ISO 8601-like format: "YYYY-MM-DD HH:MM:SS"
    if let Ok(dt) = NaiveDateTime::parse_from_str(date_str, "%Y-%m-%d %H:%M:%S") {
        return Some(dt.and_utc().timestamp());
    }

    // Try ISO 8601 format: "YYYY-MM-DDTHH:MM:SS" (with T separator)
    if let Ok(dt) = NaiveDateTime::parse_from_str(date_str, "%Y-%m-%dT%H:%M:%S") {
        return Some(dt.and_utc().timestamp());
    }

    // Try ISO 8601 with timezone: "YYYY-MM-DDTHH:MM:SSZ" or "YYYY-MM-DDTHH:MM:SS+HH:MM"
    if let Ok(dt) = DateTime::parse_from_str(date_str, "%Y-%m-%dT%H:%M:%S%z") {
        return Some(dt.timestamp());
    }

    // Try date-only format: "YYYY-MM-DD"
    if let Ok(d) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        && let Some(dt) = d.and_hms_opt(0, 0, 0)
    {
        return Some(dt.and_utc().timestamp());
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
    let p_selector = Selector::parse("p").ok();
    if let Some(ref p_sel) = p_selector {
        let paragraphs: Vec<_> = element.select(p_sel).collect();
        if !paragraphs.is_empty() {
            for (i, p) in paragraphs.iter().enumerate() {
                if i > 0 {
                    result.push_str("\n\n");
                }
                result.push_str(&format_text_node(p));
            }
            return result;
        }
    }

    // If no paragraphs, process as a single text node
    format_text_node(&element)
}

/// Format a single HTML element to text with markdown-like syntax.
fn format_text_node(element: &ElementRef) -> String {
    // Simple approach: extract all text and format common HTML tags
    let mut result = element.html();

    // Process <pre> blocks (code blocks)
    let pre_selector = Selector::parse("pre").ok();
    if let Some(ref pre_sel) = pre_selector {
        for pre in element.select(pre_sel) {
            let text = pre.text().collect::<String>();
            let pre_html = pre.html();
            let replacement = format!("```\n{}\n```", text.trim());
            result = result.replace(&pre_html, &replacement);
        }
    }

    // Process <a> tags (links)
    let a_selector = Selector::parse("a").ok();
    if let Some(ref a_sel) = a_selector {
        for link in element.select(a_sel) {
            let text = link.text().collect::<String>().trim().to_string();
            if let Some(href) = link.value().attr("href") {
                let link_html = link.html();
                let replacement = format!("[{text}]({href})");
                result = result.replace(&link_html, &replacement);
            }
        }
    }

    // Process <strong> and <b> tags (bold)
    let strong_selector = Selector::parse("strong, b").ok();
    if let Some(ref strong_sel) = strong_selector {
        for bold in element.select(strong_sel) {
            let text = bold.text().collect::<String>().trim().to_string();
            if !text.is_empty() {
                let bold_html = bold.html();
                let replacement = format!("**{text}**");
                result = result.replace(&bold_html, &replacement);
            }
        }
    }

    // Process <em> and <i> tags (italic)
    let em_selector = Selector::parse("em, i").ok();
    if let Some(ref em_sel) = em_selector {
        for italic in element.select(em_sel) {
            let text = italic.text().collect::<String>().trim().to_string();
            if !text.is_empty() {
                let italic_html = italic.html();
                let replacement = format!("*{text}*");
                result = result.replace(&italic_html, &replacement);
            }
        }
    }

    // Process <code> tags
    let code_selector = Selector::parse("code").ok();
    if let Some(ref code_sel) = code_selector {
        for code in element.select(code_sel) {
            let text = code.text().collect::<String>().trim().to_string();
            if !text.is_empty() {
                let code_html = code.html();
                let replacement = format!("`{text}`");
                result = result.replace(&code_html, &replacement);
            }
        }
    }

    // Parse the modified HTML and extract text (this removes remaining HTML tags)
    let temp_doc = Html::parse_fragment(&result);
    let text_result = temp_doc.root_element().text().collect::<String>();

    // Replace <br> with newlines
    text_result
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ArchToolkitError;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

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
        let html = page_of(&[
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
        ]);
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
}
