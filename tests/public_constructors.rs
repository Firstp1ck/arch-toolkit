//! Downstream-style construction tests for public data types.
//!
//! Every type here is built only through public constructors and `with_*`
//! builders, never through a struct literal, so these tests keep compiling
//! after a future release marks the types `#[non_exhaustive]`. Expected values
//! mirror the struct literals Pacsea uses today.

use arch_toolkit::AurPackage;

#[test]
/// What: Build an `AurPackage` the way Pacsea's AUR adapter test row does.
///
/// Inputs:
/// - Name `paru` plus every optional field set through `with_*`.
///
/// Output:
/// - All seven public fields carry the builder values; `new` alone leaves empty defaults.
///
/// Details:
/// - Mirrors `pacsea/src/integrations/arch_toolkit/aur.rs` (test literal).
fn aur_package_builder_matches_pacsea_test_row() {
    let package = AurPackage::new("paru")
        .with_version("2.0")
        .with_description("helper")
        .with_popularity(Some(3.5))
        .with_out_of_date(Some(42))
        .with_orphaned(true)
        .with_maintainer(None);
    assert_eq!(package.name, "paru");
    assert_eq!(package.version, "2.0");
    assert_eq!(package.description, "helper");
    assert_eq!(package.popularity, Some(3.5));
    assert_eq!(package.out_of_date, Some(42));
    assert!(package.orphaned);
    assert_eq!(package.maintainer, None);

    let maintained = AurPackage::new("yay").with_maintainer(Some("jguer".to_string()));
    assert_eq!(maintained.maintainer.as_deref(), Some("jguer"));

    let bare = AurPackage::new("x");
    assert_eq!(bare.name, "x");
    assert_eq!(bare.version, "");
    assert_eq!(bare.description, "");
    assert_eq!(bare.popularity, None);
    assert_eq!(bare.out_of_date, None);
    assert!(!bare.orphaned);
    assert_eq!(bare.maintainer, None);
}

#[cfg(feature = "install")]
mod install {
    use arch_toolkit::InstallOptions;

    /// What: Pacsea's install options helper rewritten with builders.
    ///
    /// Inputs:
    /// - `reinstall`: Whether the caller asked to reinstall installed packages.
    ///
    /// Output:
    /// - Options with `needed = !reinstall` and both other flags `true`.
    ///
    /// Details:
    /// - Copy of `pacsea/src/integrations/arch_toolkit/install.rs` `install_options`;
    ///   it must stay a `const fn`, which pins the builders' const-ness.
    const fn install_options(reinstall: bool) -> InstallOptions {
        InstallOptions::new()
            .with_needed(!reinstall)
            .with_noconfirm(true)
            .with_aur_only(true)
    }

    /// Fresh install options evaluated at compile time.
    const FRESH: InstallOptions = install_options(false);

    #[test]
    /// What: Verify the Pacsea `const fn` shape builds correct options.
    ///
    /// Inputs:
    /// - `install_options(true)` and the compile-time `FRESH` constant.
    ///
    /// Output:
    /// - Reinstall clears only `needed`; a fresh install equals the default.
    ///
    /// Details:
    /// - Fails to compile if any builder loses `const`.
    fn install_options_const_fn_matches_pacsea_shape() {
        let reinstall = install_options(true);
        assert!(!reinstall.needed);
        assert!(reinstall.noconfirm);
        assert!(reinstall.aur_only);
        assert_eq!(FRESH, InstallOptions::default());
    }

    #[test]
    /// What: Verify `new` equals `Default` and each builder changes only its field.
    ///
    /// Inputs:
    /// - `InstallOptions::new()` with one builder applied at a time.
    ///
    /// Output:
    /// - Exactly one flag flips per builder.
    ///
    /// Details:
    /// - `Default` values (all `true`) come from the 0.3.0 implementation.
    fn install_options_new_equals_default() {
        let base = InstallOptions::new();
        assert_eq!(base, InstallOptions::default());
        assert!(base.needed && base.noconfirm && base.aur_only);

        let flags = |o: InstallOptions| (o.needed, o.noconfirm, o.aur_only);
        assert_eq!(flags(base.with_needed(false)), (false, true, true));
        assert_eq!(flags(base.with_noconfirm(false)), (true, false, true));
        assert_eq!(flags(base.with_aur_only(false)), (true, true, false));
    }
}

