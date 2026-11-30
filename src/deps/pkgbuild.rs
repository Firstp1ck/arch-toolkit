//! Parser for PKGBUILD files.
//!
//! This module provides functions for parsing PKGBUILD files, which are
//! bash scripts that define how Arch Linux packages are built.
//!
//! The parser extracts dependency arrays (depends, makedepends, checkdepends, optdepends)
//! and conflicts from PKGBUILD content. A small lexer applies bash's quoting, escaping and
//! comment rules to array bodies; the text is never executed or expanded.

use std::collections::HashSet;

use crate::deps::parse::parse_dep_spec;
use crate::types::dependency::PackageDependencies;

/// What: Parse dependencies from PKGBUILD content.
///
/// Inputs:
/// - `pkgbuild`: Raw PKGBUILD file content.
///
/// Output:
/// - Returns a tuple of (depends, makedepends, checkdepends, optdepends) vectors.
///
/// Details:
/// - Parses bash array syntax: `depends=('foo' 'bar>=1.2')` (single-line)
/// - Also handles `depends+=` patterns used in functions like `package()`
/// - Handles both quoted and unquoted dependencies
/// - Also handles multi-line arrays:
///   ```text
///   depends=(
///       'foo'   # comments, quotes and `)` inside quotes are handled
///       'bar>=1.2'
///   )
///   ```
/// - Follows bash word rules inside the array: adjacent quoted parts join, `\` escapes outside
///   single quotes, comments start at an unquoted `#`. A quoted value spanning lines is joined
///   with one space. The text is never executed; variables stay unexpanded.
/// - An unterminated quote consumes the rest of the file (bash rejects such a file).
/// - Filters out .so files (virtual packages) and invalid package names; for optional
///   dependencies only the part before `: ` is validated.
/// - Only parses specific dependency fields (depends, makedepends, checkdepends, optdepends).
///   `<field>_<arch>` arrays are ignored; use [`parse_pkgbuild_deps_for`] for them.
/// - Deduplicates dependencies (returns unique list)
#[must_use]
pub fn parse_pkgbuild_deps(pkgbuild: &str) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    let mut fields = DependencyFields::default();
    for (field, values) in collect_arrays(pkgbuild, base_dependency_field) {
        fields.extend(field, values);
    }
    fields.into_parts()
}

/// What: Dependencies declared in PKGBUILD text for one architecture.
///
/// Inputs:
/// - `pkgbuild`: Raw PKGBUILD file content.
/// - `arch`: pacman architecture name such as `"x86_64"` (see
///   [`host_architecture`](crate::deps::host_architecture)); `""` or `"any"` selects no
///   architecture-specific arrays.
///
/// Output:
/// - The four dependency lists in declaration order, deduplicated.
///
/// Details:
/// - Reads `<field>` and `<field>_<arch>` arrays (with `=` or `+=`) in source order, with the
///   same lexer and filters as [`parse_pkgbuild_deps`]; `parse_pkgbuild_deps_for(t, "")`
///   equals `parse_pkgbuild_deps(t)`.
/// - Arrays assigned inside `package_*()` functions are included, so for a split PKGBUILD
///   the result is the union over all outputs. Use
///   [`parse_srcinfo_deps_for`](crate::deps::parse_srcinfo_deps_for) for one output.
/// - The text is never executed; conditionals and variables are not evaluated.
/// - Added in 0.4.0.
#[must_use]
pub fn parse_pkgbuild_deps_for(pkgbuild: &str, arch: &str) -> PackageDependencies {
    let select =
        |key: &str| base_dependency_field(key).or_else(|| arch_dependency_field(key, arch));
    let mut fields = DependencyFields::default();
    for (field, values) in collect_arrays(pkgbuild, select) {
        fields.extend(field, values);
    }
    let (depends, makedepends, checkdepends, optdepends) = fields.into_parts();
    PackageDependencies::new(depends, makedepends, checkdepends, optdepends)
}

/// What: Map an architecture-specific array name to its dependency field.
///
/// Inputs:
/// - `key`: Array name with any trailing `+` already removed.
/// - `arch`: Selected architecture.
///
/// Output:
/// - The field for `<field>_<arch>`; `None` for other names, or when `arch` is `""` or
///   `"any"`.
///
/// Details:
/// - Compares by suffix stripping, so no key string is allocated.
fn arch_dependency_field(key: &str, arch: &str) -> Option<DependencyField> {
    if arch.is_empty() || arch == "any" {
        return None;
    }
    let family = key.strip_suffix(arch)?.strip_suffix('_')?;
    base_dependency_field(family)
}

/// What: Dependency field selected by a PKGBUILD array declaration.
///
/// Inputs:
/// - Produced by [`base_dependency_field`].
///
/// Output:
/// - Selects one of the four dependency vectors.
///
/// Details:
/// - Keeps field dispatch separate from parsing so the main parser remains below complexity limits.
#[derive(Clone, Copy)]
enum DependencyField {
    /// Runtime dependencies.
    Runtime,
    /// Build-time dependencies.
    Make,
    /// Test dependencies.
    Check,
    /// Optional runtime integrations.
    Optional,
}

/// What: Map an array name to its dependency field.
///
/// Inputs:
/// - `key`: Array name with any trailing `+` already removed.
///
/// Output:
/// - The field for `depends`, `makedepends`, `checkdepends` or `optdepends`; `None` otherwise.
///
/// Details:
/// - Exact match only, so `depends_x86_64` is not selected.
fn base_dependency_field(key: &str) -> Option<DependencyField> {
    match key {
        "depends" => Some(DependencyField::Runtime),
        "makedepends" => Some(DependencyField::Make),
        "checkdepends" => Some(DependencyField::Check),
        "optdepends" => Some(DependencyField::Optional),
        _ => None,
    }
}

/// What: Accumulate parsed dependency fields while preserving insertion order.
///
/// Inputs:
/// - Populated by [`DependencyFields::extend`].
///
/// Output:
/// - Four deduplicated dependency vectors.
///
/// Details:
/// - Each field owns an independent seen set because the same package may validly occur in
///   different dependency categories.
#[derive(Default)]
struct DependencyFields {
    /// Runtime dependencies and their deduplication set.
    depends: (Vec<String>, HashSet<String>),
    /// Build dependencies and their deduplication set.
    makedepends: (Vec<String>, HashSet<String>),
    /// Test dependencies and their deduplication set.
    checkdepends: (Vec<String>, HashSet<String>),
    /// Optional dependencies and their deduplication set.
    optdepends: (Vec<String>, HashSet<String>),
}

impl DependencyFields {
    /// What: Add valid, unique values to one dependency field.
    ///
    /// Inputs:
    /// - `field`: Destination dependency category.
    /// - `values`: Raw array values parsed from the declaration.
    ///
    /// Output:
    /// - Updates this accumulator in declaration order.
    ///
    /// Details:
    /// - Invalid names and shared-library dependency tokens retain the historical filtering policy.
    /// - Runtime, make and check values are kept only when the whole value passes
    ///   [`is_valid_dependency`], exactly as in 0.3.0; `: description` has no meaning there.
    /// - An optional value is kept when its dependency specification (see [`dependency_spec`])
    ///   or the whole value passes: a description ending in `)` is kept, and every value 0.3.0
    ///   accepted (such as `r: R support`, whose one-character name the length rule rejects)
    ///   is still kept. The complete value is stored.
    fn extend(&mut self, field: DependencyField, values: Vec<String>) {
        let optional = matches!(field, DependencyField::Optional);
        let destination = match field {
            DependencyField::Runtime => &mut self.depends,
            DependencyField::Make => &mut self.makedepends,
            DependencyField::Check => &mut self.checkdepends,
            DependencyField::Optional => &mut self.optdepends,
        };
        for value in values {
            let value = value.trim();
            if !value.is_empty()
                && (is_valid_dependency(value)
                    || (optional && is_valid_dependency(dependency_spec(value))))
                && destination.1.insert(value.into())
            {
                destination.0.push(value.into());
            }
        }
    }

