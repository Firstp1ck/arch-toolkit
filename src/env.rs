//! Environment variable configuration for arch-toolkit.
//!
//! This module provides utilities for reading configuration from environment variables,
//! allowing zero-code configuration for CI/CD pipelines, Docker containers, and runtime adjustments.

#[cfg(feature = "aur")]
use std::time::Duration;

/// Expected format of `u64` second values, used in warnings.
#[cfg(feature = "aur")]
const EXPECT_SECONDS: &str = "whole seconds (u64)";
/// Expected format of `u32` count values, used in warnings.
#[cfg(feature = "aur")]
const EXPECT_U32: &str = "non-negative integer (u32)";
/// Expected format of `u64` millisecond values, used in warnings.
#[cfg(feature = "aur")]
const EXPECT_MILLIS: &str = "milliseconds (u64)";
/// Expected format of `usize` values, used in warnings.
#[cfg(feature = "aur")]
const EXPECT_USIZE: &str = "non-negative integer (usize)";
/// Expected format of boolean flags, used in warnings.
#[cfg(feature = "aur")]
const EXPECT_FLAG: &str = "true/false, 1/0, yes/no, on/off";

/// What: Outcome of reading one configuration variable.
///
/// Inputs:
/// - Produced by [`parse_env`] and [`parse_flag`].
///
/// Output:
/// - `Unset` (absent or empty), `Valid(value)`, or `Invalid` (already logged).
///
/// Details:
/// - Keeps "set but wrong" distinct from "unset" so a checked API can be added later.
#[cfg(feature = "aur")]
enum EnvValue<T> {
    /// The variable is absent or empty.
    Unset,
    /// The variable parsed successfully.
    Valid(T),
    /// The variable is set but cannot be used; a warning was logged.
    Invalid,
}

#[cfg(feature = "aur")]
impl<T> EnvValue<T> {
    /// What: Convert the outcome into the readers' `Option` return value.
    ///
    /// Inputs: None (consumes `self`).
    ///
    /// Output:
    /// - `Some(value)` for `Valid`, `None` otherwise.
    ///
    /// Details:
    /// - Preserves the 0.3.0 contract that invalid values read as unset.
    fn into_option(self) -> Option<T> {
        match self {
            Self::Valid(value) => Some(value),
            Self::Unset | Self::Invalid => None,
        }
    }
}

/// What: Read the raw value of one configuration variable.
///
/// Inputs:
/// - `name`: Variable name.
///
/// Output:
/// - `Some(value)` when set to a non-empty UTF-8 string, `None` otherwise.
///
/// Details:
/// - A non-UTF-8 value is logged with `tracing::warn!` (without its bytes) and read as unset.
/// - Values are not trimmed, so surrounding whitespace makes a numeric value invalid.
#[cfg(feature = "aur")]
fn read_raw(name: &'static str) -> Option<String> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Some(value),
        Ok(_) | Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            warn_unparsable(name, "valid UTF-8 text");
            None
        }
    }
}

/// What: Log that a configuration variable is set but cannot be used.
///
/// Inputs:
/// - `name`: Variable name.
/// - `expected`: Human-readable description of the accepted format.
///
/// Output:
/// - One `WARN` event; nothing is returned.
///
/// Details:
/// - The raw value is deliberately not logged: a misplaced value could be a token or
///   other secret, and the variable name plus expected format is enough to fix it.
#[cfg(feature = "aur")]
fn warn_unparsable(name: &'static str, expected: &'static str) {
    tracing::warn!(
        variable = name,
        expected,
        "ignoring unparsable environment variable"
    );
}

