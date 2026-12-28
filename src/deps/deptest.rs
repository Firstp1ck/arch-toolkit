//! Batched dependency satisfaction checks through `pacman -T`.
//!
//! `pacman -T -- <spec>…` runs libalpm's `alpm_find_satisfier` over the local
//! database for each spec: installed package names and `provides` count, file
//! names do not, and versioned specs follow alpm's comparison rules. It prints
//! every unsatisfied spec verbatim and exits 127 when any is unsatisfied, 0 when
//! all are, and 1 on operational errors. It needs no root and takes no lock.

use crate::cli_operands::is_option_like;
use crate::deps::parse::parse_dep_spec;
use crate::process::ToolCommand;
use std::collections::{BTreeSet, HashSet};

/// Maximum number of specs passed to one `pacman -T` invocation.
const MAX_SPECS_PER_CALL: usize = 128;

/// Maximum operand bytes per invocation; far below Linux's 2 MiB `ARG_MAX`, leaving
/// room for the environment.
const MAX_OPERAND_BYTES_PER_CALL: usize = 32 * 1024;

/// Exit status of `pacman -T` when at least one spec is unsatisfied.
const EXIT_UNSATISFIED: i32 = 127;

/// What: Outcome of one batched `pacman -T` run over a set of dependency specs.
///
/// Inputs:
/// - Built by [`run_deptest`].
///
/// Output:
/// - Answers per spec through [`DepTest::satisfied`].
///
/// Details:
/// - `answered` is `None` when any invocation failed, so callers fall back to local data
///   for every spec instead of trusting a partial answer.
#[derive(Debug, Clone, Default)]
pub struct DepTest {
    /// Specs pacman reported as unsatisfied; `None` when pacman could not answer.
    unsatisfied: Option<HashSet<String>>,
    /// Specs that were actually passed to pacman.
    asked: HashSet<String>,
}

impl DepTest {
    /// What: Tell whether pacman answered.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - `false` when an invocation failed, so no spec has an answer.
    ///
    /// Details:
    /// - `true` when nothing had to be asked.
    pub const fn is_answered(&self) -> bool {
        self.unsatisfied.is_some()
    }

    /// What: Look up the answer for one spec.
    ///
    /// Inputs:
    /// - `spec`: Dependency spec exactly as passed to [`run_deptest`] (e.g. `foo>=1.2`).
    ///
    /// Output:
    /// - `Some(true)` satisfied, `Some(false)` unsatisfied, `None` when the spec was not asked
    ///   (filtered out) or pacman could not answer.
    ///
    /// Details:
    /// - Callers treat `None` per their own fallback (caller sets, local versions).
    pub fn satisfied(&self, spec: &str) -> Option<bool> {
        if !self.asked.contains(spec) {
            return None;
        }
        self.unsatisfied
            .as_ref()
            .map(|unsatisfied| !unsatisfied.contains(spec))
    }
}

/// What: Tell whether a spec may be passed to `pacman -T`.
///
/// Inputs:
/// - `spec`: Candidate dependency spec.
///
/// Output:
/// - `true` when the spec is non-empty, fits the per-invocation byte budget with its
///   terminator, has no whitespace or control characters, and its name part is non-empty
///   and does not start with `-`.
///
/// Details:
/// - Pacman echoes unsatisfied specs one per line, so a spec with a newline could not be
///   matched back; option-like names follow the wave 1 operand guard.
/// - An oversized spec could exceed the kernel's per-argument limit and fail the whole
///   batch, so it is left unanswered instead.
fn is_askable_spec(spec: &str) -> bool {
    if spec.is_empty()
        || spec.len() + 1 > MAX_OPERAND_BYTES_PER_CALL
        || spec
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return false;
    }
    let name = parse_dep_spec(spec).name;
    !name.is_empty() && !is_option_like(&name)
}

/// What: Split sorted specs into invocation-sized chunks.
///
/// Inputs:
/// - `specs`: Deduplicated, sorted specs.
///
/// Output:
/// - Chunks of at most [`MAX_SPECS_PER_CALL`] specs and [`MAX_OPERAND_BYTES_PER_CALL`]
///   operand bytes (specs plus terminators) each.
///
/// Details:
/// - Callers pass only specs accepted by [`is_askable_spec`], so every spec fits a chunk.
fn chunk_specs(specs: &[String]) -> Vec<&[String]> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut bytes = 0;
    for (index, spec) in specs.iter().enumerate() {
        let count = index - start;
        let full = count >= MAX_SPECS_PER_CALL
            || (count > 0 && bytes + spec.len() + 1 > MAX_OPERAND_BYTES_PER_CALL);
        if full {
            chunks.push(&specs[start..index]);
            start = index;
            bytes = 0;
        }
        bytes += spec.len() + 1;
    }
    if start < specs.len() {
        chunks.push(&specs[start..]);
    }
    chunks
}

