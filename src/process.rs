//! Bounded runner for `pacman`, `paru` and `yay` subprocesses.
//!
//! Every call the crate makes to these tools goes through [`ToolCommand`]. A call
//! gets a deadline, its stdout and stderr are drained concurrently into capped
//! buffers, and on a deadline or cap breach the tool is killed and reaped, so no
//! call can hang the caller or leave a zombie.
//!
//! On Unix the tool starts in its own process group and the whole group is
//! killed, which also stops the `git`, `curl` or `pacman` processes an AUR helper
//! starts. A descendant that leaves the group itself (`setsid`, daemonizing) can
//! keep a pipe open; its reader thread then gets [`READER_GRACE`] and is detached
//! with a warning. On other targets only the direct child is killed.
//!
//! The runner returns `std::io::Result<std::process::Output>` like
//! `Command::output`. A spawn error is returned unchanged (callers rely on
//! `ErrorKind::NotFound`), a deadline is `ErrorKind::TimedOut`, an output-cap
//! breach is `ErrorKind::Other` and an option-like operand is
//! `ErrorKind::InvalidInput` without spawning anything.

use std::io::{self, Read};
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{JoinHandle, Scope, ScopedJoinHandle};
use std::time::{Duration, Instant};

use tracing::{debug, warn};

use crate::cli_operands::{END_OF_OPTIONS, is_option_like};

/// Deadline for local pacman queries (`-Q*`, `-Si`, `-Sl`, `-T`). These read the local
/// and sync databases only; 10 s is far above their normal runtime (well under 1 s).
pub const LOCAL_TOOL_TIMEOUT: Duration = Duration::from_secs(10);

/// Deadline for AUR helpers (`paru`/`yay`, which may use the network) and the full
/// `pacman -Qi` snapshot of every installed package.
#[cfg_attr(
    not(feature = "deps"),
    allow(dead_code, reason = "only the deps feature uses it")
)]
pub const HELPER_TOOL_TIMEOUT: Duration = Duration::from_secs(30);

/// Stdout cap. The full `pacman -Qi` is about 2.3 MB and `pacman -Sl` about 1 MB on a
/// host with 2,500 installed and 15,800 sync packages, so 64 MiB leaves ample room.
pub const MAX_STDOUT_BYTES: usize = 64 * 1024 * 1024;

/// Stderr cap. The tools print short error lines; 1 MiB only stops runaway output.
pub const MAX_STDERR_BYTES: usize = 1024 * 1024;

/// How long reader threads may take to see EOF after the tool was killed. Killing the
/// process group closes every pipe end it held; only an escaped descendant exceeds this.
const READER_GRACE: Duration = Duration::from_millis(200);

/// Size of one pipe read, on the stack of each reader thread.
const READ_CHUNK_BYTES: usize = 16 * 1024;

/// First and maximum sleep while polling for the exit of a child that closed its pipes.
const POLL_START: Duration = Duration::from_millis(1);
/// When one extra check happens before the first poll: pacman usually exits right after closing
/// its pipes. All later checks stay at the same times.
const POLL_EARLY: Duration = Duration::from_micros(50);
/// Upper bound of the doubling poll interval.
const POLL_MAX: Duration = Duration::from_millis(20);

/// Test-only deadline override in milliseconds (0 = unset). Process-wide, because async
/// twins run the sync code on `spawn_blocking` threads where a thread-local would miss it.
#[cfg(test)]
static TIMEOUT_OVERRIDE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Number of reader threads detached after [`READER_GRACE`] (test observability).
#[cfg(test)]
static DETACHED_READERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What: Guard returned by [`override_timeouts`]; resets the override on drop.
///
/// Inputs:
/// - None.
///
/// Output:
/// - Restores the configured deadlines when dropped.
///
/// Details:
/// - Hold it only while holding the fake-tool `PATH` lock, so tests cannot race on it.
#[cfg(test)]
pub struct TimeoutOverride;

