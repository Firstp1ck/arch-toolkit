//! Manual check that the four cached AUR operations still understand the live AUR.
//!
//! The cache itself is tested offline: lookups through the client in `src/client.rs`, expiry and
//! size limits in `src/cache/memory.rs`.

use arch_toolkit::ArchClient;
use arch_toolkit::error::Result;

/// What: Search, info, comments and PKGBUILD of a well-known package can be read.
///
/// Inputs:
/// - The live AUR page and RPC data of `yay`.
///
/// Output:
/// - Each operation returns data that belongs to the package.
///
/// Details:
/// - Sends one request per operation; run it by hand with `--ignored`.
#[tokio::test]
#[ignore = "Requires network access"]
async fn live_aur_operations_return_the_package() -> Result<()> {
    let client = ArchClient::builder().build()?;
    let aur = client.aur();
    assert!(aur.search("yay").await?.iter().any(|p| p.name == "yay"));
    assert_eq!(aur.info(&["yay"]).await?[0].name, "yay");
    assert!(!aur.comments("yay").await?.is_empty());
    assert!(aur.pkgbuild("yay").await?.contains("pkgname=yay"));
    Ok(())
}