/// What: Read and parse one configuration variable with `FromStr`.
///
/// Inputs:
/// - `name`: Variable name.
/// - `expected`: Accepted format, used in the warning.
///
/// Output:
/// - `Unset`, `Valid(value)`, or `Invalid` after logging a warning.
///
/// Details:
/// - Empty values count as unset and stay silent.
#[cfg(feature = "aur")]
fn parse_env<T: std::str::FromStr>(name: &'static str, expected: &'static str) -> EnvValue<T> {
    let Some(raw) = read_raw(name) else {
        return EnvValue::Unset;
    };
    raw.parse::<T>().map_or_else(
        |_| {
            warn_unparsable(name, expected);
            EnvValue::Invalid
        },
        EnvValue::Valid,
    )
}

/// What: Read one boolean configuration flag.
///
/// Inputs:
/// - `name`: Variable name.
///
/// Output:
/// - `Unset`, `Valid(flag)`, or `Invalid` after logging a warning.
///
/// Details:
/// - Accepts "true", "1", "yes", "on" and "false", "0", "no", "off", case-insensitively.
#[cfg(feature = "aur")]
fn parse_flag(name: &'static str) -> EnvValue<bool> {
    let Some(raw) = read_raw(name) else {
        return EnvValue::Unset;
    };
    match raw.to_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => EnvValue::Valid(true),
        "false" | "0" | "no" | "off" => EnvValue::Valid(false),
        _ => {
            warn_unparsable(name, EXPECT_FLAG);
            EnvValue::Invalid
        }
    }
}

/// What: Read timeout from `ARCH_TOOLKIT_TIMEOUT` environment variable.
///
/// Inputs: None
///
/// Output:
/// - `Option<Duration>` containing the timeout if the variable is set and valid, `None` otherwise
///
/// Details:
/// - Reads `ARCH_TOOLKIT_TIMEOUT` as seconds (u64)
/// - Returns `None` if variable is not set or cannot be parsed
/// - Invalid values are ignored (returns `None`) and logged with `tracing::warn!`
#[cfg(feature = "aur")]
#[must_use]
pub fn env_timeout() -> Option<Duration> {
    parse_env::<u64>("ARCH_TOOLKIT_TIMEOUT", EXPECT_SECONDS)
        .into_option()
        .map(Duration::from_secs)
}

/// What: Read user agent from `ARCH_TOOLKIT_USER_AGENT` environment variable.
///
/// Inputs: None
///
/// Output:
/// - `Option<String>` containing the user agent if the variable is set, `None` otherwise
///
/// Details:
/// - Reads `ARCH_TOOLKIT_USER_AGENT` as a string
/// - Returns `None` if variable is not set
/// - Empty strings are treated as unset (returns `None`)
/// - A non-UTF-8 value is ignored and logged with `tracing::warn!` (the bytes are not logged)
#[cfg(feature = "aur")]
#[must_use]
pub fn env_user_agent() -> Option<String> {
    read_raw("ARCH_TOOLKIT_USER_AGENT")
}

/// What: Read health check timeout from `ARCH_TOOLKIT_HEALTH_CHECK_TIMEOUT` environment variable.
///
/// Inputs: None
///
/// Output:
/// - `Option<Duration>` containing the timeout if the variable is set and valid, `None` otherwise
///
/// Details:
/// - Reads `ARCH_TOOLKIT_HEALTH_CHECK_TIMEOUT` as seconds (u64)
/// - Returns `None` if variable is not set or cannot be parsed
/// - Invalid values are ignored (returns `None`) and logged with `tracing::warn!`
#[cfg(feature = "aur")]
#[must_use]
pub fn env_health_check_timeout() -> Option<Duration> {
    parse_env::<u64>("ARCH_TOOLKIT_HEALTH_CHECK_TIMEOUT", EXPECT_SECONDS)
        .into_option()
        .map(Duration::from_secs)
}