#[cfg(test)]
impl Drop for TimeoutOverride {
    fn drop(&mut self) {
        TIMEOUT_OVERRIDE_MS.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// What: Replace every runner deadline with `timeout` until the guard drops.
///
/// Inputs:
/// - `timeout`: Deadline to use instead of the configured constants.
///
/// Output:
/// - [`TimeoutOverride`] guard.
///
/// Details:
/// - Test builds only. A zero duration is raised to 1 ms (0 means "unset").
#[cfg(test)]
pub fn override_timeouts(timeout: Duration) -> TimeoutOverride {
    let millis = u64::try_from(timeout.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    TIMEOUT_OVERRIDE_MS.store(millis, std::sync::atomic::Ordering::SeqCst);
    TimeoutOverride
}

/// What: Number of reader threads detached so far in this test binary.
///
/// Inputs:
/// - None.
///
/// Output:
/// - Count of detached readers.
///
/// Details:
/// - Test builds only.
#[cfg(test)]
pub fn detached_reader_count() -> usize {
    DETACHED_READERS.load(std::sync::atomic::Ordering::SeqCst)
}

/// What: Deadline to apply for a configured timeout.
///
/// Inputs:
/// - `configured`: The command's configured timeout.
///
/// Output:
/// - The test override when set, else `configured`.
///
/// Details:
/// - Test build variant.
#[cfg(test)]
fn effective_timeout(configured: Duration) -> Duration {
    let millis = TIMEOUT_OVERRIDE_MS.load(std::sync::atomic::Ordering::SeqCst);
    if millis > 0 {
        Duration::from_millis(millis)
    } else {
        configured
    }
}

/// What: Deadline to apply for a configured timeout.
///
/// Inputs:
/// - `configured`: The command's configured timeout.
///
/// Output:
/// - `configured`.
///
/// Details:
/// - Non-test builds have no override.
#[cfg(not(test))]
const fn effective_timeout(configured: Duration) -> Duration {
    configured
}

/// Which pipe a reader drains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    /// Child stdout.
    Stdout,
    /// Child stderr.
    Stderr,
}

impl Stream {
    /// What: Stream name for messages.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - `"stdout"` or `"stderr"`.
    ///
    /// Details:
    /// - None.
    const fn name(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

/// Message a reader thread sends when it stops.
struct ReaderDone {
    /// Stream the reader drained.
    stream: Stream,
    /// Bytes read (complete only when `over_cap` is false and `error` is `None`).
    bytes: Vec<u8>,
    /// The stream produced more than its cap; reading stopped and the pipe was dropped.
    over_cap: bool,
    /// Read error other than `Interrupted`.
    error: Option<io::Error>,
}

/// `(stream, handle)` per started reader thread.
type ReaderHandles = Vec<(Stream, JoinHandle<()>)>;

/// Started reader threads.
struct Readers {
    /// `(stream, handle)` per started reader.
    handles: ReaderHandles,
    /// Receives one [`ReaderDone`] per reader.
    rx: Receiver<ReaderDone>,
    /// Output of readers that already reported.
    done: Vec<(Stream, Vec<u8>)>,
}

/// How waiting for the tool ended.
enum Completion {
    /// The tool exited and both pipes reached EOF.
    Exited(ExitStatus),
    /// The deadline passed.
    TimedOut,
    /// A stream exceeded its cap.
    OverCap(Stream),
    /// A pipe read or `try_wait` failed.
    Failed(io::Error),
}

/// What: A pacman/paru/yay invocation with a deadline and capped output.
///
/// Inputs:
/// - Built with [`ToolCommand::pacman`], [`ToolCommand::helper`] or [`ToolCommand::tool`],
///   then [`ToolCommand::args`] for flags and [`ToolCommand::operands`] for names.
///
/// Output:
/// - [`ToolCommand::run`] returns the tool's [`Output`].
///
/// Details:
/// - Runs with `LC_ALL=C`/`LANG=C` and stdin closed, so parsers see English labels.
#[derive(Debug, Clone)]
pub struct ToolCommand {
    /// Executable name looked up on `PATH`.
    program: String,
    /// Arguments in order (flags, then `--` and operands).
    args: Vec<String>,
    /// Configured deadline.
    timeout: Duration,
    /// Stdout cap in bytes.
    max_stdout: usize,
    /// Stderr cap in bytes.
    max_stderr: usize,
    /// Pipe stderr (`true`) or discard it.
    capture_stderr: bool,
    /// First operand that starts with `-`, if any.
    option_like: Option<String>,
}

impl ToolCommand {
    /// What: Runner for one tool with the given deadline.
    ///
    /// Inputs:
    /// - `program`: Executable name.
    /// - `timeout`: Deadline.
    ///
    /// Output:
    /// - Command with default caps, captured stderr and no arguments.
    ///
    /// Details:
    /// - None.
    fn with_timeout(program: &str, timeout: Duration) -> Self {
        Self {
            program: program.to_string(),
            args: Vec::new(),
            timeout,
            max_stdout: MAX_STDOUT_BYTES,
            max_stderr: MAX_STDERR_BYTES,
            capture_stderr: true,
            option_like: None,
        }
    }

    /// What: Runner for `pacman` with [`LOCAL_TOOL_TIMEOUT`].
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - `pacman` command without arguments.
    ///
    /// Details:
    /// - Use [`ToolCommand::timeout`] for the full `-Qi` snapshot.
    #[must_use]
    pub fn pacman() -> Self {
        Self::with_timeout("pacman", LOCAL_TOOL_TIMEOUT)
    }

    /// What: Runner for an AUR helper with [`HELPER_TOOL_TIMEOUT`].
    ///
    /// Inputs:
    /// - `program`: `"paru"` or `"yay"`.
    ///
    /// Output:
    /// - Helper command without arguments.
    ///
    /// Details:
    /// - Helpers may hit the network, hence the longer deadline.
    #[cfg_attr(
        not(feature = "deps"),
        allow(dead_code, reason = "only the deps feature uses it")
    )]
    #[must_use]
    pub fn helper(program: &str) -> Self {
        Self::with_timeout(program, HELPER_TOOL_TIMEOUT)
    }

    /// What: Runner for any tool with [`LOCAL_TOOL_TIMEOUT`].
    ///
    /// Inputs:
    /// - `program`: Executable name.
    ///
    /// Output:
    /// - Command without arguments.
    ///
    /// Details:
    /// - Used for `--version` availability probes.
    #[cfg_attr(
        not(feature = "deps"),
        allow(dead_code, reason = "only the deps feature uses it")
    )]
    #[must_use]
    pub fn tool(program: &str) -> Self {
        Self::with_timeout(program, LOCAL_TOOL_TIMEOUT)
    }