    /// What: Consume the accumulator and return the public parser tuple.
    ///
    /// Inputs:
    /// - `self`: Completed dependency accumulator.
    ///
    /// Output:
    /// - Runtime, make, check, and optional dependency vectors in that order.
    ///
    /// Details:
    /// - Preserves the existing public return type and ordering contract.
    fn into_parts(self) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
        (
            self.depends.0,
            self.makedepends.0,
            self.checkdepends.0,
            self.optdepends.0,
        )
    }
}

/// What: The dependency specification part of an array value.
///
/// Inputs:
/// - `value`: Trimmed array value such as `cups: printing support` or `foo>=1:2.0`.
///
/// Output:
/// - The text before the first `:` that is followed by whitespace, or the whole value.
///
/// Details:
/// - Same delimiter as makepkg's optdepends lint (`${optdepend%%:[[:space:]]*}`), so epochs
///   such as `foo>=1:2.0` stay part of the specification.
fn dependency_spec(value: &str) -> &str {
    value
        .char_indices()
        .find(|&(index, character)| {
            character == ':'
                && value[index + 1..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace)
        })
        .map_or(value, |(index, _)| &value[..index])
}

/// What: Collect the values of every selected array declaration in PKGBUILD text.
///
/// Inputs:
/// - `pkgbuild`: Raw PKGBUILD text.
/// - `select`: Maps an array name (trailing `+` removed) to a caller field, or `None` to skip.
///
/// Output:
/// - `(field, raw values)` per selected declaration, in source order.
///
/// Details:
/// - Walks the text line by line. A line declares an array when its trimmed text is not empty
///   or a comment, it contains `=`, and the value after `=` starts with `(`.
/// - The array body is read by [`lex_array`] across lines; scanning resumes on the line after
///   the closing `)`, so the rest of that line is ignored. An unclosed array ends the scan.
fn collect_arrays<F: Copy>(
    pkgbuild: &str,
    select: impl Fn(&str) -> Option<F>,
) -> Vec<(F, Vec<String>)> {
    let mut arrays = Vec::new();
    let mut cursor = 0;
    while cursor < pkgbuild.len() {
        let line_end = pkgbuild[cursor..]
            .find('\n')
            .map_or(pkgbuild.len(), |offset| cursor + offset);
        let Some((field, open)) = array_header(&pkgbuild[cursor..line_end], &select) else {
            cursor = line_end + 1;
            continue;
        };
        let body_start = cursor + open + 1;
        let lexed = lex_array(&pkgbuild[body_start..]);
        arrays.push((field, lexed.values));
        if !lexed.closed {
            break;
        }
        let close_end = body_start + lexed.consumed;
        cursor = pkgbuild[close_end..]
            .find('\n')
            .map_or(pkgbuild.len(), |offset| close_end + offset + 1);
    }
    arrays
}

/// What: Recognize an array declaration header on one line.
///
/// Inputs:
/// - `line`: One raw PKGBUILD line without its newline.
/// - `select`: Field selector for the array name.
///
/// Output:
/// - The selected field and the byte index of the opening `(` within `line`.
///
/// Details:
/// - Accepts `name=(` and `name+=(` with surrounding whitespace, the same header rule as
///   0.3.0.
fn array_header<F>(line: &str, select: &impl Fn(&str) -> Option<F>) -> Option<(F, usize)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    let key = key.trim();
    let field = select(key.strip_suffix('+').unwrap_or(key))?;
    let value_start = value.trim_start();
    if !value_start.starts_with('(') {
        return None;
    }
    let equals = line.len() - value.len() - 1;
    Some((field, equals + 1 + (value.len() - value_start.len())))
}

/// What: Result of lexing one array body.
///
/// Inputs:
/// - Produced by [`lex_array`].
///
/// Output:
/// - Raw values, the bytes consumed and whether a closing `)` was found.
///
/// Details:
/// - `consumed` is the index just after the closing `)`, or the input length when unclosed.
struct LexedArray {
    /// Words of the array, unexpanded.
    values: Vec<String>,
    /// Bytes of the input consumed.
    consumed: usize,
    /// Whether the array was closed by an unquoted `)`.
    closed: bool,
}

/// What: Quoting state of the array lexer.
///
/// Inputs:
/// - Changed by [`ArrayLexer`] transitions.
///
/// Output:
/// - Selects the per-state step method.
///
/// Details:
/// - Mirrors bash: unquoted, single-quoted, double-quoted, and comment text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LexState {
    /// Outside quotes.
    Unquoted,
    /// Inside `'…'`.
    Single,
    /// Inside `"…"`.
    Double,
    /// After an unquoted `#` until end of line.
    Comment,
}

/// What: Bash-word lexer for the body of one PKGBUILD array.
///
/// Inputs:
/// - The text after the array's opening `(`.
///
/// Output:
/// - Words collected in `values`.
///
/// Details:
/// - Nothing is executed or expanded. `$(…)` needs no special state: unquoted parentheses
///   change `depth`, so a `)` inside it does not close the array. `${…}` is copied verbatim.
struct ArrayLexer<'a> {
    /// Remaining input characters.
    chars: std::iter::Peekable<std::str::CharIndices<'a>>,
    /// Current quoting state.
    state: LexState,
    /// Completed words.
    values: Vec<String>,
    /// Word being built.
    word: String,
    /// Whether the current word has started (an empty quoted string starts a word).
    word_started: bool,
    /// Unquoted parenthesis nesting depth inside the array.
    depth: usize,
}

/// What: One open boundary inside a `${…}` expansion.
///
/// Inputs:
/// - Pushed by `ArrayLexer::braced_expansion` when it meets an opener.
///
/// Output:
/// - Tells the scanner which character closes the innermost construct.
///
/// Details:
/// - Single-quoted, ANSI-C (`$'…'`) and backtick spans are copied in one step and need no
///   frame.
#[derive(Clone, Copy)]
enum ExpansionFrame {
    /// `${…}` or an unquoted `{…}` inside one; closed by `}`.
    Brace,
    /// `$(…)` or a parenthesis inside one; closed by `)`.
    Paren,
    /// A double-quoted span; closed by `"`.
    Double,
}

/// What: Lex one array body.
///
/// Inputs:
/// - `rest`: Text after the opening `(`.
///
/// Output:
/// - [`LexedArray`] with the words and the closing position.
///
/// Details:
/// - At EOF the pending word is kept and `closed` is `false`.
fn lex_array(rest: &str) -> LexedArray {
    let mut lexer = ArrayLexer {
        chars: rest.char_indices().peekable(),
        state: LexState::Unquoted,
        values: Vec::new(),
        word: String::new(),
        word_started: false,
        depth: 0,
    };
    while let Some((index, character)) = lexer.chars.next() {
        let closed = match lexer.state {
            LexState::Unquoted => lexer.unquoted(character),
            LexState::Single => {
                lexer.single(character);
                false
            }
            LexState::Double => {
                lexer.double(character);
                false
            }
            LexState::Comment => {
                lexer.comment(character);
                false
            }
        };
        if closed {
            lexer.finish_word();
            return LexedArray {
                values: lexer.values,
                consumed: index + 1,
                closed: true,
            };
        }
    }
    lexer.finish_word();
    LexedArray {
        values: lexer.values,
        consumed: rest.len(),
        closed: false,
    }
}

