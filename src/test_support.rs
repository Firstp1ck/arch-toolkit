//! Hermetic fake command-line tools for tests (`pacman`, `paru`, `yay`, ...).
//!
//! Compiled only for tests. The same file is included by integration tests
//! through `tests/common/mod.rs`, so it must depend on `std` and `tempfile` only.
//!
//! Contract for tests that use it:
//! - [`FakeTools::isolate_path`] sets `PATH` to the fake directory only, so host
//!   `pacman`/`paru`/`yay`/`sudo`/`doas` are invisible. An empty [`FakeTools`]
//!   simulates "tool not installed" (every spawn fails with `NotFound`).
//! - Every test that spawns `pacman`, `paru` or `yay` (fake or real), or looks up
//!   `PATH`, holds a [`ToolPathGuard`] for its whole duration, also across `.await`.
//!   Tests using the host tools take it with [`ToolPathGuard::host`].
//! - Each test binary has its own lock, so the guard serializes tests within one
//!   binary only (the lib unit tests, or one integration-test file).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Serializes every test that changes `PATH` or spawns external tools in one test binary.
static TOOL_PATH_LOCK: Mutex<()> = Mutex::new(());

/// What: Canned reply of a fake tool for one normalized argument list.
///
/// Inputs:
/// - Built with [`FakeReply::ok`], [`FakeReply::fail`] or [`FakeReply::new`].
///
/// Output:
/// - Bytes written to stdout/stderr and the exit status of the fake process.
///
/// Details:
/// - Stored in files next to the script, so no shell quoting of the payload is needed.
#[derive(Debug, Clone)]
pub struct FakeReply {
    /// Bytes written to stdout.
    stdout: String,
    /// Bytes written to stderr.
    stderr: String,
    /// Process exit status.
    status: i32,
}

impl FakeReply {
    /// What: Successful reply.
    ///
    /// Inputs:
    /// - `stdout`: Exact stdout bytes (include trailing newlines yourself).
    ///
    /// Output:
    /// - Reply with exit status 0 and empty stderr.
    ///
    /// Details:
    /// - None.
    pub fn ok(stdout: &str) -> Self {
        Self {
            stdout: stdout.to_string(),
            stderr: String::new(),
            status: 0,
        }
    }

    /// What: Failing reply.
    ///
    /// Inputs:
    /// - `status`: Non-zero exit status.
    /// - `stderr`: Exact stderr bytes.
    ///
    /// Output:
    /// - Reply with empty stdout.
    ///
    /// Details:
    /// - None.
    pub fn fail(status: i32, stderr: &str) -> Self {
        Self {
            stdout: String::new(),
            stderr: stderr.to_string(),
            status,
        }
    }

    /// What: Reply with explicit status, stdout and stderr.
    ///
    /// Inputs:
    /// - `status`: Exit status.
    /// - `stdout`: Exact stdout bytes.
    /// - `stderr`: Exact stderr bytes.
    ///
    /// Output:
    /// - Reply replaying all three values.
    ///
    /// Details:
    /// - Use when a tool prints to both streams (e.g. partial output plus a warning).
    pub fn new(status: i32, stdout: &str, stderr: &str) -> Self {
        Self {
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
            status,
        }
    }
}

/// What: A temporary directory of fake executables plus an invocation log.
///
/// Inputs:
/// - Created with [`FakeTools::new`]; tools added with [`FakeTools::canned`] or [`FakeTools::script`].
///
/// Output:
/// - Use [`FakeTools::isolate_path`] to make the directory the whole `PATH`.
///
/// Details:
/// - The directory is removed when the value is dropped.
pub struct FakeTools {
    /// Owns the directory; removed on drop.
    dir: tempfile::TempDir,
}

