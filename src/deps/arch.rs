//! Host architecture name in pacman's vocabulary.

/// What: The pacman architecture name of the build host.
///
/// Inputs:
/// - None; the value is fixed when this crate is compiled.
///
/// Output:
/// - A pacman `CARCH`-style name such as `"x86_64"` or `"aarch64"`.
///
/// Details:
/// - Maps Rust's `std::env::consts::ARCH`: `"x86"` becomes `"i686"`, `"arm"` becomes
///   `"armv7h"`, `"loongarch64"` becomes `"loong64"`; everything else (`"x86_64"`,
///   `"aarch64"`, `"riscv64"`, `"powerpc64le"`, …) is returned unchanged.
/// - It is a best-effort default for selecting `<field>_<arch>` dependency arrays. Callers that
///   read `pacman-conf Architecture` should pass that value to the `_for` parsers instead.
/// - Added in 0.4.0.
///
/// # Example
///
/// ```
/// let arch = arch_toolkit::deps::host_architecture();
/// assert!(!arch.is_empty());
/// ```
#[must_use]
pub const fn host_architecture() -> &'static str {
    match std::env::consts::ARCH.as_bytes() {
        b"x86" => "i686",
        b"arm" => "armv7h",
        b"loongarch64" => "loong64",
        _ => std::env::consts::ARCH,
    }
}

#[cfg(test)]
mod tests {
    use super::host_architecture;

    /// What: The host architecture uses pacman's names.
    ///
    /// Inputs:
    /// - The compile-time target architecture.
    ///
    /// Output:
    /// - `"x86_64"` on an `x86_64` host; on every host a non-empty name without `-`.
    ///
    /// Details:
    /// - pacman architecture names never contain `-`, which would break `<field>_<arch>` keys.
    #[test]
    fn host_architecture_maps_rust_arch() {
        #[cfg(target_arch = "x86_64")]
        assert_eq!(host_architecture(), "x86_64");
        let arch = host_architecture();
        assert!(!arch.is_empty(), "architecture name must not be empty");
        assert!(!arch.contains('-'), "unexpected '-' in {arch}");
    }
}