impl ArrayLexer<'_> {
    /// What: Append one character to the current word.
    ///
    /// Inputs:
    /// - `character`: Character to append.
    ///
    /// Output:
    /// - Extends the word and marks it started.
    ///
    /// Details:
    /// - Shared by every state that keeps text.
    fn push(&mut self, character: char) {
        self.word.push(character);
        self.word_started = true;
    }

    /// What: End the current word.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Moves a started word into `values`.
    ///
    /// Details:
    /// - An empty quoted word (`''`) is kept here and dropped by the caller's filter.
    fn finish_word(&mut self) {
        if self.word_started {
            self.values.push(std::mem::take(&mut self.word));
            self.word_started = false;
        }
    }

    /// What: Consume the next character when it equals `expected`.
    ///
    /// Inputs:
    /// - `expected`: Character to match.
    ///
    /// Output:
    /// - `true` when it was consumed.
    ///
    /// Details:
    /// - Used for two-character sequences such as `\` + newline.
    fn next_is(&mut self, expected: char) -> bool {
        self.chars
            .next_if(|&(_, character)| character == expected)
            .is_some()
    }

    /// What: Handle one character outside quotes.
    ///
    /// Inputs:
    /// - `character`: Current character.
    ///
    /// Output:
    /// - `true` when this character is the array's closing `)`.
    ///
    /// Details:
    /// - Whitespace ends a word, `#` at a word start begins a comment, quotes change state,
    ///   `\` escapes the next character (and joins lines before a newline). `$'…'` and
    ///   `` `…` `` are copied verbatim with their own escape rules, so `$'it\'s'` does not
    ///   leave a quote open; such words are dropped later by the name filter.
    fn unquoted(&mut self, character: char) -> bool {
        match character {
            '\'' => {
                self.word_started = true;
                self.state = LexState::Single;
            }
            '"' => {
                self.word_started = true;
                self.state = LexState::Double;
            }
            '#' if !self.word_started => self.state = LexState::Comment,
            '\\' => self.unquoted_escape(),
            '$' if self.next_is('{') => self.braced_expansion(),
            '$' if self.next_is('\'') => {
                self.push('$');
                self.push('\'');
                self.copy_escaped_span('\'');
            }
            '`' => {
                self.push('`');
                self.copy_escaped_span('`');
            }
            '(' => {
                self.depth += 1;
                self.push('(');
            }
            ')' if self.depth == 0 => return true,
            ')' => {
                self.depth -= 1;
                self.push(')');
            }
            _ if character.is_whitespace() => self.finish_word(),
            _ => self.push(character),
        }
        false
    }

    /// What: Handle `\` outside quotes.
    ///
    /// Inputs:
    /// - None; reads the escaped character.
    ///
    /// Output:
    /// - Appends the escaped character, or nothing for a line continuation.
    ///
    /// Details:
    /// - A trailing `\` at EOF is kept literally.
    fn unquoted_escape(&mut self) {
        match self.chars.next() {
            Some((_, '\n')) => {}
            Some((_, escaped)) => self.push(escaped),
            None => self.push('\\'),
        }
    }

    /// What: Copy a `${…}` parameter expansion verbatim.
    ///
    /// Inputs:
    /// - None; the `$` and `{` were consumed.
    ///
    /// Output:
    /// - Appends `${`, the body and the matching `}`, or the rest of the input when the
    ///   expansion is unterminated.
    ///
    /// Details:
    /// - Bash finds the end of `${…}` while honoring quotes, escapes and nested `${…}`/`$(…)`,
    ///   so `${name#'}'}` ends at the last `}`. Quote state inside the expansion stays local
    ///   and never reaches the enclosing array. `$'…'` and `` `…` `` spans follow their own
    ///   escape rules (see [`Self::copy_escaped_span`]). An explicit frame stack bounds memory use
    ///   without recursion. Nothing is expanded; the `$` filter drops the word later.
    fn braced_expansion(&mut self) {
        self.push('$');
        self.push('{');
        let mut frames = vec![ExpansionFrame::Brace];
        while let Some(&frame) = frames.last() {
            let Some((_, character)) = self.chars.next() else {
                return;
            };
            self.word.push(character);
            match (frame, character) {
                (_, '\\') => self.copy_escaped(),
                (_, '`') => self.copy_escaped_span('`'),
                (_, '$') => self.open_nested_expansion(frame, &mut frames),
                (ExpansionFrame::Double, '"')
                | (ExpansionFrame::Brace, '}')
                | (ExpansionFrame::Paren, ')') => {
                    frames.pop();
                }
                (ExpansionFrame::Double, _) => {}
                (_, '\'') => self.copy_single_quoted(),
                (_, '"') => frames.push(ExpansionFrame::Double),
                (ExpansionFrame::Brace, '{') => frames.push(ExpansionFrame::Brace),
                (ExpansionFrame::Paren, '(') => frames.push(ExpansionFrame::Paren),
                _ => {}
            }
        }
    }

    /// What: Copy the character after a `\` inside an expansion.
    ///
    /// Inputs:
    /// - None; the `\` was already copied.
    ///
    /// Output:
    /// - Appends the escaped character, if any.
    ///
    /// Details:
    /// - The escaped character never changes the expansion's structure.
    fn copy_escaped(&mut self) {
        if let Some((_, escaped)) = self.chars.next() {
            self.word.push(escaped);
        }
    }

    /// What: Copy a single-quoted span inside an expansion.
    ///
    /// Inputs:
    /// - None; the opening `'` was already copied.
    ///
    /// Output:
    /// - Appends the span through the closing `'`, or to EOF.
    ///
    /// Details:
    /// - Braces, parentheses, `$` and `\` are literal inside single quotes.
    fn copy_single_quoted(&mut self) {
        for (_, character) in self.chars.by_ref() {
            self.word.push(character);
            if character == '\'' {
                return;
            }
        }
    }

    /// What: Copy a backtick or ANSI-C quoted span verbatim.
    ///
    /// Inputs:
    /// - `close`: Closing character, `` ` `` or `'`; the opener was already copied.
    ///
    /// Output:
    /// - Appends the span through the first unescaped `close`, or to EOF.
    ///
    /// Details:
    /// - Inside both a legacy `` `…` `` substitution and a `$'…'` string, `\` escapes the next
    ///   character (so `\'` or `` \` `` does not close the span) and quotes, braces and
    ///   parentheses are not structural, as in bash's word scanner. Nothing is executed or
    ///   unescaped.
    fn copy_escaped_span(&mut self, close: char) {
        while let Some((_, character)) = self.chars.next() {
            self.push(character);
            if character == '\\' {
                if let Some((_, escaped)) = self.chars.next() {
                    self.push(escaped);
                }
            } else if character == close {
                return;
            }
        }
    }

    /// What: Enter a nested `${…}`, `$(…)` or `$'…'` inside an expansion.
    ///
    /// Inputs:
    /// - `frame`: Innermost open frame.
    /// - `frames`: Open expansion frames; the `$` was already copied.
    ///
    /// Output:
    /// - Copies `{` or `(` and pushes the matching frame, or copies an ANSI-C span;
    ///   otherwise does nothing.
    ///
    /// Details:
    /// - A lone `$` (for example `$name`) has no boundary of its own. Inside a double-quoted
    ///   frame `$'` is literal, so the `'` is left to the caller.
    fn open_nested_expansion(&mut self, frame: ExpansionFrame, frames: &mut Vec<ExpansionFrame>) {
        if self.next_is('{') {
            self.word.push('{');
            frames.push(ExpansionFrame::Brace);
        } else if self.next_is('(') {
            self.word.push('(');
            frames.push(ExpansionFrame::Paren);
        } else if !matches!(frame, ExpansionFrame::Double) && self.next_is('\'') {
            self.word.push('\'');
            self.copy_escaped_span('\'');
        }
    }

    /// What: Handle one character inside single quotes.
    ///
    /// Inputs:
    /// - `character`: Current character.
    ///
    /// Output:
    /// - Appends it, folds a newline, or closes the quote.
    ///
    /// Details:
    /// - No escapes exist inside single quotes.
    fn single(&mut self, character: char) {
        match character {
            '\'' => self.state = LexState::Unquoted,
            '\n' => self.fold_line(),
            _ => self.push(character),
        }
    }

    /// What: Handle one character inside double quotes.
    ///
    /// Inputs:
    /// - `character`: Current character.
    ///
    /// Output:
    /// - Appends it, folds a newline, handles `\`, or closes the quote.
    ///
    /// Details:
    /// - `\` escapes only `$`, `` ` ``, `"`, `\` and newline, as in bash; `'`, `#`, `(` and
    ///   `)` are literal. A `` `…` `` substitution is copied verbatim, so a `"` inside it does
    ///   not close the quote.
    fn double(&mut self, character: char) {
        match character {
            '"' => self.state = LexState::Unquoted,
            '\\' => self.double_escape(),
            '`' => {
                self.push('`');
                self.copy_escaped_span('`');
            }
            '\n' => self.fold_line(),
            _ => self.push(character),
        }
    }

    /// What: Handle `\` inside double quotes.
    ///
    /// Inputs:
    /// - None; may consume the escaped character.
    ///
    /// Output:
    /// - Appends the escaped character, nothing for a line continuation, or a literal `\`.
    ///
    /// Details:
    /// - For any other following character the `\` is kept and that character is handled by
    ///   the next step.
    fn double_escape(&mut self) {
        let escaped = self
            .chars
            .next_if(|&(_, next)| matches!(next, '$' | '`' | '"' | '\\' | '\n'));
        match escaped {
            Some((_, '\n')) => {}
            Some((_, next)) => self.push(next),
            None => self.push('\\'),
        }
    }

    /// What: Handle one character inside a comment.
    ///
    /// Inputs:
    /// - `character`: Current character.
    ///
    /// Output:
    /// - Returns to unquoted text at the newline.
    ///
    /// Details:
    /// - Quotes and parentheses inside comments have no effect.
    fn comment(&mut self, character: char) {
        if character == '\n' {
            self.state = LexState::Unquoted;
            self.finish_word();
        }
    }

    /// What: Fold a newline inside a quoted value into one space.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Trims trailing blanks from the word, appends one space and skips the next line's
    ///   leading blanks.
    ///
    /// Details:
    /// - Keeps 0.3.0's multi-line join and matches makepkg's `.SRCINFO` whitespace
    ///   normalization; other internal whitespace is unchanged.
    fn fold_line(&mut self) {
        let kept = self.word.trim_end_matches([' ', '\t', '\r']).len();
        self.word.truncate(kept);
        self.push(' ');
        while self
            .chars
            .next_if(|&(_, next)| matches!(next, ' ' | '\t'))
            .is_some()
        {}
    }
}