impl FakeTools {
    /// What: Create an empty fake-tool directory.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - `FakeTools` with no executables (useful for "tool missing" tests).
    ///
    /// Details:
    /// - Panics if the temporary directory cannot be created (test-only code).
    pub fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("create fake-tool directory"),
        }
    }

    /// What: Directory holding the fake executables.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Path of the bin directory.
    ///
    /// Details:
    /// - None.
    pub fn bin_dir(&self) -> &Path {
        self.dir.path()
    }

    /// What: Add a fake tool answering from a table of canned replies.
    ///
    /// Inputs:
    /// - `name`: Executable name (e.g. `pacman`).
    /// - `replies`: `(args, reply)` pairs; `args` is the space-joined argument list with standalone `--` removed.
    /// - `fallback`: Reply for any other argument list.
    ///
    /// Output:
    /// - Path of the created executable.
    ///
    /// Details:
    /// - Matching ignores a standalone `--`, so fixtures stay valid when call sites add it;
    ///   assert on `--` through [`FakeTools::invocations`], which records raw argv.
    /// - Patterns are single-quoted, so glob characters in `args` match literally.
    pub fn canned(
        &self,
        name: &str,
        replies: &[(&str, FakeReply)],
        fallback: &FakeReply,
    ) -> PathBuf {
        self.canned_with_prelude(name, "", replies, fallback)
    }

    /// What: Like [`FakeTools::canned`], but options before `--` behave like real pacman/paru/yay.
    ///
    /// Inputs:
    /// - `name`: Executable name (e.g. `pacman`).
    /// - `replies`: `(args, reply)` pairs matched as in [`FakeTools::canned`].
    /// - `fallback`: Reply for any other argument list.
    ///
    /// Output:
    /// - Path of the created executable.
    ///
    /// Details:
    /// - An `-h`, `--help` or `--version` argument before the first standalone `--` prints a
    ///   usage line (`usage:  <name> <operation> [...]`) and exits 0, as the real tools do
    ///   (`pacman -Q --help`). After `--` such arguments are ordinary operands.
    /// - Use it to reproduce option injection through operands.
    pub fn canned_getopt(
        &self,
        name: &str,
        replies: &[(&str, FakeReply)],
        fallback: &FakeReply,
    ) -> PathBuf {
        let prelude = format!(
            "for a in \"$@\"; do\n  [[ \"$a\" == \"--\" ]] && break\n  case \"$a\" in -h|--help|--version) printf 'usage:  %s <operation> [...]\\n' {}; exit 0 ;; esac\ndone\n",
            shell_quote(name)
        );
        self.canned_with_prelude(name, &prelude, replies, fallback)
    }

    /// What: Build a canned-reply tool with optional bash code before the reply table.
    ///
    /// Inputs:
    /// - `name`: Executable name.
    /// - `prelude`: Bash code run before matching (may `exit`).
    /// - `replies`: `(args, reply)` pairs.
    /// - `fallback`: Reply for any other argument list.
    ///
    /// Output:
    /// - Path of the created executable.
    ///
    /// Details:
    /// - Shared by [`FakeTools::canned`] and [`FakeTools::canned_getopt`].
    fn canned_with_prelude(
        &self,
        name: &str,
        prelude: &str,
        replies: &[(&str, FakeReply)],
        fallback: &FakeReply,
    ) -> PathBuf {
        let mut cases = String::new();
        for (index, (args, reply)) in replies.iter().enumerate() {
            let stem = self.write_reply(name, &index.to_string(), reply);
            let _ = writeln!(cases, "  {}) {stem} ;;", shell_quote(args));
        }
        let fallback_stem = self.write_reply(name, "fallback", fallback);
        let body = format!(
            "{prelude}norm=()\nfor a in \"$@\"; do [[ \"$a\" == \"--\" ]] || norm+=(\"$a\"); done\ncase \"${{norm[*]}}\" in\n{cases}  *) {fallback_stem} ;;\nesac\n"
        );
        self.script(name, &body)
    }

    /// What: Add a fake tool with a raw bash body.
    ///
    /// Inputs:
    /// - `name`: Executable name.
    /// - `body`: Bash code run after the logging prelude; `$@` holds the raw arguments.
    ///
    /// Output:
    /// - Path of the created executable.
    ///
    /// Details:
    /// - The script runs under `/bin/bash` with its own `PATH=/usr/bin:/bin`, so it works
    ///   while the test `PATH` contains only the fake directory.
    /// - A prelude logs each call to `.invocations.log` (program name, then each argument
    ///   after a `\x1f` separator) with a single write, so calls running at the same time
    ///   cannot mix their lines. Arguments containing newlines are not supported.
    /// - Example body for timeout tests: `exec sleep 3600`.
    pub fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.bin_dir().join(name);
        let log = shell_quote(&self.log_path().to_string_lossy());
        let content = format!(
            "#!/bin/bash\nexport PATH=/usr/bin:/bin\nline=\"${{0##*/}}\"; if (($#)); then printf -v rest '\\x1f%s' \"$@\"; line+=\"$rest\"; fi; printf '%s\\n' \"$line\" >> {log}\n{body}"
        );
        let staging_dir = self.dir.path().join(".staging");
        std::fs::create_dir_all(&staging_dir).expect("create fake-tool staging directory");
        let staging = staging_dir.join(name);
        std::fs::write(&staging, content).expect("write fake tool staging copy");
        // Another test thread may fork while this process holds a write fd; the forked
        // child keeps that fd until it execs, and executing the file then fails with
        // ETXTBSY. `install` creates the executable in a separate process, so no fd that
        // can write the final inode ever exists in this process.
        let status = Command::new("/usr/bin/install")
            .arg("-m")
            .arg("755")
            .arg(&staging)
            .arg(&path)
            .status()
            .expect("run /usr/bin/install for fake tool");
        assert!(
            status.success(),
            "installing fake tool {name} failed: {status}"
        );
        path
    }

    /// What: Add a fake `pacman` modelling a host for `-Q` and `-T` queries.
    ///
    /// Inputs:
    /// - `listing`: Exact `pacman -Q` output (`name version` lines, newline-terminated).
    /// - `satisfied`: Specs `pacman -T` treats as satisfied; every other operand is echoed as
    ///   unsatisfied (exit 127).
    ///
    /// Output:
    /// - Path of the created executable.
    ///
    /// Details:
    /// - `-Q` without operands prints `listing`; `-Q -- name` prints the matching line or
    ///   fails like pacman ("was not found", exit 1); `-T` exits 0 when every operand is in
    ///   `satisfied`. Any other call exits 1, so unexpected queries show up as failures.
    pub fn pacman_host(&self, listing: &str, satisfied: &[&str]) -> PathBuf {
        let body = format!(
            r#"listing={listing}
satisfied={satisfied}
op="$1"; shift
[[ "$1" == "--" ]] && shift
case "$op" in
  -Q)
    if [[ $# -eq 0 ]]; then printf '%s' "$listing"; exit 0; fi
    line=$(printf '%s' "$listing" | awk -v n="$1" '$1 == n {{ print; exit }}')
    if [[ -n "$line" ]]; then printf '%s\n' "$line"; exit 0; fi
    printf "error: package '%s' was not found\n" "$1" >&2; exit 1 ;;
  -T)
    rc=0
    for spec in "$@"; do
      if ! printf '%s' "$satisfied" | grep -qxF -- "$spec"; then printf '%s\n' "$spec"; rc=127; fi
    done
    exit $rc ;;
esac
printf 'error: unexpected fake pacman call\n' >&2
exit 1
"#,
            listing = shell_quote(listing),
            satisfied = shell_quote(&satisfied.join("\n")),
        );
        self.script("pacman", &body)
    }

    /// What: Raw argument lists of every recorded call of `name`, in call order.
    ///
    /// Inputs:
    /// - `name`: Executable name.
    ///
    /// Output:
    /// - One `Vec<String>` per invocation (argv without the program name).
    ///
    /// Details:
    /// - Arguments containing a newline are not supported by the log format.
    pub fn invocations(&self, name: &str) -> Vec<Vec<String>> {
        let Ok(log) = std::fs::read_to_string(self.log_path()) else {
            return Vec::new();
        };
        log.lines()
            .filter_map(|line| {
                let mut fields = line.split('\x1f');
                (fields.next() == Some(name)).then(|| fields.map(String::from).collect())
            })
            .collect()
    }

    /// What: Number of recorded calls of `name`.
    ///
    /// Inputs:
    /// - `name`: Executable name.
    ///
    /// Output:
    /// - Count of invocations so far.
    ///
    /// Details:
    /// - Same source as [`FakeTools::invocations`].
    pub fn invocation_count(&self, name: &str) -> usize {
        self.invocations(name).len()
    }

    /// What: Make the fake directory the only `PATH` entry until the guard drops.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - [`ToolPathGuard`] restoring the previous `PATH` on drop.
    ///
    /// Details:
    /// - Host `pacman`/`paru`/`yay` become invisible, so results never depend on the host.
    /// - Holds the binary-wide tool lock; never nest two guards in one test.
    pub fn isolate_path(&self) -> ToolPathGuard {
        ToolPathGuard::set(self.bin_dir().as_os_str())
    }

    /// What: Location of the shared invocation log.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Path inside the temp directory, outside the bin listing of executables.
    ///
    /// Details:
    /// - None.
    fn log_path(&self) -> PathBuf {
        self.dir.path().join(".invocations.log")
    }

    /// What: Persist a reply's payload and return the shell snippet replaying it.
    ///
    /// Inputs:
    /// - `name`: Tool name (file prefix).
    /// - `id`: Reply id (file suffix).
    /// - `reply`: Payload to store.
    ///
    /// Output:
    /// - Shell commands writing stdout/stderr and exiting with the stored status.
    ///
    /// Details:
    /// - None.
    fn write_reply(&self, name: &str, id: &str, reply: &FakeReply) -> String {
        let out = self.dir.path().join(format!(".{name}.{id}.out"));
        let err = self.dir.path().join(format!(".{name}.{id}.err"));
        std::fs::write(&out, &reply.stdout).expect("write fake stdout");
        std::fs::write(&err, &reply.stderr).expect("write fake stderr");
        format!(
            "cat {}; cat {} >&2; exit {}",
            shell_quote(&out.to_string_lossy()),
            shell_quote(&err.to_string_lossy()),
            reply.status
        )
    }
}