/// What: Run `pacman -T` for one chunk and collect the unsatisfied specs.
///
/// Inputs:
/// - `chunk`: Specs to check (already filtered).
/// - `asked`: All specs asked in this run, used to recognize echoed lines.
/// - `unsatisfied`: Receives the specs pacman reports as unsatisfied.
///
/// Output:
/// - `true` when pacman answered; `false` on spawn failure, signal, an unexpected exit
///   status, or exit 127 without any recognizable line.
///
/// Details:
/// - Missing pacman is logged at debug level, other failures at warn level.
fn run_chunk(chunk: &[String], asked: &HashSet<String>, unsatisfied: &mut HashSet<String>) -> bool {
    tracing::debug!("Running: pacman -T -- ({} specs)", chunk.len());
    let output = ToolCommand::pacman().args(["-T"]).operands(chunk).run();
    let output = match output {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::debug!(
                "pacman not available; dependency satisfaction falls back to local data"
            );
            return false;
        }
        Err(error) => {
            tracing::warn!("Failed to execute pacman -T: {error}");
            return false;
        }
    };
    match output.status.code() {
        Some(0) => true,
        Some(EXIT_UNSATISFIED) => collect_unsatisfied(&output.stdout, asked, unsatisfied),
        status => {
            tracing::warn!(
                "pacman -T failed with status {:?}: {}",
                status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
            false
        }
    }
}

/// What: Parse the unsatisfied specs echoed by `pacman -T`.
///
/// Inputs:
/// - `stdout`: Raw stdout of an exit-127 run.
/// - `asked`: Specs that were passed to pacman.
/// - `unsatisfied`: Receives each recognized line.
///
/// Output:
/// - `true` when at least one line matched an asked spec.
///
/// Details:
/// - Exit 127 without a matching line is treated as unanswered: it could also mean the
///   command was not found by an intermediate launcher.
fn collect_unsatisfied(
    stdout: &[u8],
    asked: &HashSet<String>,
    unsatisfied: &mut HashSet<String>,
) -> bool {
    let text = String::from_utf8_lossy(stdout);
    let mut matched = false;
    for line in text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
    {
        if asked.contains(line) {
            unsatisfied.insert(line.to_string());
            matched = true;
        } else {
            tracing::debug!("Ignoring unexpected pacman -T line: {line}");
        }
    }
    if !matched {
        tracing::warn!("pacman -T exited 127 without naming an unsatisfied dependency");
    }
    matched
}