/// What: Parse conflicts from PKGBUILD content.
///
/// Inputs:
/// - `pkgbuild`: Raw PKGBUILD file content.
///
/// Output:
/// - Returns a vector of conflicting package names (without version constraints).
///
/// Details:
/// - Parses bash array syntax: `conflicts=('foo' 'bar')` (single-line)
/// - Also handles `conflicts+=` patterns used in functions like `package()`
/// - Handles both quoted and unquoted conflicts
/// - Also handles multi-line arrays, including an entry on the `conflicts=(` line:
///   ```text
///   conflicts=('foo'
///       'bar'   # comments and quotes are handled
///   )
///   ```
/// - Uses the same lexer as [`parse_pkgbuild_deps`]; the text is never executed.
/// - `conflicts_<arch>` arrays are ignored.
/// - Filters out .so files (virtual packages) and invalid package names
/// - Extracts package names from version constraints (e.g., "jujutsu-git>=1.0" -> "jujutsu-git")
/// - Deduplicates conflicts (returns unique list)
#[must_use]
pub fn parse_pkgbuild_conflicts(pkgbuild: &str) -> Vec<String> {
    let mut conflicts = Vec::new();
    let mut seen = HashSet::new();
    let arrays = collect_arrays(pkgbuild, |key| (key == "conflicts").then_some(()));
    for conflict in arrays.into_iter().flat_map(|((), values)| values) {
        let conflict = conflict.trim();
        if conflict.is_empty() || !is_valid_dependency(conflict) {
            continue;
        }
        let spec = parse_dep_spec(conflict);
        if !spec.name.is_empty() && seen.insert(spec.name.clone()) {
            conflicts.push(spec.name);
        }
    }
    conflicts
}

