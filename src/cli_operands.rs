//! Shared guard for operands passed to `pacman`, `paru` and `yay`.
//!
//! These tools parse their arguments getopt-style: an operand such as `--help`
//! placed after a flag is read as an option, so `pacman -Q --help` prints usage
//! and exits 0. Every operand-taking call site therefore passes
//! [`END_OF_OPTIONS`] before its operands. No valid package or repository name
//! starts with `-` (makepkg rejects such names), so call sites also skip the
//! subprocess for such operands with [`is_option_like`] and take the branch they
//! already take when the tool reports "not found". The early return is defense in
//! depth for helper versions that mishandle `--`.

/// Argument that ends option parsing for pacman, paru and yay.
pub const END_OF_OPTIONS: &str = "--";

/// What: Tell whether an operand would be parsed as an option.
///
/// Inputs:
/// - `operand`: Package or repository name about to be passed to pacman, paru or yay.
///
/// Output:
/// - `true` when the operand starts with `-`.
///
/// Details:
/// - Callers treat such operands as "not found" and spawn nothing; this is not general
///   name validation (uppercase local package names stay valid).
pub fn is_option_like(operand: &str) -> bool {
    operand.starts_with('-')
}

#[cfg(test)]
mod tests {
    use super::{END_OF_OPTIONS, is_option_like};

    /// What: Option-shaped operands are detected, ordinary names are not.
    ///
    /// Inputs:
    /// - Short and long options, a lone dash, empty and ordinary names.
    ///
    /// Output:
    /// - `true` only for operands starting with `-`.
    ///
    /// Details:
    /// - New-helper unit test.
    #[test]
    fn detects_option_like_operands() {
        for operand in ["-x", "--help", "-", END_OF_OPTIONS] {
            assert!(is_option_like(operand), "{operand:?} should be option-like");
        }
        for operand in ["foo", "", "Foo-Bar", "a-", "lib32-glibc"] {
            assert!(
                !is_option_like(operand),
                "{operand:?} should not be option-like"
            );
        }
    }
}