/// What: RAII guard owning `PATH` for one test.
///
/// Inputs:
/// - Created by [`FakeTools::isolate_path`] or [`ToolPathGuard::host`].
///
/// Output:
/// - Restores the previous `PATH` (or unsets it) on drop, also after a panic.
///
/// Details:
/// - Poisoned locks are recovered because the guard restores state in `Drop`.
pub struct ToolPathGuard {
    /// Held binary-wide lock.
    _lock: MutexGuard<'static, ()>,
    /// `PATH` before the guard was created.
    original: Option<std::ffi::OsString>,
}

impl ToolPathGuard {
    /// What: Hold the tool lock while a test uses the host `PATH` unchanged.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Guard that keeps the current `PATH` and restores that same value on drop.
    ///
    /// Details:
    /// - For tests that spawn host tools (`pacman`, `paru`, `yay`, ...) or look up `PATH`
    ///   without a fake. Without it they can run while a parallel fake test has isolated
    ///   `PATH`, then call the fake tool (polluting its invocation log) or miss host binaries.
    pub fn host() -> Self {
        let lock = TOOL_PATH_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let original = std::env::var_os("PATH");
        Self {
            _lock: lock,
            original,
        }
    }

    /// What: Take the lock and replace `PATH`.
    ///
    /// Inputs:
    /// - `value`: New `PATH` value.
    ///
    /// Output:
    /// - Guard.
    ///
    /// Details:
    /// - None.
    fn set(value: &std::ffi::OsStr) -> Self {
        let lock = TOOL_PATH_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let original = std::env::var_os("PATH");
        // SAFETY: TOOL_PATH_LOCK serializes every PATH writer in this test binary.
        unsafe { std::env::set_var("PATH", value) };
        Self {
            _lock: lock,
            original,
        }
    }
}