    /// What: Append flags.
    ///
    /// Inputs:
    /// - `args`: Flags such as `-Qi`; never package or repository names.
    ///
    /// Output:
    /// - Updated command.
    ///
    /// Details:
    /// - Names go through [`ToolCommand::operands`], which adds `--`.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.args
            .extend(args.into_iter().map(|a| a.as_ref().to_string()));
        self
    }

    /// What: Append `--` and then the operands.
    ///
    /// Inputs:
    /// - `operands`: Package or repository names.
    ///
    /// Output:
    /// - Updated command.
    ///
    /// Details:
    /// - The first operand that starts with `-` is remembered; [`ToolCommand::run`] then
    ///   refuses to spawn. Call sites keep their own earlier `is_option_like` returns.
    #[must_use]
    pub fn operands<I, S>(mut self, operands: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.args.push(END_OF_OPTIONS.to_string());
        for operand in operands {
            let operand = operand.as_ref();
            if self.option_like.is_none() && is_option_like(operand) {
                self.option_like = Some(operand.to_string());
            }
            self.args.push(operand.to_string());
        }
        self
    }

    /// What: Replace the deadline.
    ///
    /// Inputs:
    /// - `timeout`: New deadline.
    ///
    /// Output:
    /// - Updated command.
    ///
    /// Details:
    /// - The test override still takes precedence in test builds.
    #[cfg_attr(
        not(feature = "deps"),
        allow(dead_code, reason = "only the deps feature uses it")
    )]
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// What: Send stderr to the null device instead of capturing it.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Updated command; `Output::stderr` will be empty.
    ///
    /// Details:
    /// - For sites that ignored stderr before (`Stdio::null`).
    #[cfg_attr(
        not(feature = "deps"),
        allow(dead_code, reason = "only the deps feature uses it")
    )]
    #[must_use]
    pub const fn discard_stderr(mut self) -> Self {
        self.capture_stderr = false;
        self
    }

    /// What: Lower the stdout cap (tests only).
    ///
    /// Inputs:
    /// - `bytes`: New cap.
    ///
    /// Output:
    /// - Updated command.
    ///
    /// Details:
    /// - None.
    #[cfg(test)]
    #[must_use]
    pub const fn max_stdout_bytes(mut self, bytes: usize) -> Self {
        self.max_stdout = bytes;
        self
    }

    /// What: Command line for messages.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Program and arguments joined by spaces, e.g. `pacman -Qi -- foo`.
    ///
    /// Details:
    /// - Not shell-quoted; for logs and error text only.
    #[must_use]
    pub fn display(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// What: Run the tool and collect its output.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - `Ok(Output)` when the tool exited (any status) within its deadline and caps.
    ///
    /// # Errors
    ///
    /// - The spawn error, unchanged (`NotFound` when the tool is not installed).
    /// - `InvalidInput` for an option-like operand (nothing spawned).
    /// - `TimedOut` when the deadline passed; the tool was killed and reaped.
    /// - `Other` when a stream exceeded its cap; the tool was killed and reaped.
    /// - A pipe read error.
    ///
    /// Details:
    /// - Blocking; call it from `spawn_blocking` in async code.
    pub fn run(&self) -> io::Result<Output> {
        if let Some(operand) = &self.option_like {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{}: operand '{operand}' looks like an option",
                    self.display()
                ),
            ));
        }
        let started = Instant::now();
        let mut child = self.build_command().spawn()?;
        let mut readers = match self.spawn_readers(&mut child) {
            Ok(readers) => readers,
            Err((error, handles)) => {
                kill_and_reap(&mut child, &self.program);
                for (_, handle) in handles {
                    let _ = handle.join();
                }
                return Err(error);
            }
        };
        let deadline = started + effective_timeout(self.timeout);
        let completion = await_completion(&mut child, &mut readers, deadline);
        self.finish(child, readers, completion, started)
    }

    /// What: Build the `std::process::Command`.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Command with environment, pipes and (Unix) its own process group.
    ///
    /// Details:
    /// - None.
    fn build_command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(if self.capture_stderr {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command
    }

    /// What: Start one reader thread per piped stream.
    ///
    /// Inputs:
    /// - `child`: Spawned child; its pipes are taken.
    ///
    /// Output:
    /// - [`Readers`] on success.
    ///
    /// # Errors
    ///
    /// - The thread-spawn error plus the handles of readers already started, so the
    ///   caller can kill the child and join them.
    ///
    /// Details:
    /// - None.
    fn spawn_readers(&self, child: &mut Child) -> Result<Readers, (io::Error, ReaderHandles)> {
        let (tx, rx) = mpsc::channel();
        let mut handles = Vec::with_capacity(2);
        if let Some(stdout) = child.stdout.take() {
            match spawn_reader::<ChildStdout>(stdout, Stream::Stdout, self.max_stdout, tx.clone()) {
                Ok(handle) => handles.push((Stream::Stdout, handle)),
                Err(e) => return Err((e, handles)),
            }
        }
        if let Some(stderr) = child.stderr.take() {
            match spawn_reader::<ChildStderr>(stderr, Stream::Stderr, self.max_stderr, tx) {
                Ok(handle) => handles.push((Stream::Stderr, handle)),
                Err(e) => return Err((e, handles)),
            }
        }
        Ok(Readers {
            handles,
            rx,
            done: Vec::new(),
        })
    }

    /// What: Turn a completion into the result, killing and reaping when needed.
    ///
    /// Inputs:
    /// - `child`: The child (not yet reaped unless it exited).
    /// - `readers`: Reader threads and their channel.
    /// - `completion`: How waiting ended.
    /// - `started`: Spawn time, for the elapsed-time log.
    ///
    /// Output:
    /// - The tool's output or the matching error.
    ///
    /// # Errors
    ///
    /// - See [`ToolCommand::run`].
    ///
    /// Details:
    /// - None.
    fn finish(
        &self,
        mut child: Child,
        readers: Readers,
        completion: Completion,
        started: Instant,
    ) -> io::Result<Output> {
        let status = match completion {
            Completion::Exited(status) => status,
            Completion::TimedOut => {
                kill_and_reap(&mut child, &self.program);
                collect_readers(readers, &self.program);
                let elapsed = started.elapsed();
                warn!(
                    command = %self.display(),
                    elapsed_ms = elapsed.as_millis(),
                    "tool did not finish within its deadline and was killed"
                );
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "{} did not finish within {} s and was killed",
                        self.display(),
                        effective_timeout(self.timeout).as_secs_f64()
                    ),
                ));
            }
            Completion::OverCap(stream) => {
                kill_and_reap(&mut child, &self.program);
                collect_readers(readers, &self.program);
                let cap = match stream {
                    Stream::Stdout => self.max_stdout,
                    Stream::Stderr => self.max_stderr,
                };
                warn!(command = %self.display(), stream = stream.name(), cap, "tool output over cap; killed");
                return Err(io::Error::other(format!(
                    "{} produced more than {cap} bytes on {}; output discarded",
                    self.display(),
                    stream.name()
                )));
            }
            Completion::Failed(error) => {
                kill_and_reap(&mut child, &self.program);
                collect_readers(readers, &self.program);
                return Err(error);
            }
        };
        let (stdout, stderr) = collect_readers(readers, &self.program);
        debug!(command = %self.display(), elapsed_ms = started.elapsed().as_millis(), "tool finished");
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }
}