/// What: Check if a dependency string is valid (not a .so file, has valid format).
///
/// Inputs:
/// - `dep`: Dependency string to validate.
///
/// Output:
/// - Returns `true` if the dependency appears to be valid, `false` otherwise.
///
/// Details:
/// - Filters out .so files (virtual packages)
/// - Filters out names ending with ) (parsing errors)
/// - Filters out names that don't start with alphanumeric or underscore
/// - Filters out names that are too short (< 2 characters)
/// - Requires at least one alphanumeric character
fn is_valid_dependency(dep: &str) -> bool {
    // Filter out .so files (virtual packages)
    let dep_lower = dep.to_lowercase();
    if std::path::Path::new(&dep_lower)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("so"))
        || dep_lower.contains(".so.")
        || dep_lower.contains(".so=")
    {
        return false;
    }

    // Filter out names ending with ) - this is a parsing error
    // But first check if it's actually a valid name with version constraint ending in )
    // like "package>=1.0)" which would be a parsing error
    if dep.ends_with(')') {
        // Check if it might be a valid version constraint that accidentally ends with )
        // If it contains version operators before the ), it's likely a parsing error
        if dep.contains(">=") || dep.contains("<=") || dep.contains("==") {
            // This looks like "package>=1.0)" which is invalid
            return false;
        }
        // Otherwise, it might be "package)" which is also invalid
        return false;
    }

    // Filter out names that don't look like package names
    // Package names should start with alphanumeric or underscore
    let Some(first_char) = dep.chars().next() else {
        return false;
    };
    if !first_char.is_alphanumeric() && first_char != '_' {
        return false;
    }

    // Filter out names that are too short
    if dep.len() < 2 {
        return false;
    }

    // Filter out names containing invalid characters (but allow version operators)
    // Allow: alphanumeric, dash, underscore, and version operators (>=, <=, ==, >, <)
    dep.chars()
        .any(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    // === parse_pkgbuild_deps tests ===

    #[test]
    fn test_parse_pkgbuild_deps_basic() {
        let pkgbuild = r"
pkgname=test-package
pkgver=1.0.0
depends=('foo' 'bar>=1.2')
makedepends=('make' 'gcc')
";

        let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps(pkgbuild);

        assert_eq!(depends.len(), 2);
        assert!(depends.contains(&"foo".to_string()));
        assert!(depends.contains(&"bar>=1.2".to_string()));

        assert_eq!(makedepends.len(), 2);
        assert!(makedepends.contains(&"make".to_string()));
        assert!(makedepends.contains(&"gcc".to_string()));

        assert_eq!(checkdepends.len(), 0);
        assert_eq!(optdepends.len(), 0);
    }

    #[test]
    fn test_parse_pkgbuild_deps_append() {
        let pkgbuild = r#"
pkgname=test-package
pkgver=1.0.0
package() {
    depends+=(foo bar)
    cd $_pkgname
    make DESTDIR="$pkgdir" PREFIX=/usr install
}
"#;

        let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps(pkgbuild);

        assert_eq!(depends.len(), 2);
        assert!(depends.contains(&"foo".to_string()));
        assert!(depends.contains(&"bar".to_string()));

        assert_eq!(makedepends.len(), 0);
        assert_eq!(checkdepends.len(), 0);
        assert_eq!(optdepends.len(), 0);
    }

    #[test]
    fn test_parse_pkgbuild_deps_unquoted() {
        let pkgbuild = r"
pkgname=test-package
depends=(foo bar libcairo.so libdbus-1.so)
";

        let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps(pkgbuild);

        // .so files should be filtered out
        assert_eq!(depends.len(), 2);
        assert!(depends.contains(&"foo".to_string()));
        assert!(depends.contains(&"bar".to_string()));

        assert_eq!(makedepends.len(), 0);
        assert_eq!(checkdepends.len(), 0);
        assert_eq!(optdepends.len(), 0);
    }

    #[test]
    fn test_parse_pkgbuild_deps_multiline() {
        let pkgbuild = r"
pkgname=test-package
depends=(
    'foo'
    'bar>=1.2'
    'baz'
)
";

        let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps(pkgbuild);

        assert_eq!(depends.len(), 3);
        assert!(depends.contains(&"foo".to_string()));
        assert!(depends.contains(&"bar>=1.2".to_string()));
        assert!(depends.contains(&"baz".to_string()));

        assert_eq!(makedepends.len(), 0);
        assert_eq!(checkdepends.len(), 0);
        assert_eq!(optdepends.len(), 0);
    }

    #[test]
    fn test_parse_pkgbuild_deps_makedepends_append() {
        let pkgbuild = r"
pkgname=test-package
build() {
    makedepends+=(cmake ninja)
    cmake -B build
}
";

        let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps(pkgbuild);

        assert_eq!(makedepends.len(), 2);
        assert!(makedepends.contains(&"cmake".to_string()));
        assert!(makedepends.contains(&"ninja".to_string()));

        assert_eq!(depends.len(), 0);
        assert_eq!(checkdepends.len(), 0);
        assert_eq!(optdepends.len(), 0);
    }

    #[test]
    fn test_parse_pkgbuild_deps_jujutsu_git_scenario() {
        let pkgbuild = r"
pkgname=jujutsu-git
pkgver=0.1.0
pkgdesc=Git-compatible VCS that is both simple and powerful
url=https://github.com/martinvonz/jj
license=(Apache-2.0)
arch=(i686 x86_64 armv6h armv7h)
depends=(
    glibc
    libc.so
    libm.so
)
makedepends=(
    libgit2
    libgit2.so
    libssh2
    libssh2.so)
    openssh
    git)
cargo
checkdepends=()
optdepends=()
source=($pkgname::git+$url)
";

        let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps(pkgbuild);

        // depends should only contain glibc, .so files filtered out
        assert_eq!(depends.len(), 1);
        assert!(depends.contains(&"glibc".to_string()));

        // makedepends should contain libgit2, libssh2
        // .so files are filtered out
        // Note: openssh, git), and cargo are after the array closes, so they're not part of makedepends
        assert_eq!(makedepends.len(), 2);
        assert!(makedepends.contains(&"libgit2".to_string()));
        assert!(makedepends.contains(&"libssh2".to_string()));

        assert_eq!(checkdepends.len(), 0);
        assert_eq!(optdepends.len(), 0);
    }

    #[test]
    fn test_parse_pkgbuild_deps_ignore_other_fields() {
        let pkgbuild = r"
pkgname=test-package
pkgver=1.0.0
pkgdesc=Test package description
url=https://example.com
license=(MIT)
arch=(x86_64)
source=($pkgname-$pkgver.tar.gz)
depends=(foo bar)
makedepends=(make)
";

        let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps(pkgbuild);

        // Only depends and makedepends should be parsed
        assert_eq!(depends.len(), 2);
        assert!(depends.contains(&"foo".to_string()));
        assert!(depends.contains(&"bar".to_string()));

        assert_eq!(makedepends.len(), 1);
        assert!(makedepends.contains(&"make".to_string()));

        assert_eq!(checkdepends.len(), 0);
        assert_eq!(optdepends.len(), 0);
    }

    #[test]
    fn test_parse_pkgbuild_deps_filter_invalid_names() {
        // Test filtering of invalid names (using single-line format for reliability)
        let pkgbuild = r"
depends=('valid-package' 'invalid)' '=invalid' 'a' 'valid>=1.0')
";

        let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps(pkgbuild);

        // Only valid package names should remain
        // Note: 'invalid)' should be filtered out (ends with ))
        // Note: '=invalid' should be filtered out (starts with =)
        // Note: 'a' should be filtered out (too short)
        // So we should have: valid-package and valid>=1.0
        assert_eq!(depends.len(), 2);
        assert!(depends.contains(&"valid-package".to_string()));
        assert!(depends.contains(&"valid>=1.0".to_string()));

        assert_eq!(makedepends.len(), 0);
        assert_eq!(checkdepends.len(), 0);
        assert_eq!(optdepends.len(), 0);
    }

    #[test]
    fn test_parse_pkgbuild_deps_deduplicates() {
        let pkgbuild = r"
depends=('foo' 'bar' 'foo' 'baz' 'bar')
";

        let (depends, _, _, _) = parse_pkgbuild_deps(pkgbuild);
        assert_eq!(depends.len(), 3, "Should deduplicate dependencies");
        assert!(depends.contains(&"foo".to_string()));
        assert!(depends.contains(&"bar".to_string()));
        assert!(depends.contains(&"baz".to_string()));
    }

    #[test]
    fn test_parse_pkgbuild_deps_empty() {
        let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps("");
        assert_eq!(depends.len(), 0);
        assert_eq!(makedepends.len(), 0);
        assert_eq!(checkdepends.len(), 0);
        assert_eq!(optdepends.len(), 0);
    }

    #[test]
    fn test_parse_pkgbuild_deps_comments_and_blank_lines() {
        let pkgbuild = r"
# This is a comment
pkgname=test-package

depends=(foo bar)
# Another comment
makedepends=(make)
";

        let (depends, makedepends, _, _) = parse_pkgbuild_deps(pkgbuild);
        assert_eq!(depends.len(), 2);
        assert!(depends.contains(&"foo".to_string()));
        assert!(depends.contains(&"bar".to_string()));
        assert_eq!(makedepends.len(), 1);
        assert!(makedepends.contains(&"make".to_string()));
    }

    #[test]
    fn test_parse_pkgbuild_deps_mixed_quoted_unquoted() {
        let pkgbuild = r"
depends=('quoted' unquoted 'another-quoted' unquoted2)
";

        let (depends, _, _, _) = parse_pkgbuild_deps(pkgbuild);
        assert_eq!(depends.len(), 4);
        assert!(depends.contains(&"quoted".to_string()));
        assert!(depends.contains(&"unquoted".to_string()));
        assert!(depends.contains(&"another-quoted".to_string()));
        assert!(depends.contains(&"unquoted2".to_string()));
    }

    // === parse_pkgbuild_conflicts tests ===

    #[test]
    fn test_parse_pkgbuild_conflicts_basic() {
        let pkgbuild = r"
pkgname=jujutsu-git
pkgver=0.1.0
conflicts=('jujutsu')
";

        let conflicts = parse_pkgbuild_conflicts(pkgbuild);

        assert_eq!(conflicts.len(), 1);
        assert!(conflicts.contains(&"jujutsu".to_string()));
    }

    #[test]
    fn test_parse_pkgbuild_conflicts_multiline() {
        let pkgbuild = r"
pkgname=pacsea-git
pkgver=0.1.0
conflicts=(
    'pacsea'
    'pacsea-bin'
)
";

        let conflicts = parse_pkgbuild_conflicts(pkgbuild);

        assert_eq!(conflicts.len(), 2);
        assert!(conflicts.contains(&"pacsea".to_string()));
        assert!(conflicts.contains(&"pacsea-bin".to_string()));
    }

    #[test]
    fn test_parse_pkgbuild_conflicts_with_versions() {
        let pkgbuild = r"
pkgname=test-package
conflicts=('old-pkg<2.0' 'new-pkg>=3.0')
";

        let conflicts = parse_pkgbuild_conflicts(pkgbuild);

        assert_eq!(conflicts.len(), 2);
        assert!(conflicts.contains(&"old-pkg".to_string()));
        assert!(conflicts.contains(&"new-pkg".to_string()));
    }

    #[test]
    fn test_parse_pkgbuild_conflicts_filter_so() {
        let pkgbuild = r"
pkgname=test-package
conflicts=('foo' 'libcairo.so' 'bar' 'libdbus-1.so=1-64')
";

        let conflicts = parse_pkgbuild_conflicts(pkgbuild);

        // .so files should be filtered out
        assert_eq!(conflicts.len(), 2);
        assert!(conflicts.contains(&"foo".to_string()));
        assert!(conflicts.contains(&"bar".to_string()));
    }

    #[test]
    fn test_parse_pkgbuild_conflicts_deduplicates() {
        let pkgbuild = r"
conflicts=('pkg1' 'pkg2' 'pkg1' 'pkg3')
";

        let conflicts = parse_pkgbuild_conflicts(pkgbuild);
        assert_eq!(conflicts.len(), 3, "Should deduplicate conflicts");
        assert!(conflicts.contains(&"pkg1".to_string()));
        assert!(conflicts.contains(&"pkg2".to_string()));
        assert!(conflicts.contains(&"pkg3".to_string()));
    }

    #[test]
    fn test_parse_pkgbuild_conflicts_empty() {
        let conflicts = parse_pkgbuild_conflicts("");
        assert!(
            conflicts.is_empty(),
            "conflicts should be empty, got {conflicts:?}"
        );
    }

    #[test]
    /// What: Verify multi-line arrays keep the entry on the declaration line.
    ///
    /// Inputs:
    /// - Array whose first entry follows the opening parenthesis and whose
    ///   remaining entries sit on continuation lines.
    ///
    /// Output:
    /// - All entries parsed, including the one on the `optdepends=(` line.
    ///
    /// Details:
    /// - Regression test: the multi-line branch used to discard content after
    ///   the opening parenthesis on the declaration line.
    fn test_multiline_array_keeps_first_line_entry() {
        let pkgbuild = "optdepends=('cups: printing support'\n            'foo: extra feature')\ndepends=('glibc'\n         'gcc-libs'\n)";
        let (depends, _makedepends, _checkdepends, optdepends) = parse_pkgbuild_deps(pkgbuild);
        assert_eq!(
            optdepends,
            vec![
                "cups: printing support".to_string(),
                "foo: extra feature".to_string()
            ]
        );
        assert_eq!(depends, vec!["glibc".to_string(), "gcc-libs".to_string()]);
    }

    /// What: Convert string literals into owned dependency vectors for assertions.
    ///
    /// Inputs:
    /// - `values`: Expected values.
    ///
    /// Output:
    /// - Owned `Vec<String>`.
    ///
    /// Details:
    /// - Keeps the wave 4 lexer tests short.
    fn owned(values: &[&str]) -> Vec<String> {
        values.iter().map(ToString::to_string).collect()
    }

    /// What: A comment containing `)` inside a multi-line array does not end it.
    ///
    /// Inputs:
    /// - `bashref/f1`: `depends=(\n  'glibc' # required )\n  'openssl'\n)`.
    ///
    /// Output:
    /// - depends `[glibc, openssl]` (bash `printf` of the sourced array).
    ///
    /// Details:
    /// - AST-08 reproduction.
    #[test]
    fn ast08_comment_with_paren_keeps_following_entries() {
        let (depends, ..) =
            parse_pkgbuild_deps("depends=(\n  'glibc' # required )\n  'openssl'\n)\n");
        assert_eq!(depends, owned(&["glibc", "openssl"]));
    }

    /// What: A plain comment inside a multi-line array is not a value.
    ///
    /// Inputs:
    /// - `depends=(\n  'glibc' # needed at runtime\n  'openssl'\n)`.
    ///
    /// Output:
    /// - depends `[glibc, openssl]` (bash).
    ///
    /// Details:
    /// - AST-08 reproduction: 0.3.0 split the comment into words such as `needed`.
    #[test]
    fn ast08_comment_without_paren_is_not_a_value() {
        let (depends, ..) =
            parse_pkgbuild_deps("depends=(\n  'glibc' # needed at runtime\n  'openssl'\n)\n");
        assert_eq!(depends, owned(&["glibc", "openssl"]));
    }

    /// What: A `)` inside a quoted optdepends description does not end the array.
    ///
    /// Inputs:
    /// - `bashref/f2`.
    ///
    /// Output:
    /// - optdepends `[cups: printing (optional), sane: scanning]` (bash).
    ///
    /// Details:
    /// - AST-08 reproduction; the description ending in `)` is also kept (W04-R1-1).
    #[test]
    fn ast08_quoted_paren_keeps_later_optdepends() {
        let (_, _, _, optdepends) = parse_pkgbuild_deps(
            "optdepends=(\n  'cups: printing (optional)'\n  'sane: scanning'\n)\n",
        );
        assert_eq!(
            optdepends,
            owned(&["cups: printing (optional)", "sane: scanning"])
        );
    }

    /// What: An apostrophe inside a comment does not open a quote.
    ///
    /// Inputs:
    /// - `depends=(\n  'glibc' # don't drop\n  'openssl'\n)\nmakedepends=(cmake)`.
    ///
    /// Output:
    /// - depends `[glibc, openssl]`, makedepends `[cmake]` (bash).
    ///
    /// Details:
    /// - AST-08 reproduction.
    #[test]
    fn ast08_apostrophe_in_comment_inside_array() {
        let (depends, makedepends, ..) = parse_pkgbuild_deps(
            "depends=(\n  'glibc' # don't drop\n  'openssl'\n)\nmakedepends=(cmake)\n",
        );
        assert_eq!(depends, owned(&["glibc", "openssl"]));
        assert_eq!(makedepends, owned(&["cmake"]));
    }

    /// What: Multi-line `conflicts=` keeps the entry on the declaration line.
    ///
    /// Inputs:
    /// - `bashref/f3`: `conflicts=('foo'\n  'bar')`.
    ///
    /// Output:
    /// - `[foo, bar]` (bash).
    ///
    /// Details:
    /// - AST-09 reproduction: 0.3.0 returned `[bar]`.
    #[test]
    fn ast09_multiline_conflicts_keeps_first_line() {
        assert_eq!(
            parse_pkgbuild_conflicts("conflicts=('foo'\n  'bar')\n"),
            owned(&["foo", "bar"])
        );
    }

    /// What: `<field>_<arch>` arrays are selected for the requested architecture.
    ///
    /// Inputs:
    /// - `bashref/f7`.
    ///
    /// Output:
    /// - `x86_64`: depends `[glibc, libfoo]`, makedepends `[nasm]`,
    ///   optdepends `[vaapi: hw accel (intel)]`; aarch64: depends `[glibc, armonly]`,
    ///   makedepends `[]` (bash `depends + depends_$CARCH`).
    ///
    /// Details:
    /// - AST-10 reproduction against the temporary delegating baseline.
    #[test]
    fn ast10_pkgbuild_arch_arrays() {
        let text = "depends=('glibc')\ndepends_x86_64=('libfoo')\ndepends_aarch64=('armonly')\nmakedepends_x86_64=('nasm')\noptdepends_x86_64=('vaapi: hw accel (intel)')\n";
        let x86 = parse_pkgbuild_deps_for(text, "x86_64");
        assert_eq!(x86.depends, owned(&["glibc", "libfoo"]));
        assert_eq!(x86.makedepends, owned(&["nasm"]));
        assert_eq!(x86.optdepends, owned(&["vaapi: hw accel (intel)"]));
        let arm = parse_pkgbuild_deps_for(text, "aarch64");
        assert_eq!(arm.depends, owned(&["glibc", "armonly"]));
        assert_eq!(arm.makedepends, Vec::<String>::new());
        assert_eq!(arm.optdepends, Vec::<String>::new());
        assert_eq!(
            parse_pkgbuild_deps_for(text, "any"),
            parse_pkgbuild_deps_for(text, "")
        );
        assert_eq!(parse_pkgbuild_deps_for(text, "").depends, owned(&["glibc"]));
    }

    /// What: An optional dependency whose description ends in `)` is kept.
    ///
    /// Inputs:
    /// - `optdepends=('python-kivy: splash dialog support (big picture mode)')`.
    ///
    /// Output:
    /// - The complete entry (makepkg-generated `.SRCINFO` of `proton-ge-custom-bin`).
    ///
    /// Details:
    /// - W04-R1-1: only the specification before `: ` is validated.
    #[test]
    fn optdepends_description_ending_in_paren_kept() {
        let (_, _, _, optdepends) = parse_pkgbuild_deps(
            "optdepends=('python-kivy: splash dialog support (big picture mode)')\n",
        );
        assert_eq!(
            optdepends,
            owned(&["python-kivy: splash dialog support (big picture mode)"])
        );
    }

    /// What: A dependency value without a description that ends in `)` stays rejected.
    ///
    /// Inputs:
    /// - `depends=('invalid)')`.
    ///
    /// Output:
    /// - `[]`, as in 0.3.0.
    ///
    /// Details:
    /// - Preservation control for W04-R1-1.
    #[test]
    fn depends_value_ending_in_paren_still_dropped() {
        let (depends, ..) = parse_pkgbuild_deps("depends=('invalid)')\n");
        assert_eq!(depends, Vec::<String>::new());
    }

    /// What: Escapes, line continuations and comments follow bash word rules.
    ///
    /// Inputs:
    /// - `bashref/f4`.
    ///
    /// Output:
    /// - `[foo, bar, baz>=1, qux, a"b]` (bash yields these five words).
    ///
    /// Details:
    /// - `a"b` passes the unchanged `is_valid_dependency` filter.
    #[test]
    fn lexer_escapes_continuation_and_comment() {
        let (depends, ..) =
            parse_pkgbuild_deps("depends=(foo \\\n  bar \"baz>=1\" 'qux' # c )\n  \"a\\\"b\"\n)\n");
        assert_eq!(depends, owned(&["foo", "bar", "baz>=1", "qux", "a\"b"]));
    }

    /// What: Adjacent quoted and unquoted parts form one word.
    ///
    /// Inputs:
    /// - `bashref/f6`: `depends=('foo''bar' 'lib'32 "x"-y)`.
    ///
    /// Output:
    /// - `[foobar, lib32, x-y]` (bash).
    ///
    /// Details:
    /// - 0.3.0 split these at every quote.
    #[test]
    fn lexer_joins_adjacent_word_parts() {
        let (depends, ..) = parse_pkgbuild_deps("depends=('foo''bar' 'lib'32 \"x\"-y)\n");
        assert_eq!(depends, owned(&["foobar", "lib32", "x-y"]));
    }

    /// What: A quoted value spanning lines is folded with one space.
    ///
    /// Inputs:
    /// - `bashref/f9`.
    ///
    /// Output:
    /// - `[foo: line one continues, bar]` (makepkg `.SRCINFO` normalization, 0.3.0 join).
    ///
    /// Details:
    /// - Preservation control for the multi-line join.
    #[test]
    fn lexer_folds_multiline_quoted_value() {
        let (_, _, _, optdepends) =
            parse_pkgbuild_deps("optdepends=('foo: line one\n     continues' 'bar')\n");
        assert_eq!(optdepends, owned(&["foo: line one continues", "bar"]));
    }

    /// What: A `)` of a command substitution does not close the array.
    ///
    /// Inputs:
    /// - `depends=("foo>=$(echo 1)" bar)`.
    ///
    /// Output:
    /// - `[bar]`: the unexpanded value keeps 0.3.0's filtering (its specification ends in `)`).
    ///
    /// Details:
    /// - Preservation control: 0.3.0 also kept `bar`.
    #[test]
    fn lexer_command_substitution_does_not_close_array() {
        let (depends, ..) = parse_pkgbuild_deps("depends=(\"foo>=$(echo 1)\" bar)\n");
        assert_eq!(depends, owned(&["bar"]));
    }

    /// What: `#` inside `${…}` is not a comment.
    ///
    /// Inputs:
    /// - `depends=(${pkgname#lib32-} glibc)`.
    ///
    /// Output:
    /// - `[glibc]`; the unexpanded parameter is dropped by the `$` filter.
    ///
    /// Details:
    /// - Text is never expanded.
    #[test]
    fn lexer_parameter_expansion_with_hash() {
        let (depends, ..) = parse_pkgbuild_deps("depends=(${pkgname#lib32-} glibc)\n");
        assert_eq!(depends, owned(&["glibc"]));
    }

    /// What: An unclosed quote consumes the rest of the file.
    ///
    /// Inputs:
    /// - `depends=('foo' 'bar` followed by more lines.
    ///
    /// Output:
    /// - `[foo, bar]` at EOF. With more lines, they join the open quote's value
    ///   (`bar makedepends=(cmake)`, dropped because it ends in `)`) and no later array is read.
    ///
    /// Details:
    /// - bash and makepkg reject such a file; the behavior is documented.
    #[test]
    fn lexer_unclosed_quote_runs_to_eof() {
        let (depends, makedepends, ..) =
            parse_pkgbuild_deps("depends=('foo' 'bar\nmakedepends=(cmake)\n");
        assert_eq!(depends, owned(&["foo"]));
        assert_eq!(makedepends, Vec::<String>::new());
        let (depends, ..) = parse_pkgbuild_deps("depends=('foo' 'bar");
        assert_eq!(depends, owned(&["foo", "bar"]));
    }

    /// What: Internal double spaces of a single-line value are kept.
    ///
    /// - `optdepends=('a:  b')`.
    /// - `optdepends=('a:  b')`.
    ///
    /// - `[a:  b]` (0.3.0 value), including the one-character name.
    /// - `[a:  b]` (0.3.0 value).
    ///
    /// Details:
    /// - Only multi-line folding normalizes whitespace.
    #[test]
    fn lexer_keeps_internal_double_spaces() {
        let (_, _, _, optdepends) = parse_pkgbuild_deps("optdepends=('a:  b')\n");
        assert_eq!(optdepends, owned(&["a:  b"]));
    }

    /// What: `parse_pkgbuild_deps_for(t, "")` equals the aggregate parser.
    ///
    /// Inputs:
    /// - Every PKGBUILD fixture used by this module's tests.
    ///
    /// Output:
    /// - Identical tuples.
    ///
    /// Details:
    /// - The corpus side of this identity is in `tests/parser_golden.rs`.
    #[test]
    fn pkgbuild_for_empty_arch_equals_legacy_unit_fixtures() {
        let fixtures = [
            "depends=('foo' 'bar>=1.2')\nmakedepends=('make' 'gcc')\n",
            "package() {\n    depends+=(foo bar)\n}\n",
            "depends=(foo bar libcairo.so libdbus-1.so)\n",
            "depends=(\n    'foo'\n    'bar>=1.2'\n)\n",
            "depends=(\n    glibc\n    libc.so\n)\nmakedepends=(\n    libgit2\n    libssh2.so)\n    openssh\n    git)\ncargo\ncheckdepends=()\n",
            "depends=('valid-package' 'invalid)' '=invalid' 'a' 'valid>=1.0')\n",
            "optdepends=('cups: printing support'\n            'foo: extra feature')\ndepends=('glibc'\n         'gcc-libs'\n)",
            "depends=('glibc')\ndepends_x86_64=('libfoo')\n",
        ];
        for text in fixtures {
            assert_eq!(
                parse_pkgbuild_deps_for(text, "").into_parts(),
                parse_pkgbuild_deps(text),
                "fixture {text:?}"
            );
        }
    }

    /// What: Assert that a `${…}` word with structural characters keeps later text intact.
    ///
    /// Inputs:
    /// - `expansion`: Parameter expansion placed before `zlib` in `depends` and `conflicts`.
    ///
    /// Output:
    /// - Panics when `zlib` or the following `makedepends=(cmake)` array is lost.
    ///
    /// Details:
    /// - Checks the aggregate parser, the architecture-aware parser and the conflicts parser,
    ///   which share one lexer. The unexpanded token itself is dropped by the `$` filter.
    fn assert_expansion_keeps_following_words(expansion: &str) {
        let text = format!("name=glibc\ndepends=({expansion} zlib)\nmakedepends=(cmake)\n");
        let (depends, makedepends, ..) = parse_pkgbuild_deps(&text);
        assert_eq!(depends, owned(&["zlib"]), "depends for {expansion}");
        assert_eq!(
            makedepends,
            owned(&["cmake"]),
            "makedepends for {expansion}"
        );
        let for_arch = parse_pkgbuild_deps_for(&text, "x86_64");
        assert_eq!(
            for_arch.depends,
            owned(&["zlib"]),
            "_for depends for {expansion}"
        );
        assert_eq!(
            for_arch.makedepends,
            owned(&["cmake"]),
            "_for makedepends for {expansion}"
        );
        let conflicts_text =
            format!("conflicts=({expansion} zlib)\nmakedepends=(cmake)\nconflicts+=(foo)\n");
        assert_eq!(
            parse_pkgbuild_conflicts(&conflicts_text),
            owned(&["zlib", "foo"]),
            "conflicts for {expansion}"
        );
    }

    /// What: A single-quoted `}` inside `${…}` does not end the expansion.
    ///
    /// Inputs:
    /// - `${name#'}'}` followed by `zlib`, then `makedepends=(cmake)`.
    ///
    /// Output:
    /// - `zlib` and `cmake` survive (makepkg: glibc, zlib, cmake; 0.3.0: zlib, cmake).
    ///
    /// Details:
    /// - W04-I1-1 regression.
    #[test]
    fn expansion_single_quoted_closing_brace() {
        assert_expansion_keeps_following_words("${name#'}'}");
    }

    /// What: A double-quoted `}` inside `${…}` does not end the expansion.
    ///
    /// Inputs:
    /// - `${name#"}"}`.
    ///
    /// Output:
    /// - `zlib` and `cmake` survive.
    ///
    /// Details:
    /// - W04-I1-1 regression.
    #[test]
    fn expansion_double_quoted_closing_brace() {
        assert_expansion_keeps_following_words("${name#\"}\"}");
    }

    /// What: A single-quoted `{` inside `${…}` does not open a nested level.
    ///
    /// Inputs:
    /// - `${name#'{'}`.
    ///
    /// Output:
    /// - `zlib` and `cmake` survive.
    ///
    /// Details:
    /// - W04-I1-1 regression.
    #[test]
    fn expansion_single_quoted_opening_brace() {
        assert_expansion_keeps_following_words("${name#'{'}");
    }

    /// What: An escaped `}` inside `${…}` does not end the expansion.
    ///
    /// Inputs:
    /// - `${name#\}}`.
    ///
    /// Output:
    /// - `zlib` and `cmake` survive.
    ///
    /// Details:
    /// - W04-I1-1 control: unquoted escapes are not structural.
    #[test]
    fn expansion_escaped_closing_brace() {
        assert_expansion_keeps_following_words("${name#\\}}");
    }

    /// What: Nested expansions and substitutions inside `${…}` keep their own boundaries.
    ///
    /// Inputs:
    /// - `${a:-${b:-'}'}}`, `${a:-$(printf '}')}` and `${a:-"${b}"}`.
    ///
    /// Output:
    /// - `zlib` and `cmake` survive each.
    ///
    /// Details:
    /// - W04-I1-1: nested `${…}` and `$(…)` are scanned with the same quote rules.
    #[test]
    fn expansion_nested_boundaries() {
        assert_expansion_keeps_following_words("${a:-${b:-'}'}}");
        assert_expansion_keeps_following_words("${a:-$(printf '}')}");
        assert_expansion_keeps_following_words("${a:-\"${b}\"}");
    }

    /// What: Required dependency fields do not accept `: description` values.
    ///
    /// Inputs:
    /// - `depends=('foo>=1: desc)')`, `makedepends=('cmake: desc)')`,
    ///   `checkdepends=('check: desc)')`.
    ///
    /// Output:
    /// - Four empty lists, as in 0.3.0 (makepkg rejects the runtime value).
    ///
    /// Details:
    /// - W04-I1-2: only `optdepends` has the description grammar.
    #[test]
    fn required_fields_reject_description_values() {
        let text = "depends=('foo>=1: desc)')\nmakedepends=('cmake: desc)')\ncheckdepends=('check: desc)')\n";
        let empty = Vec::<String>::new();
        assert_eq!(
            parse_pkgbuild_deps(text),
            (empty.clone(), empty.clone(), empty.clone(), empty)
        );
        let for_arch = parse_pkgbuild_deps_for(text, "x86_64");
        assert_eq!(for_arch.depends, Vec::<String>::new());
        assert_eq!(for_arch.makedepends, Vec::<String>::new());
        assert_eq!(for_arch.checkdepends, Vec::<String>::new());
    }

    /// What: Optional dependencies keep the spec-or-whole acceptance rule.
    ///
    /// Inputs:
    /// - `optdepends=('r: R support' 'invalid)')`.
    ///
    /// Output:
    /// - `[r: R support]`.
    ///
    /// Details:
    /// - W04-I1-2 preservation control beside the Proton test.
    #[test]
    fn optdepends_keep_short_name_and_reject_plain_paren() {
        let (.., optdepends) = parse_pkgbuild_deps("optdepends=('r: R support' 'invalid)')\n");
        assert_eq!(optdepends, owned(&["r: R support"]));
    }

    /// What: An ANSI-C quoted default with an escaped apostrophe keeps later text intact.
    ///
    /// Inputs:
    /// - `${name:-$'it\'s'}` followed by `zlib`, then `makedepends=(cmake)`.
    ///
    /// Output:
    /// - `zlib` and `cmake` survive (bash/makepkg: glibc, zlib, cmake; bb9bddb: zlib, cmake).
    ///
    /// Details:
    /// - W04-I2-1 regression: inside `$'…'` a `\` escapes the next character, so `\'` does
    ///   not close the span. Ordinary `'…'` rules are unchanged.
    #[test]
    fn expansion_ansi_c_quote_escaped_apostrophe() {
        assert_expansion_keeps_following_words("${name:-$'it\\'s'}");
        assert_expansion_keeps_following_words("${name:-$'}\\\\'}");
    }

    /// What: A backtick substitution inside `${…}` uses legacy backslash rules.
    ///
    /// Inputs:
    /// - `` ${name:-`printf \\"`} `` (two literal backslashes before `"`).
    ///
    /// Output:
    /// - `zlib` and `cmake` survive (bash/makepkg: glibc, zlib, cmake; bb9bddb: zlib, cmake).
    ///
    /// Details:
    /// - W04-I2-2 regression: inside backticks `\` escapes the next character and quotes are
    ///   not structural, so the `"` does not open a double-quoted span. Nothing is executed.
    #[test]
    fn expansion_backtick_escape_rules() {
        assert_expansion_keeps_following_words("${name:-`printf \\\\\"`}");
        assert_expansion_keeps_following_words("${name:-`printf '}'`}");
        assert_expansion_keeps_following_words("${name:-\"`printf }`\"}");
    }

    /// What: Unterminated expansion forms stop at EOF without losing earlier words.
    ///
    /// Inputs:
    /// - `depends=(glibc ` followed by `${`, `${a:-$'x\'`, `` ${a:-`x\` `` or `${a:-"`.
    ///
    /// Output:
    /// - `[glibc]` for each; the parser returns without panicking or hanging.
    ///
    /// Details:
    /// - The unfinished word runs to EOF and is dropped by the `$` filter.
    #[test]
    fn expansion_unterminated_forms_end_at_eof() {
        for tail in [
            "${",
            "${a:-$'x\\'",
            "${a:-`x\\",
            "${a:-`x",
            "${a:-\"",
            "${a:-$'",
        ] {
            let text = format!("depends=(glibc {tail}");
            let (depends, ..) = parse_pkgbuild_deps(&text);
            assert_eq!(depends, owned(&["glibc"]), "depends for {tail}");
            assert_eq!(
                parse_pkgbuild_conflicts(&format!("conflicts=(glibc {tail}")),
                owned(&["glibc"]),
                "conflicts for {tail}"
            );
        }
    }

    /// What: Top-level ANSI-C and backtick words do not leave a quote open.
    ///
    /// Inputs:
    /// - `$'it\'s'`, `` `printf \\"` `` and `` "`printf '\"'`" `` as array elements before
    ///   `zlib`.
    ///
    /// Output:
    /// - `zlib` and the following `makedepends=(cmake)` survive; the unevaluated word itself
    ///   is dropped (bash would yield `it's` or `"`).
    ///
    /// Details:
    /// - Same span rules as inside `${…}`; contents are neither unescaped nor executed.
    #[test]
    fn top_level_ansi_c_and_backtick_keep_following_words() {
        assert_expansion_keeps_following_words("$'it\\'s'");
        assert_expansion_keeps_following_words("`printf \\\\\"`");
        assert_expansion_keeps_following_words("\"`printf '\\\"'`\"");
    }
}