/// What: Read max retries from `ARCH_TOOLKIT_MAX_RETRIES` environment variable.
///
/// Inputs: None
///
/// Output:
/// - `Option<u32>` containing the max retries if the variable is set and valid, `None` otherwise
///
/// Details:
/// - Reads `ARCH_TOOLKIT_MAX_RETRIES` as u32
/// - Returns `None` if variable is not set or cannot be parsed
/// - Invalid values are ignored (returns `None`) and logged with `tracing::warn!`
#[cfg(feature = "aur")]
#[must_use]
pub fn env_max_retries() -> Option<u32> {
    parse_env::<u32>("ARCH_TOOLKIT_MAX_RETRIES", EXPECT_U32).into_option()
}

/// What: Read retry enabled flag from `ARCH_TOOLKIT_RETRY_ENABLED` environment variable.
///
/// Inputs: None
///
/// Output:
/// - `Option<bool>` containing the flag if the variable is set and valid, `None` otherwise
///
/// Details:
/// - Reads `ARCH_TOOLKIT_RETRY_ENABLED` as boolean
/// - Accepts: "true", "1", "yes", "on" (case-insensitive) for `true`
/// - Accepts: "false", "0", "no", "off" (case-insensitive) for `false`
/// - Returns `None` if variable is not set or cannot be parsed
/// - Invalid values are ignored and logged with `tracing::warn!`
#[cfg(feature = "aur")]
#[must_use]
pub fn env_retry_enabled() -> Option<bool> {
    parse_flag("ARCH_TOOLKIT_RETRY_ENABLED").into_option()
}

/// What: Read retry initial delay from `ARCH_TOOLKIT_RETRY_INITIAL_DELAY_MS` environment variable.
///
/// Inputs: None
///
/// Output:
/// - `Option<u64>` containing the delay in milliseconds if the variable is set and valid, `None` otherwise
///
/// Details:
/// - Reads `ARCH_TOOLKIT_RETRY_INITIAL_DELAY_MS` as u64 (milliseconds)
/// - Returns `None` if variable is not set or cannot be parsed
/// - Invalid values are ignored (returns `None`) and logged with `tracing::warn!`
#[cfg(feature = "aur")]
#[must_use]
pub fn env_retry_initial_delay_ms() -> Option<u64> {
    parse_env::<u64>("ARCH_TOOLKIT_RETRY_INITIAL_DELAY_MS", EXPECT_MILLIS).into_option()
}

/// What: Read retry max delay from `ARCH_TOOLKIT_RETRY_MAX_DELAY_MS` environment variable.
///
/// Inputs: None
///
/// Output:
/// - `Option<u64>` containing the max delay in milliseconds if the variable is set and valid, `None` otherwise
///
/// Details:
/// - Reads `ARCH_TOOLKIT_RETRY_MAX_DELAY_MS` as u64 (milliseconds)
/// - Returns `None` if variable is not set or cannot be parsed
/// - Invalid values are ignored (returns `None`) and logged with `tracing::warn!`
#[cfg(feature = "aur")]
#[must_use]
pub fn env_retry_max_delay_ms() -> Option<u64> {
    parse_env::<u64>("ARCH_TOOLKIT_RETRY_MAX_DELAY_MS", EXPECT_MILLIS).into_option()
}

/// What: Read validation strict flag from `ARCH_TOOLKIT_VALIDATION_STRICT` environment variable.
///
/// Inputs: None
///
/// Output:
/// - `Option<bool>` containing the flag if the variable is set and valid, `None` otherwise
///
/// Details:
/// - Reads `ARCH_TOOLKIT_VALIDATION_STRICT` as boolean
/// - Accepts: "true", "1", "yes", "on" (case-insensitive) for `true`
/// - Accepts: "false", "0", "no", "off" (case-insensitive) for `false`
/// - Returns `None` if variable is not set or cannot be parsed
/// - Invalid values are ignored and logged with `tracing::warn!`
#[cfg(feature = "aur")]
#[must_use]
pub fn env_validation_strict() -> Option<bool> {
    parse_flag("ARCH_TOOLKIT_VALIDATION_STRICT").into_option()
}