/// What: A read-only tool query running on its own thread, see [`overlap`].
///
/// Inputs:
/// - Built by [`overlap`].
///
/// Output:
/// - [`Overlapped::join`] returns the query's result.
///
/// Details:
/// - Keeps the query so that `join` can run it inline when no thread could be started.
#[cfg_attr(
    not(feature = "deps"),
    allow(dead_code, reason = "only the deps feature uses it")
)]
pub struct Overlapped<'scope, T, F> {
    /// Running thread; `None` when it could not be started.
    handle: Option<ScopedJoinHandle<'scope, T>>,
    /// The query itself.
    run: F,
}

impl<T, F: Fn() -> T> Overlapped<'_, T, F> {
    /// What: Wait for the query.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - The query's result.
    ///
    /// Details:
    /// - Runs the query on the calling thread when its thread could not be started.
    #[cfg_attr(
        not(feature = "deps"),
        allow(dead_code, reason = "only the deps feature uses it")
    )]
    pub fn join(self) -> T {
        self.handle
            .and_then(|handle| handle.join().ok())
            .unwrap_or_else(self.run)
    }
}

/// What: Start an independent read-only tool query while the caller runs another one.
///
/// Inputs:
/// - `scope`: Thread scope that bounds the query's lifetime.
/// - `run`: Query to run; every tool call in it keeps its own deadline.
///
/// Output:
/// - [`Overlapped`] to join.
///
/// Details:
/// - The caller's `tracing` subscriber and span also apply on the new thread, so logs do not
///   depend on whether a query was overlapped.
#[cfg_attr(
    not(feature = "deps"),
    allow(dead_code, reason = "only the deps feature uses it")
)]
pub fn overlap<'scope, T, F>(scope: &'scope Scope<'scope, '_>, run: F) -> Overlapped<'scope, T, F>
where
    T: Send + 'scope,
    F: Fn() -> T + Copy + Send + 'scope,
{
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    let span = tracing::Span::current();
    let handle = std::thread::Builder::new()
        .name("atk-query".to_string())
        .spawn_scoped(scope, move || {
            tracing::dispatcher::with_default(&dispatch, || span.in_scope(run))
        })
        .ok();
    Overlapped { handle, run }
}