/// What: Ask pacman which of `specs` are unsatisfied on the host, in batches.
///
/// Inputs:
/// - `specs`: Dependency specs such as `foo`, `foo>=1.2-2` or `libfoo.so=1-64`.
///
/// Output:
/// - [`DepTest`] answering per spec.
///
/// Details:
/// - Specs are deduplicated and sorted so argv is deterministic. Specs that are empty,
///   longer than the 32 KiB operand budget, contain whitespace or control characters, or
///   have an empty or option-like name are not asked (their answer is `None`).
/// - Empty input (after filtering) spawns nothing.
/// - Every invocation passes `--` before the specs and sets `LC_ALL=C`.
/// - If any invocation fails, the whole result is unanswered.
pub fn run_deptest(specs: &[String]) -> DepTest {
    let sorted: BTreeSet<&String> = specs.iter().filter(|spec| is_askable_spec(spec)).collect();
    let sorted: Vec<String> = sorted.into_iter().cloned().collect();
    let asked: HashSet<String> = sorted.iter().cloned().collect();
    let mut unsatisfied = HashSet::new();
    for chunk in chunk_specs(&sorted) {
        if !run_chunk(chunk, &asked, &mut unsatisfied) {
            return DepTest {
                unsatisfied: None,
                asked,
            };
        }
    }
    DepTest {
        unsatisfied: Some(unsatisfied),
        asked,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{DepTest, run_deptest};
    use crate::test_support::{FakeReply, FakeTools};

    /// No recorded invocations.
    const NO_CALLS: [Vec<String>; 0] = [];

    /// What: Owned spec list.
    ///
    /// Inputs:
    /// - `specs`: Spec strings.
    ///
    /// Output:
    /// - `Vec<String>`.
    ///
    /// Details:
    /// - None.
    fn specs(specs: &[&str]) -> Vec<String> {
        specs.iter().map(ToString::to_string).collect()
    }

    /// What: Assert that every spec is unanswered.
    ///
    /// Inputs:
    /// - `result`: Deptest outcome.
    /// - `asked`: Specs to check.
    ///
    /// Output:
    /// - None; panics on a definite answer.
    ///
    /// Details:
    /// - None.
    fn assert_unanswered(result: &DepTest, asked: &[&str]) {
        for spec in asked {
            assert_eq!(result.satisfied(spec), None, "{spec}");
        }
    }

    /// What: Exit 127 lines mark specs unsatisfied; others are satisfied.
    ///
    /// Inputs:
    /// - `glibc`, `true`, `pacman>=99`; fake prints `pacman>=99` and `true` with exit 127.
    ///
    /// Output:
    /// - `glibc` satisfied, the two echoed specs unsatisfied, unasked `None`; sorted argv
    ///   after `--`.
    ///
    /// Details:
    /// - Mirrors the host `pacman -T` table in the wave 2 plan (6.3).
    #[test]
    fn deptest_parses_unsatisfied_lines() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[(
                "-T glibc pacman>=99 true",
                FakeReply::new(127, "pacman>=99\ntrue\n", ""),
            )],
            &FakeReply::fail(1, "unexpected\n"),
        );
        let _path_guard = tools.isolate_path();

        let result = run_deptest(&specs(&["glibc", "true", "pacman>=99"]));
        assert_eq!(result.satisfied("glibc"), Some(true));
        assert_eq!(result.satisfied("true"), Some(false));
        assert_eq!(result.satisfied("pacman>=99"), Some(false));
        assert_eq!(result.satisfied("other"), None);
        assert_eq!(
            tools.invocations("pacman"),
            vec![specs(&["-T", "--", "glibc", "pacman>=99", "true"])]
        );
    }

    /// What: Exit 0 means every asked spec is satisfied.
    ///
    /// Inputs:
    /// - `foo`, `bar>=1`; fake exits 0.
    ///
    /// Output:
    /// - Both `Some(true)`.
    ///
    /// Details:
    /// - None.
    #[test]
    fn deptest_exit_zero_all_satisfied() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[("-T bar>=1 foo", FakeReply::ok(""))],
            &FakeReply::fail(1, "unexpected\n"),
        );
        let _path_guard = tools.isolate_path();

        let result = run_deptest(&specs(&["foo", "bar>=1"]));
        assert_eq!(result.satisfied("foo"), Some(true));
        assert_eq!(result.satisfied("bar>=1"), Some(true));
    }

    /// What: Any exit status other than 0/127 leaves every spec unanswered.
    ///
    /// Inputs:
    /// - Fake exits 1 with an error on stderr.
    ///
    /// Output:
    /// - `None` for every spec.
    ///
    /// Details:
    /// - Matches `pacman -T --dbpath /nonexistent -- glibc` (exit 1).
    #[test]
    fn deptest_unexpected_exit_is_unanswered() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[],
            &FakeReply::fail(1, "error: failed to initialize alpm library\n"),
        );
        let _path_guard = tools.isolate_path();

        let result = run_deptest(&specs(&["foo", "bar>=1"]));
        assert_unanswered(&result, &["foo", "bar>=1"]);
    }

    /// What: Missing pacman leaves every spec unanswered without panicking.
    ///
    /// Inputs:
    /// - Empty `PATH`.
    ///
    /// Output:
    /// - `None` for every spec.
    ///
    /// Details:
    /// - Graceful degradation rule.
    #[test]
    fn deptest_missing_pacman_is_unanswered() {
        let tools = FakeTools::new();
        let _path_guard = tools.isolate_path();

        let result = run_deptest(&specs(&["foo"]));
        assert_unanswered(&result, &["foo"]);
    }

    /// What: Exit 127 without a recognizable line is unanswered.
    ///
    /// Inputs:
    /// - Fake exits 127 printing an unrelated line.
    ///
    /// Output:
    /// - `None` for every spec.
    ///
    /// Details:
    /// - 127 is also the shell's "command not found" status.
    #[test]
    fn deptest_127_without_matching_line_is_unanswered() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[],
            &FakeReply::new(127, "something else\n", "sh: pacman: not found\n"),
        );
        let _path_guard = tools.isolate_path();

        let result = run_deptest(&specs(&["foo"]));
        assert_unanswered(&result, &["foo"]);
    }

    /// What: Invalid specs are not passed to pacman.
    ///
    /// Inputs:
    /// - `--help`, empty, `a b`, `>=1`, `foo`.
    ///
    /// Output:
    /// - Only `foo` is sent; the others answer `None`.
    ///
    /// Details:
    /// - `pacman -T -- --help` would answer 127, but the operand guard spawns nothing for it.
    #[test]
    fn deptest_skips_invalid_specs() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[("-T foo", FakeReply::ok(""))],
            &FakeReply::fail(1, "unexpected\n"),
        );
        let _path_guard = tools.isolate_path();

        let result = run_deptest(&specs(&["--help", "", "a b", ">=1", "foo"]));
        assert_eq!(result.satisfied("foo"), Some(true));
        assert_unanswered(&result, &["--help", "", "a b", ">=1"]);
        assert_eq!(
            tools.invocations("pacman"),
            vec![specs(&["-T", "--", "foo"])]
        );
    }

    /// What: Large inputs are split by spec count and by operand bytes.
    ///
    /// Inputs:
    /// - 300 short specs; then 40 specs of about 1 KiB each.
    ///
    /// Output:
    /// - 3 invocations (128/128/44); then 2 invocations for the byte budget.
    ///
    /// Details:
    /// - Fake exits 0 for everything.
    #[test]
    fn deptest_batches_large_input() {
        let tools = FakeTools::new();
        tools.canned("pacman", &[], &FakeReply::ok(""));
        let _path_guard = tools.isolate_path();

        let short: Vec<String> = (0..300).map(|index| format!("pkg{index:03}")).collect();
        let result = run_deptest(&short);
        assert_eq!(result.satisfied("pkg299"), Some(true));
        let lengths: Vec<usize> = tools
            .invocations("pacman")
            .iter()
            .map(|args| args.len() - 2)
            .collect();
        assert_eq!(lengths, vec![128, 128, 44]);

        let long: Vec<String> = (0..40)
            .map(|index| format!("pkg{index:02}{}", "x".repeat(1020)))
            .collect();
        let _ = run_deptest(&long);
        assert_eq!(tools.invocation_count("pacman"), 5);
        let bytes: Vec<usize> = tools.invocations("pacman")[3..]
            .iter()
            .map(|args| args[2..].iter().map(|spec| spec.len() + 1).sum())
            .collect();
        assert!(bytes.iter().all(|total| *total <= 32 * 1024), "{bytes:?}");
    }

    /// What: Empty input spawns nothing and answers with an empty set.
    ///
    /// Inputs:
    /// - No specs; then only invalid specs.
    ///
    /// Output:
    /// - No pacman invocation.
    ///
    /// Details:
    /// - None.
    #[test]
    fn deptest_empty_input_spawns_nothing() {
        let tools = FakeTools::new();
        tools.canned("pacman", &[], &FakeReply::ok(""));
        let _path_guard = tools.isolate_path();

        let result = run_deptest(&[]);
        assert_eq!(result.satisfied("foo"), None);
        let _ = run_deptest(&specs(&["--help", ""]));
        assert_eq!(tools.invocations("pacman"), NO_CALLS);
    }

    /// What: Spec byte budget boundaries (W02-I1-2).
    ///
    /// Inputs:
    /// - One spec whose bytes plus terminator equal 32 KiB; one a byte longer; a
    ///   140 000-byte spec next to `foo`.
    ///
    /// Output:
    /// - The spec at the limit is asked; longer specs are unanswered and never sent; `foo`
    ///   still answers; every recorded invocation stays within 32 KiB of operands.
    ///
    /// Details:
    /// - Linux rejects a single argument over 128 KiB, which used to fail the whole batch.
    #[test]
    fn deptest_oversized_spec_is_unaskable() {
        let tools = FakeTools::new();
        tools.canned("pacman", &[], &FakeReply::ok(""));
        let _path_guard = tools.isolate_path();

        let at_limit = format!("a{}", "x".repeat(32 * 1024 - 2));
        let over_limit = format!("b{}", "x".repeat(32 * 1024 - 1));
        let huge = format!("c{}", "x".repeat(140_000));
        assert_eq!(
            run_deptest(std::slice::from_ref(&at_limit)).satisfied(&at_limit),
            Some(true)
        );
        assert_eq!(
            run_deptest(std::slice::from_ref(&over_limit)).satisfied(&over_limit),
            None
        );
        let mixed = run_deptest(&[huge.clone(), "foo".to_string()]);
        assert_eq!(mixed.satisfied(&huge), None);
        assert_eq!(mixed.satisfied("foo"), Some(true));

        let calls = tools.invocations("pacman");
        assert_eq!(calls.len(), 2, "only the at-limit spec and foo are sent");
        assert_eq!(calls[1], specs(&["-T", "--", "foo"]));
        for call in &calls {
            let bytes: usize = call[2..].iter().map(|spec| spec.len() + 1).sum();
            assert!(bytes <= 32 * 1024, "{bytes}");
        }
    }
}