/// What: Read cache size from `ARCH_TOOLKIT_CACHE_SIZE` environment variable.
///
/// Inputs: None
///
/// Output:
/// - `Option<usize>` containing the cache size if the variable is set and valid, `None` otherwise
///
/// Details:
/// - Reads `ARCH_TOOLKIT_CACHE_SIZE` as usize
/// - Returns `None` if variable is not set or cannot be parsed
/// - Invalid values are ignored (returns `None`) and logged with `tracing::warn!`
#[cfg(feature = "aur")]
#[must_use]
pub fn env_cache_size() -> Option<usize> {
    parse_env::<usize>("ARCH_TOOLKIT_CACHE_SIZE", EXPECT_USIZE).into_option()
}

/// Test-only helpers that make process-global environment mutation deterministic.
///
/// Details:
/// - `ARCH_TOOLKIT_*` variables are process-global, so concurrently running unit
///   tests would otherwise observe each other's writes. Every test that reads or
///   writes them must hold the guard returned by [`test_support::lock_env`].
#[cfg(test)]
#[allow(clippy::redundant_pub_crate)]
pub(crate) mod test_support {
    use std::fmt::Write as _;
    use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
    use tracing::field::{Field, Visit};
    use tracing::{Event, Level, Metadata, Subscriber, span};

    /// Every `ARCH_TOOLKIT_*` variable owned by the crate configuration surface.
    ///
    /// Details:
    /// - The guard clears all of them on acquisition and restores them on drop,
    ///   so each test starts from a known-empty configuration environment.
    pub(crate) const MANAGED_VARS: &[&str] = &[
        "ARCH_TOOLKIT_TIMEOUT",
        "ARCH_TOOLKIT_USER_AGENT",
        "ARCH_TOOLKIT_HEALTH_CHECK_TIMEOUT",
        "ARCH_TOOLKIT_MAX_RETRIES",
        "ARCH_TOOLKIT_RETRY_ENABLED",
        "ARCH_TOOLKIT_RETRY_INITIAL_DELAY_MS",
        "ARCH_TOOLKIT_RETRY_MAX_DELAY_MS",
        "ARCH_TOOLKIT_VALIDATION_STRICT",
        "ARCH_TOOLKIT_CACHE_SIZE",
    ];

    /// Process-wide mutex serializing every environment-mutating test.
    static ENV_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

    /// What: RAII guard that owns exclusive access to the `ARCH_TOOLKIT_*` environment.
    ///
    /// Inputs:
    /// - Constructed only through [`lock_env`].
    ///
    /// Output:
    /// - Exclusive, restoring access to the managed environment variables.
    ///
    /// Details:
    /// - Holds the process-wide mutex for its whole lifetime.
    /// - Clears all managed variables on acquisition and restores the previously
    ///   observed values on drop, including for panicking tests.
    pub(crate) struct EnvGuard {
        /// Held lock keeping other environment tests out of the critical section.
        _lock: MutexGuard<'static, ()>,
        /// Values observed at acquisition time, restored on drop.
        saved: Vec<(&'static str, Option<String>)>,
    }

    #[allow(clippy::unused_self)]
    impl EnvGuard {
        /// What: Set a managed environment variable inside the guarded section.
        ///
        /// Inputs:
        /// - `key`: One of [`MANAGED_VARS`].
        /// - `value`: Raw value to expose to the configuration readers.
        ///
        /// Output:
        /// - The variable is visible to this process until the guard is dropped.
        ///
        /// Details:
        /// - Panics when `key` is not managed, because such a variable would not
        ///   be restored on drop and could leak into other tests.
        pub(crate) fn set(&self, key: &'static str, value: &str) {
            assert!(
                MANAGED_VARS.contains(&key),
                "{key} is not a managed ARCH_TOOLKIT_* test variable"
            );
            // SAFETY: the guard holds the process-wide environment mutex, so no
            // other test thread reads or writes the environment concurrently.
            unsafe {
                std::env::set_var(key, value);
            }
        }