/// What: Start a thread draining one pipe into a capped buffer.
///
/// Inputs:
/// - `pipe`: Child pipe end.
/// - `stream`: Which stream it is.
/// - `cap`: Maximum bytes to keep.
/// - `tx`: Channel for the final [`ReaderDone`].
///
/// Output:
/// - Thread handle.
///
/// # Errors
///
/// - Thread creation error.
///
/// Details:
/// - On a cap breach the reader stops and drops the pipe, so the tool gets `SIGPIPE`.
fn spawn_reader<R: Read + Send + 'static>(
    pipe: R,
    stream: Stream,
    cap: usize,
    tx: Sender<ReaderDone>,
) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(format!("atk-tool-{}", stream.name()))
        .spawn(move || {
            let done = drain_capped(pipe, stream, cap);
            let _ = tx.send(done);
        })
}

/// What: Read a pipe to EOF, stopping when the cap would be exceeded.
///
/// Inputs:
/// - `pipe`: Pipe to read (dropped on return).
/// - `stream`: Which stream it is.
/// - `cap`: Maximum bytes to keep.
///
/// Output:
/// - [`ReaderDone`] with the bytes and the stop reason.
///
/// Details:
/// - `Interrupted` reads are retried.
fn drain_capped<R: Read>(mut pipe: R, stream: Stream, cap: usize) -> ReaderDone {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; READ_CHUNK_BYTES];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if bytes.len() + n > cap {
                    return ReaderDone {
                        stream,
                        bytes,
                        over_cap: true,
                        error: None,
                    };
                }
                bytes.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                return ReaderDone {
                    stream,
                    bytes,
                    over_cap: false,
                    error: Some(e),
                };
            }
        }
    }
    ReaderDone {
        stream,
        bytes,
        over_cap: false,
        error: None,
    }
}

