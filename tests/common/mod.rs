//! Shared helpers for integration tests.

#[cfg(unix)]
#[path = "../../src/test_support.rs"]
#[allow(
    dead_code,
    reason = "shared fake-tool helper; not every test binary uses every item"
)]
pub mod fake_tools;
