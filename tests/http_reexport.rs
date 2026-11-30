//! Compile checks for the `arch_toolkit::http::reqwest` re-export.
//!
//! A root-level `pub use reqwest` would make `use arch_toolkit::*; use reqwest::Client;`
//! ambiguous (E0659) for callers whose own `reqwest` is a different crate
//! version. The re-export therefore lives under the `http` module, and this file
//! pins that the root glob plus a caller's own `reqwest` import still compiles.

#![cfg(any(feature = "aur", feature = "news"))]

#[allow(unused_imports)]
use arch_toolkit::*;
use reqwest::Client;

#[test]
/// What: Verify a root glob import does not shadow or collide with the caller's `reqwest`.
///
/// Inputs:
/// - `use arch_toolkit::*;` together with `use reqwest::Client;`.
///
/// Output:
/// - The file compiles and the client type comes from the caller's `reqwest` path.
///
/// Details:
/// - Compilation is the assertion; the runtime check only uses the imported type.
fn root_glob_and_caller_reqwest_coexist() {
    let client: Client = Client::new();
    let _ = &client;
}

#[test]
/// What: Verify the module re-export names the same `reqwest` crate arch-toolkit is built with.
///
/// Inputs:
/// - A client created through `arch_toolkit::http::reqwest`.
///
/// Output:
/// - The value has the caller's `reqwest::Client` type (same crate identity in this build).
///
/// Details:
/// - Callers use this path to name the exact client type the toolkit expects.
fn module_reexport_names_toolkit_reqwest() {
    let client: Client = arch_toolkit::http::reqwest::Client::new();
    let _ = &client;
}