/// What: Wait until both pipes close and the tool exits, or the deadline passes.
///
/// Inputs:
/// - `child`: Spawned child.
/// - `readers`: Reader threads; finished output is stored in `readers.done`.
/// - `deadline`: Absolute deadline.
///
/// Output:
/// - The [`Completion`].
///
/// Details:
/// - None.
fn await_completion(child: &mut Child, readers: &mut Readers, deadline: Instant) -> Completion {
    while readers.done.len() < readers.handles.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Completion::TimedOut;
        }
        match readers.rx.recv_timeout(remaining) {
            Ok(done) => {
                let stream = done.stream;
                readers.done.push((stream, done.bytes));
                if done.over_cap {
                    return Completion::OverCap(stream);
                }
                if let Some(error) = done.error {
                    return Completion::Failed(error);
                }
            }
            Err(RecvTimeoutError::Timeout) => return Completion::TimedOut,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    poll_exit(child, deadline)
}

/// What: Poll `try_wait` with a doubling sleep until the tool exits or the deadline passes.
///
/// Inputs:
/// - `child`: Child whose pipes are already closed.
/// - `deadline`: Absolute deadline.
///
/// Output:
/// - `Exited`, `TimedOut` or `Failed`.
///
/// Details:
/// - The common case (the tool exited when it closed its pipes) returns on the first try.
fn poll_exit(child: &mut Child, deadline: Instant) -> Completion {
    let doubling = std::iter::successors(Some(POLL_START * 2), |pause| {
        Some((*pause * 2).min(POLL_MAX))
    });
    let mut pauses = [POLL_EARLY, POLL_START.saturating_sub(POLL_EARLY)]
        .into_iter()
        .chain(doubling);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Completion::Exited(status),
            Ok(None) => {}
            Err(e) => return Completion::Failed(e),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Completion::TimedOut;
        }
        std::thread::sleep(pauses.next().unwrap_or(POLL_MAX).min(remaining));
    }
}

/// What: Join the reader threads and return the captured bytes.
///
/// Inputs:
/// - `readers`: Reader threads and their channel.
/// - `program`: Tool name for the detach warning.
///
/// Output:
/// - `(stdout, stderr)`; empty for a stream that was not captured or not finished.
///
/// Details:
/// - Readers that do not finish within [`READER_GRACE`] (a descendant escaped the process
///   group and holds the pipe) are detached with a `warn!`.
fn collect_readers(readers: Readers, program: &str) -> (Vec<u8>, Vec<u8>) {
    let mut done = readers.done;
    let grace_end = Instant::now() + READER_GRACE;
    while done.len() < readers.handles.len() {
        let remaining = grace_end.saturating_duration_since(Instant::now());
        match readers.rx.recv_timeout(remaining) {
            Ok(message) => done.push((message.stream, message.bytes)),
            Err(_) => break,
        }
    }
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    for (stream, handle) in readers.handles {
        let Some(index) = done.iter().position(|(s, _)| *s == stream) else {
            warn!(
                program,
                stream = stream.name(),
                "reader still blocked after the tool was killed (a descendant left its process group); detaching it"
            );
            #[cfg(test)]
            DETACHED_READERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            drop(handle);
            continue;
        };
        let (_, bytes) = done.swap_remove(index);
        let _ = handle.join();
        match stream {
            Stream::Stdout => stdout = bytes,
            Stream::Stderr => stderr = bytes,
        }
    }
    (stdout, stderr)
}