impl Drop for ToolPathGuard {
    fn drop(&mut self) {
        // SAFETY: the lock is still held while restoring.
        unsafe {
            match &self.original {
                Some(value) => std::env::set_var("PATH", value),
                None => std::env::remove_var("PATH"),
            }
        }
    }
}

/// What: Quote a string for bash single-quote context.
///
/// Inputs:
/// - `value`: Raw string.
///
/// Output:
/// - `'value'` with embedded single quotes escaped.
///
/// Details:
/// - None.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::FakeTools;
    use std::process::Command;

    /// What: The invocation log distinguishes zero arguments from one empty argument.
    ///
    /// Inputs:
    /// - A fake `tool` run once with no arguments and once with a single `""`.
    ///
    /// Output:
    /// - `invocations("tool")` is `[[], [""]]`.
    ///
    /// Details:
    /// - Regression for W00-I1-1: `printf '\x1f%s' "$@"` runs once even when `$@` is empty.
    /// - Runs the script by absolute path, so it needs no `PATH` change or lock.
    #[test]
    fn invocations_distinguish_no_args_from_empty_arg() {
        let tools = FakeTools::new();
        let tool = tools.script("tool", "exit 0");
        let no_args = Command::new(&tool)
            .status()
            .expect("run fake without arguments");
        let empty_arg = Command::new(&tool)
            .arg("")
            .status()
            .expect("run fake with empty argument");
        assert!(no_args.success() && empty_arg.success());
        assert_eq!(
            tools.invocations("tool"),
            vec![Vec::<String>::new(), vec![String::new()]]
        );
    }

    /// What: `canned_getopt` prints usage for options before `--` only.
    ///
    /// Inputs:
    /// - Fake `tool` knowing `-Q foo`, run with `-Q --help`, `-Q -- --help` and `-Q -- foo`.
    ///
    /// Output:
    /// - Usage and exit 0; fallback exit 1; canned reply.
    ///
    /// Details:
    /// - Mirrors the host evidence `pacman -Q --help` (usage, 0) vs `pacman -Q -- --help` (1).
    #[test]
    fn canned_getopt_emulates_option_parsing() {
        use super::FakeReply;
        let tools = FakeTools::new();
        let tool = tools.canned_getopt(
            "tool",
            &[("-Q foo", FakeReply::ok("foo 1.0-1\n"))],
            &FakeReply::fail(1, "error: package not found\n"),
        );
        let run = |args: &[&str]| Command::new(&tool).args(args).output().expect("run fake");
        let usage = run(&["-Q", "--help"]);
        assert!(usage.status.success());
        assert_eq!(
            String::from_utf8_lossy(&usage.stdout),
            "usage:  tool <operation> [...]\n"
        );
        assert_eq!(run(&["-Q", "--", "--help"]).status.code(), Some(1));
        assert_eq!(
            String::from_utf8_lossy(&run(&["-Q", "--", "foo"]).stdout),
            "foo 1.0-1\n"
        );
    }
}