        /// What: Remove a managed environment variable inside the guarded section.
        ///
        /// Inputs:
        /// - `key`: One of [`MANAGED_VARS`].
        ///
        /// Output:
        /// - The variable is unset for this process until the guard is dropped.
        ///
        /// Details:
        /// - Acquisition already clears every managed variable; this exists for
        ///   tests that unset a value in the middle of a scenario.
        pub(crate) fn remove(&self, key: &'static str) {
            assert!(
                MANAGED_VARS.contains(&key),
                "{key} is not a managed ARCH_TOOLKIT_* test variable"
            );
            // SAFETY: see `set`.
            unsafe {
                std::env::remove_var(key);
            }
        }

        /// What: Set a managed environment variable to raw OS bytes inside the guarded section.
        ///
        /// Inputs:
        /// - `key`: One of [`MANAGED_VARS`].
        /// - `value`: Raw value, which may be invalid UTF-8.
        ///
        /// Output:
        /// - The variable is visible to this process until the guard is dropped.
        ///
        /// Details:
        /// - Used to exercise the non-UTF-8 path of the configuration readers.
        #[cfg(unix)]
        pub(crate) fn set_os(&self, key: &'static str, value: &std::ffi::OsStr) {
            assert!(
                MANAGED_VARS.contains(&key),
                "{key} is not a managed ARCH_TOOLKIT_* test variable"
            );
            // SAFETY: see `set`.
            unsafe {
                std::env::set_var(key, value);
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                // SAFETY: the guard still owns the environment mutex here.
                unsafe {
                    match value {
                        Some(previous) => std::env::set_var(key, previous),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
    }

    /// What: Acquire exclusive, restoring access to the `ARCH_TOOLKIT_*` environment.
    ///
    /// Inputs: None.
    ///
    /// Output:
    /// - An [`EnvGuard`] with every managed variable cleared.
    ///
    /// Details:
    /// - Recovers from mutex poisoning so one failing test cannot cascade into
    ///   unrelated failures; the guard restores state regardless.
    /// - Makes the environment tests deterministic under `cargo test` without
    ///   `--test-threads=1`.
    pub(crate) fn lock_env() -> EnvGuard {
        let lock = ENV_MUTEX
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        let saved = MANAGED_VARS
            .iter()
            .map(|key| (*key, std::env::var(key).ok()))
            .collect();

        for key in MANAGED_VARS {
            // SAFETY: the mutex is held, so no other test thread touches the environment.
            unsafe {
                std::env::remove_var(key);
            }
        }

        EnvGuard { _lock: lock, saved }
    }

    /// What: Minimal `tracing` subscriber that records every `WARN` event's fields as text.
    ///
    /// Inputs:
    /// - Installed for one closure by [`capture_warnings`].
    ///
    /// Output:
    /// - One rendered `name=value` line per `WARN` event in `events`.
    ///
    /// Details:
    /// - Spans are accepted and ignored; only events are inspected.
    struct WarnRecorder {
        /// Rendered fields of each recorded warning, in emission order.
        events: Arc<Mutex<Vec<String>>>,
    }

    /// What: Field visitor that appends `name=value` pairs to a string.
    ///
    /// Inputs:
    /// - The target buffer for one event.
    ///
    /// Output:
    /// - Each recorded field appended to the buffer, separated by spaces.
    ///
    /// Details:
    /// - Uses the `Debug` rendering so every field type is captured.
    struct FieldText<'a>(&'a mut String);

    impl Visit for FieldText<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            let _ = write!(self.0, "{}={value:?} ", field.name());
        }
    }

    impl Subscriber for WarnRecorder {
        fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }

        fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

        fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

        fn event(&self, event: &Event<'_>) {
            if *event.metadata().level() != Level::WARN {
                return;
            }
            let mut text = String::new();
            event.record(&mut FieldText(&mut text));
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(text);
        }