/// What: Kill the tool (its whole process group on Unix) and reap it.
///
/// Inputs:
/// - `child`: Child not yet reaped.
/// - `program`: Tool name for logs.
///
/// Output:
/// - None; errors are logged at `debug!`.
///
/// Details:
/// - The child is the group leader and not yet reaped, so its PID still names the group.
/// - `ESRCH` (group already gone) and `InvalidInput` (child already exited) are ignored.
fn kill_and_reap(child: &mut Child, program: &str) {
    #[cfg(unix)]
    {
        let pid = rustix::process::Pid::from_child(child);
        if let Err(e) = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL)
            && e != rustix::io::Errno::SRCH
        {
            debug!(program, error = %e, "killing the process group failed; killing the child");
            let _ = child.kill();
        }
    }
    #[cfg(not(unix))]
    {
        if let Err(e) = child.kill()
            && e.kind() != io::ErrorKind::InvalidInput
        {
            debug!(program, error = %e, "killing the tool failed");
        }
    }
    if let Err(e) = child.wait() {
        debug!(program, error = %e, "reaping the tool failed");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{ToolCommand, detached_reader_count, override_timeouts};
    use crate::test_support::{FakeReply, FakeTools};
    use std::io::ErrorKind;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// What: Read a PID a fake script wrote next to itself.
    ///
    /// Inputs:
    /// - `dir`: Fake-tool directory.
    /// - `file`: File name holding the PID.
    ///
    /// Output:
    /// - The PID.
    ///
    /// Details:
    /// - Panics when the file is missing (test helper).
    fn read_pid(dir: &Path, file: &str) -> u32 {
        std::fs::read_to_string(dir.join(file))
            .expect("pid file")
            .trim()
            .parse()
            .expect("pid")
    }

    /// What: Wait until `/proc/<pid>` disappears.
    ///
    /// Inputs:
    /// - `pid`: Process ID.
    ///
    /// Output:
    /// - `true` when the process is gone within 2 s.
    ///
    /// Details:
    /// - A grandchild killed with the group is reaped by init/the subreaper, not by us,
    ///   so its `/proc` entry may linger for a moment.
    fn process_gone(pid: u32) -> bool {
        let path = format!("/proc/{pid}");
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            if !Path::new(&path).exists() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// What: T-AST16-1, a fast tool's output is returned unchanged.
    ///
    /// Inputs:
    /// - Canned `pacman -Qq` replying `a\nb\n`.
    ///
    /// Output:
    /// - `Ok`, success status, exact stdout.
    ///
    /// Details:
    /// - New-helper unit test.
    #[test]
    fn run_returns_output_of_fast_tool() {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[("-Qq", FakeReply::ok("a\nb\n"))],
            &FakeReply::fail(1, ""),
        );
        let _path = tools.isolate_path();
        let output = ToolCommand::pacman().args(["-Qq"]).run().expect("run");
        assert!(output.status.success());
        assert_eq!(output.stdout, b"a\nb\n");
    }

    /// What: T-AST16-2, a stalled tool is killed at the deadline and reaped.
    ///
    /// Inputs:
    /// - Script that records its PID and execs `sleep 3600`; deadline 300 ms.
    ///
    /// Output:
    /// - `TimedOut` naming the command, returned within 5 s, PID gone.
    ///
    /// Details:
    /// - Linux only (`/proc`).
    #[cfg(target_os = "linux")]
    #[test]
    fn run_times_out_and_reaps_child() {
        let tools = FakeTools::new();
        tools.script(
            "pacman",
            r#"echo $$ > "$(dirname "$0")/.pid"; exec sleep 3600"#,
        );
        let _path = tools.isolate_path();
        let _timeout = override_timeouts(Duration::from_millis(300));
        let started = Instant::now();
        let error = ToolCommand::pacman()
            .args(["-Qq"])
            .run()
            .expect_err("timeout");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        let message = error.to_string();
        assert!(
            message.contains("pacman") && message.contains("killed"),
            "{message}"
        );
        let pid = read_pid(tools.bin_dir(), ".pid");
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "child {pid} not reaped"
        );
    }

    /// What: T-AST16-3, stdout and stderr are drained concurrently.
    ///
    /// Inputs:
    /// - Script alternating 100 KiB writes to stdout and stderr, 8 times each.
    ///
    /// Output:
    /// - `Ok` with 819,200 bytes on each stream.
    ///
    /// Details:
    /// - A sequential reader deadlocks after the first chunk (64 KiB pipe buffer).
    #[test]
    fn run_drains_both_pipes_concurrently() {
        let tools = FakeTools::new();
        tools.script(
            "pacman",
            "for i in 1 2 3 4 5 6 7 8; do head -c 102400 /dev/zero; head -c 102400 /dev/zero >&2; done",
        );
        let _path = tools.isolate_path();
        let _timeout = override_timeouts(Duration::from_secs(5));
        let output = ToolCommand::pacman().args(["-Qq"]).run().expect("run");
        assert_eq!(output.stdout.len(), 819_200);
        assert_eq!(output.stderr.len(), 819_200);
    }

    /// What: T-AST16-4, output above the cap kills the tool.
    ///
    /// Inputs:
    /// - Script `exec yes`, stdout cap 1 MiB.
    ///
    /// Output:
    /// - `Err` naming the cap, returned within 5 s.
    ///
    /// Details:
    /// - None.
    #[test]
    fn run_kills_on_output_cap() {
        let tools = FakeTools::new();
        tools.script("pacman", "exec yes");
        let _path = tools.isolate_path();
        let started = Instant::now();
        let error = ToolCommand::pacman()
            .args(["-Qq"])
            .max_stdout_bytes(1 << 20)
            .run()
            .expect_err("cap");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            error.to_string().contains("more than 1048576 bytes"),
            "{error}"
        );
    }

    /// What: T-AST16-5, a tool that closes its pipes but keeps running still times out.
    ///
    /// Inputs:
    /// - Script closing stdout/stderr, then `exec sleep 3600`; deadline 300 ms.
    ///
    /// Output:
    /// - `TimedOut`, PID gone.
    ///
    /// Details:
    /// - Exercises the `try_wait` polling path.
    #[cfg(target_os = "linux")]
    #[test]
    fn run_child_that_closes_pipes_but_keeps_running_times_out() {
        let tools = FakeTools::new();
        tools.script(
            "pacman",
            r#"echo $$ > "$(dirname "$0")/.pid"; exec >&- 2>&-; exec sleep 3600"#,
        );
        let _path = tools.isolate_path();
        let _timeout = override_timeouts(Duration::from_millis(300));
        let error = ToolCommand::pacman()
            .args(["-Qq"])
            .run()
            .expect_err("timeout");
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        let pid = read_pid(tools.bin_dir(), ".pid");
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "child {pid} not reaped"
        );
    }

    /// What: T-AST16-7, a missing tool is reported as `NotFound`.
    ///
    /// Inputs:
    /// - Empty fake directory as `PATH`.
    ///
    /// Output:
    /// - Error kind `NotFound` (wave 3 maps it to `IndexError::ToolMissing`).
    ///
    /// Details:
    /// - None.
    #[test]
    fn missing_tool_is_not_found() {
        let tools = FakeTools::new();
        let _path = tools.isolate_path();
        let error = ToolCommand::pacman()
            .args(["-Qq"])
            .run()
            .expect_err("missing");
        assert_eq!(error.kind(), ErrorKind::NotFound);
    }

    /// What: T-AST16-8, operands follow `--`.
    ///
    /// Inputs:
    /// - `pacman -Qi` with operand `foo`.
    ///
    /// Output:
    /// - Raw argv `["-Qi", "--", "foo"]`.
    ///
    /// Details:
    /// - None.
    #[test]
    fn operands_insert_end_of_options() {
        let tools = FakeTools::new();
        tools.canned("pacman", &[], &FakeReply::ok(""));
        let _path = tools.isolate_path();
        let command = ToolCommand::pacman().args(["-Qi"]).operands(["foo"]);
        assert_eq!(command.display(), "pacman -Qi -- foo");
        command.run().expect("run");
        assert_eq!(tools.invocations("pacman"), vec![vec!["-Qi", "--", "foo"]]);
    }

    /// What: T-AST16-8, an option-like operand is refused without spawning.
    ///
    /// Inputs:
    /// - Operand `--help`.
    ///
    /// Output:
    /// - `InvalidInput`, no invocation.
    ///
    /// Details:
    /// - None.
    #[test]
    fn option_like_operand_is_not_spawned() {
        let tools = FakeTools::new();
        tools.canned("pacman", &[], &FakeReply::ok(""));
        let _path = tools.isolate_path();
        let error = ToolCommand::pacman()
            .args(["-Qi"])
            .operands(["--help"])
            .run()
            .expect_err("refused");
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(tools.invocation_count("pacman"), 0);
    }

    /// What: T-AST16-9, killing a helper also kills the children it started.
    ///
    /// Inputs:
    /// - `paru` script backgrounding `sleep 3600` (inherits both pipes) and waiting; 300 ms.
    ///
    /// Output:
    /// - `TimedOut` within 5 s, grandchild gone, no reader detached.
    ///
    /// Details:
    /// - Without the process-group kill the readers block until `sleep` exits.
    #[cfg(target_os = "linux")]
    #[test]
    fn run_kills_helper_descendants() {
        let tools = FakeTools::new();
        tools.script(
            "paru",
            r#"sleep 3600 & echo $! > "$(dirname "$0")/.child"; wait"#,
        );
        let _path = tools.isolate_path();
        let _timeout = override_timeouts(Duration::from_millis(300));
        let detached_before = detached_reader_count();
        let started = Instant::now();
        let error = ToolCommand::helper("paru")
            .args(["-Si"])
            .operands(["x"])
            .run()
            .expect_err("timeout");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        let child = read_pid(tools.bin_dir(), ".child");
        assert!(process_gone(child), "grandchild {child} still running");
        assert_eq!(detached_reader_count(), detached_before);
    }
}