#[cfg(feature = "index")]
mod index {
    use arch_toolkit::{OfficialIndex, OfficialPackage};

    #[test]
    /// What: Build an `OfficialPackage` the way Pacsea's `toolkit_package` does.
    ///
    /// Inputs:
    /// - Name `ripgrep` with every other field set through `with_*`.
    ///
    /// Output:
    /// - All public fields carry the builder values; a bare package serializes as `{"name":"x"}`.
    ///
    /// Details:
    /// - Pins that unset fields stay empty and are skipped by serde.
    fn official_package_builder_sets_every_field() {
        let package = OfficialPackage::new("ripgrep")
            .with_repo("extra")
            .with_arch("x86_64")
            .with_version("14.1.1-1")
            .with_description("grep");
        assert_eq!(package.name, "ripgrep");
        assert_eq!(package.repo, "extra");
        assert_eq!(package.arch, "x86_64");
        assert_eq!(package.version, "14.1.1-1");
        assert_eq!(package.description, "grep");

        let bare = OfficialPackage::new("x");
        assert_eq!(bare.repo, "");
        assert_eq!(bare.arch, "");
        assert_eq!(bare.version, "");
        assert_eq!(bare.description, "");
        assert_eq!(
            serde_json::to_string(&bare).expect("serialize bare package"),
            r#"{"name":"x"}"#
        );
    }

    #[test]
    /// What: Build an `OfficialIndex` without a struct literal.
    ///
    /// Inputs:
    /// - Two builder-made packages passed to `OfficialIndex::from_packages`.
    ///
    /// Output:
    /// - Both packages are stored and a case-insensitive lookup finds the first.
    ///
    /// Details:
    /// - `from_packages` (wave 3) and `get` (wave 5) are the supported path.
    fn official_index_from_packages_only() {
        let index = OfficialIndex::from_packages(vec![
            OfficialPackage::new("a").with_repo("core"),
            OfficialPackage::new("b"),
        ]);
        assert_eq!(index.pkgs.len(), 2);
        assert_eq!(index.get("A").map(|p| p.repo.as_str()), Some("core"));
    }
}

#[cfg(feature = "news")]
mod news {
    use arch_toolkit::{AdvisorySeverity, SecurityAdvisory};

    #[test]
    /// What: Build a `SecurityAdvisory` the way Pacsea's news adapter test row does.
    ///
    /// Inputs:
    /// - Id `ASA-1` plus every other field set through `with_*`.
    ///
    /// Output:
    /// - All public fields carry the builder values; `new` alone leaves empty defaults.
    ///
    /// Details:
    /// - Mirrors `pacsea/src/integrations/arch_toolkit/news.rs` (test literal).
    fn security_advisory_builder_matches_pacsea_test_row() {
        let advisory = SecurityAdvisory::new("ASA-1")
            .with_date("2026-01-01")
            .with_title("openssl issue")
            .with_summary(None)
            .with_url(Some("https://security.archlinux.org/ASA-1".to_string()))
            .with_severity(AdvisorySeverity::High)
            .with_packages(["openssl"]);
        assert_eq!(advisory.id, "ASA-1");
        assert_eq!(advisory.date, "2026-01-01");
        assert_eq!(advisory.title, "openssl issue");
        assert_eq!(advisory.summary, None);
        assert_eq!(
            advisory.url.as_deref(),
            Some("https://security.archlinux.org/ASA-1")
        );
        assert_eq!(advisory.severity, AdvisorySeverity::High);
        assert_eq!(advisory.packages, vec!["openssl".to_string()]);

        let replaced = advisory
            .with_summary(Some("details".to_string()))
            .with_packages(vec![String::from("a"), String::from("b")]);
        assert_eq!(replaced.summary.as_deref(), Some("details"));
        assert_eq!(replaced.packages, vec!["a".to_string(), "b".to_string()]);

        let bare = SecurityAdvisory::new("x");
        assert_eq!(bare.id, "x");
        assert_eq!(bare.date, "");
        assert_eq!(bare.title, "");
        assert_eq!(bare.summary, None);
        assert_eq!(bare.url, None);
        assert_eq!(bare.severity, AdvisorySeverity::Unknown);
        assert_eq!(bare.packages, Vec::<String>::new());
    }
}