        fn enter(&self, _span: &span::Id) {}

        fn exit(&self, _span: &span::Id) {}
    }

    /// What: Run a closure with a thread-local subscriber that records `WARN` events.
    ///
    /// Inputs:
    /// - `run`: Code whose warnings should be captured.
    ///
    /// Output:
    /// - The closure's result and the rendered fields of each `WARN` event.
    ///
    /// Details:
    /// - Only events emitted on the calling thread are captured.
    pub(crate) fn capture_warnings<R>(run: impl FnOnce() -> R) -> (R, Vec<String>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorder = WarnRecorder {
            events: Arc::clone(&events),
        };
        let result = tracing::subscriber::with_default(recorder, run);
        let warnings = events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        (result, warnings)
    }
}

#[cfg(test)]
#[cfg(feature = "aur")]
#[allow(clippy::significant_drop_tightening)]
mod tests {
    use super::test_support::{capture_warnings, lock_env};
    use super::*;

    #[test]
    fn test_env_timeout_valid() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_TIMEOUT", "60");
        assert_eq!(env_timeout(), Some(Duration::from_mins(1)));
    }

    #[test]
    fn test_env_timeout_invalid() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_TIMEOUT", "invalid");
        assert_eq!(env_timeout(), None);
    }

    #[test]
    fn test_env_timeout_missing() {
        let _env = lock_env();
        assert_eq!(env_timeout(), None);
    }

    #[test]
    fn test_env_user_agent_valid() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_USER_AGENT", "my-app/1.0");
        assert_eq!(env_user_agent(), Some("my-app/1.0".to_string()));
    }

    #[test]
    fn test_env_user_agent_empty() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_USER_AGENT", "");
        assert_eq!(env_user_agent(), None);
    }

    #[test]
    fn test_env_user_agent_missing() {
        let _env = lock_env();
        assert_eq!(env_user_agent(), None);
    }

    #[test]
    fn test_env_health_check_timeout_valid() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_HEALTH_CHECK_TIMEOUT", "10");
        assert_eq!(env_health_check_timeout(), Some(Duration::from_secs(10)));
    }

    #[test]
    fn test_env_health_check_timeout_missing() {
        let _env = lock_env();
        assert_eq!(env_health_check_timeout(), None);
    }

    #[test]
    fn test_env_max_retries_valid() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_MAX_RETRIES", "5");
        assert_eq!(env_max_retries(), Some(5));
    }

    #[test]
    fn test_env_max_retries_invalid() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_MAX_RETRIES", "invalid");
        assert_eq!(env_max_retries(), None);
    }

    #[test]
    fn test_env_max_retries_missing() {
        let _env = lock_env();
        assert_eq!(env_max_retries(), None);
    }

    #[test]
    fn test_env_retry_enabled_true() {
        let env = lock_env();
        for value in ["true", "TRUE", "True", "1", "yes", "YES", "on", "ON"] {
            env.set("ARCH_TOOLKIT_RETRY_ENABLED", value);
            assert_eq!(env_retry_enabled(), Some(true), "Failed for value: {value}");
        }
    }

    #[test]
    fn test_env_retry_enabled_false() {
        let env = lock_env();
        for value in ["false", "FALSE", "False", "0", "no", "NO", "off", "OFF"] {
            env.set("ARCH_TOOLKIT_RETRY_ENABLED", value);
            assert_eq!(
                env_retry_enabled(),
                Some(false),
                "Failed for value: {value}"
            );
        }
    }

    #[test]
    fn test_env_retry_enabled_invalid() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_RETRY_ENABLED", "maybe");
        assert_eq!(env_retry_enabled(), None);
    }

    #[test]
    fn test_env_retry_enabled_missing() {
        let _env = lock_env();
        assert_eq!(env_retry_enabled(), None);
    }

    #[test]
    fn test_env_retry_initial_delay_ms_valid() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_RETRY_INITIAL_DELAY_MS", "2000");
        assert_eq!(env_retry_initial_delay_ms(), Some(2000));
    }

    #[test]
    fn test_env_retry_initial_delay_ms_missing() {
        let _env = lock_env();
        assert_eq!(env_retry_initial_delay_ms(), None);
    }

    #[test]
    fn test_env_retry_max_delay_ms_valid() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_RETRY_MAX_DELAY_MS", "60000");
        assert_eq!(env_retry_max_delay_ms(), Some(60000));
    }

    #[test]
    fn test_env_retry_max_delay_ms_missing() {
        let _env = lock_env();
        assert_eq!(env_retry_max_delay_ms(), None);
    }

    #[test]
    fn test_env_validation_strict_true() {
        let env = lock_env();
        for value in ["true", "TRUE", "1", "yes", "on"] {
            env.set("ARCH_TOOLKIT_VALIDATION_STRICT", value);
            assert_eq!(
                env_validation_strict(),
                Some(true),
                "Failed for value: {value}"
            );
        }
    }

    #[test]
    fn test_env_validation_strict_false() {
        let env = lock_env();
        for value in ["false", "FALSE", "0", "no", "off"] {
            env.set("ARCH_TOOLKIT_VALIDATION_STRICT", value);
            assert_eq!(
                env_validation_strict(),
                Some(false),
                "Failed for value: {value}"
            );
        }
    }

    #[test]
    fn test_env_validation_strict_missing() {
        let _env = lock_env();
        assert_eq!(env_validation_strict(), None);
    }

    #[test]
    fn test_env_cache_size_valid() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_CACHE_SIZE", "200");
        assert_eq!(env_cache_size(), Some(200));
    }

    #[test]
    fn test_env_cache_size_invalid() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_CACHE_SIZE", "invalid");
        assert_eq!(env_cache_size(), None);
    }

    #[test]
    fn test_env_cache_size_missing() {
        let _env = lock_env();
        assert_eq!(env_cache_size(), None);
    }

    #[test]
    /// What: Verify the environment guard restores pre-existing values on drop.
    ///
    /// Inputs:
    /// - A managed variable set outside the guard, then overwritten inside it.
    ///
    /// Output:
    /// - The original value is observable again after the guard is dropped.
    ///
    /// Details:
    /// - Protects the isolation contract that keeps parallel test runs deterministic.
    fn test_env_guard_restores_previous_values() {
        let outer = lock_env();
        outer.set("ARCH_TOOLKIT_TIMEOUT", "111");

        {
            let inner_saved = std::env::var("ARCH_TOOLKIT_TIMEOUT").ok();
            assert_eq!(inner_saved.as_deref(), Some("111"));
        }

        outer.remove("ARCH_TOOLKIT_TIMEOUT");
        assert_eq!(env_timeout(), None);
    }

    #[test]
    /// What: Verify an unparsable timeout warns once and is still ignored.
    ///
    /// Inputs:
    /// - `ARCH_TOOLKIT_TIMEOUT=500ms`.
    ///
    /// Output:
    /// - `None` and exactly one warning naming the variable but not its value.
    ///
    /// Details:
    /// - The raw value is never logged, because a mistyped variable may hold a secret.
    fn invalid_timeout_warns_once_and_is_ignored() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_TIMEOUT", "500ms");
        let (value, warnings) = capture_warnings(env_timeout);
        assert_eq!(value, None);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        assert!(warnings[0].contains("ARCH_TOOLKIT_TIMEOUT"));
        assert!(warnings[0].contains("whole seconds (u64)"));
        assert!(!warnings[0].contains("500ms"), "value leaked: {warnings:?}");
    }

    #[test]
    /// What: Verify an unparsable boolean flag warns once and is still ignored.
    ///
    /// Inputs:
    /// - `ARCH_TOOLKIT_RETRY_ENABLED=flase` and `ARCH_TOOLKIT_VALIDATION_STRICT=maybe`.
    ///
    /// Output:
    /// - `None` and one warning per reader.
    ///
    /// Details:
    /// - Both boolean readers share one parser.
    fn invalid_retry_flag_warns() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_RETRY_ENABLED", "flase");
        env.set("ARCH_TOOLKIT_VALIDATION_STRICT", "maybe");
        let (value, warnings) = capture_warnings(env_retry_enabled);
        assert_eq!(value, None);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        assert!(warnings[0].contains("ARCH_TOOLKIT_RETRY_ENABLED"));
        let (strict, warnings) = capture_warnings(env_validation_strict);
        assert_eq!(strict, None);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
    }

    #[test]
    /// What: Verify every numeric reader warns once for an unparsable value.
    ///
    /// Inputs:
    /// - Negative or non-numeric values for each remaining numeric variable.
    ///
    /// Output:
    /// - `None` from every reader and one warning each.
    ///
    /// Details:
    /// - Covers the readers not exercised by the dedicated tests above.
    fn invalid_numeric_values_warn_once_each() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_HEALTH_CHECK_TIMEOUT", "5s");
        env.set("ARCH_TOOLKIT_MAX_RETRIES", "-1");
        env.set("ARCH_TOOLKIT_RETRY_INITIAL_DELAY_MS", "1e3");
        env.set("ARCH_TOOLKIT_RETRY_MAX_DELAY_MS", " 100");
        env.set("ARCH_TOOLKIT_CACHE_SIZE", "big");
        let (values, warnings) = capture_warnings(|| {
            (
                env_health_check_timeout(),
                env_max_retries(),
                env_retry_initial_delay_ms(),
                env_retry_max_delay_ms(),
                env_cache_size(),
            )
        });
        assert_eq!(values, (None, None, None, None, None));
        assert_eq!(warnings.len(), 5, "warnings: {warnings:?}");
    }

    #[test]
    /// What: Verify valid, unset and empty values stay silent.
    ///
    /// Inputs:
    /// - A valid timeout, an unset retry count, an empty cache size and boolean `ON`.
    ///
    /// Output:
    /// - Parsed or `None` values as before, with no warnings.
    ///
    /// Details:
    /// - An empty value is how shells unset a variable, so it is not a misconfiguration.
    fn valid_and_unset_values_do_not_warn() {
        let env = lock_env();
        env.set("ARCH_TOOLKIT_TIMEOUT", "30");
        env.set("ARCH_TOOLKIT_CACHE_SIZE", "");
        env.set("ARCH_TOOLKIT_RETRY_ENABLED", "ON");
        let (values, warnings) = capture_warnings(|| {
            (
                env_timeout(),
                env_max_retries(),
                env_cache_size(),
                env_retry_enabled(),
                env_user_agent(),
            )
        });
        assert_eq!(
            values,
            (Some(Duration::from_secs(30)), None, None, Some(true), None)
        );
        assert_eq!(warnings, Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    /// What: Verify a non-UTF-8 user agent warns once without logging the bytes.
    ///
    /// Inputs:
    /// - `ARCH_TOOLKIT_USER_AGENT` set to the single byte `0xff`.
    ///
    /// Output:
    /// - `None` and exactly one warning naming the variable.
    ///
    /// Details:
    /// - `std::env::var` reports such values as `NotUnicode`; they were silently dropped before.
    fn non_utf8_user_agent_warns() {
        use std::os::unix::ffi::OsStrExt;

        let env = lock_env();
        env.set_os(
            "ARCH_TOOLKIT_USER_AGENT",
            std::ffi::OsStr::from_bytes(b"\xff"),
        );
        let (value, warnings) = capture_warnings(env_user_agent);
        assert_eq!(value, None);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        assert!(warnings[0].contains("ARCH_TOOLKIT_USER_AGENT"));
    }
}
