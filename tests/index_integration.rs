//! Integration tests for the index module using mock pacman commands.

mod common;

#[cfg(feature = "index")]
mod tests {
    #[cfg(unix)]
    use super::common::fake_tools::{FakeReply, FakeTools};
    #[allow(deprecated)]
    use arch_toolkit::index::get_installed_packages;
    #[allow(deprecated)]
    use arch_toolkit::index::refresh_explicit_cache;
    #[allow(deprecated)]
    use arch_toolkit::index::refresh_explicit_cache_async;
    #[allow(deprecated)]
    use arch_toolkit::index::refresh_installed_cache;
    #[allow(deprecated)]
    use arch_toolkit::index::refresh_installed_cache_async;
    use arch_toolkit::index::{
        IndexError, InstalledPackagesMode, MirrorDiscoveryLimits, detect_enabled_repos_from,
        fetch_mirrors_from, generate_mirrorlist, is_explicit, is_installed,
        try_refresh_explicit_cache, try_refresh_explicit_cache_async, try_refresh_installed_cache,
        try_refresh_installed_cache_async,
    };
    use std::collections::HashSet;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// What: Fake `pacman` answering exactly one argument list.
    ///
    /// Inputs:
    /// - `args`: Space-joined arguments to answer (e.g. `-Qq`).
    /// - `stdout`: Output for that call.
    ///
    /// Output:
    /// - Fake tool directory; any other call exits 1.
    ///
    /// Details:
    /// - Callers isolate `PATH` with [`FakeTools::isolate_path`].
    #[cfg(unix)]
    fn fake_pacman(args: &str, stdout: &str) -> FakeTools {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[(args, FakeReply::ok(stdout))],
            &FakeReply::fail(1, ""),
        );
        tools
    }

    #[cfg(unix)]
    #[tokio::test]
    /// What: Verify `refresh_installed_cache` populates cache from pacman output.
    ///
    /// Inputs:
    /// - Override PATH with a fake pacman that emits installed package names.
    ///
    /// Output:
    /// - Cache lookup succeeds for the emitted names after refresh completes.
    ///
    /// Details:
    /// - Exercises the sync refresh path and verifies cache contents.
    #[allow(deprecated)]
    async fn refresh_installed_cache_populates_cache_from_pacman_output() {
        let tools = fake_pacman("-Qq", "alpha\nbeta\ngamma\n");
        let _path_guard = tools.isolate_path();

        let mut cache = HashSet::new();
        let result = refresh_installed_cache(Some(&mut cache));

        assert!(result.is_ok());
        let packages = result.expect("refresh_installed_cache should succeed");
        assert!(packages.contains("alpha"));
        assert!(packages.contains("beta"));
        assert!(packages.contains("gamma"));
        assert_eq!(cache.len(), 3);
        assert!(cache.contains("alpha"));
    }

    #[cfg(unix)]
    #[tokio::test]
    /// What: Verify `refresh_installed_cache_async` works asynchronously with mock pacman.
    ///
    /// Inputs:
    /// - Override PATH with a fake pacman and call async refresh.
    ///
    /// Output:
    /// - Cache is populated after async operation completes.
    ///
    /// Details:
    /// - Tests async version with mock pacman script.
    #[allow(deprecated)]
    async fn refresh_installed_cache_async_works_with_mock() {
        let tools = fake_pacman("-Qq", "package1\npackage2\n");
        let _path_guard = tools.isolate_path();

        let mut cache = HashSet::new();
        let result = refresh_installed_cache_async(Some(&mut cache)).await;

        assert!(result.is_ok());
        let packages = result.expect("refresh_installed_cache should succeed");
        assert!(packages.contains("package1"));
        assert!(packages.contains("package2"));
        assert_eq!(cache.len(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    /// What: Verify `refresh_explicit_cache` populates cache with explicit packages.
    ///
    /// Inputs:
    /// - Override PATH with a fake pacman that emits explicit package names.
    ///
    /// Output:
    /// - Cache contains explicit packages after refresh.
    ///
    /// Details:
    /// - Tests both `LeafOnly` and `AllExplicit` modes.
    #[allow(deprecated)]
    async fn refresh_explicit_cache_populates_cache_from_pacman_output() {
        let tools = fake_pacman("-Qeq", "vim\ngit\npython\n");
        let _path_guard = tools.isolate_path();

        let mut cache = HashSet::new();
        let result = refresh_explicit_cache(InstalledPackagesMode::AllExplicit, Some(&mut cache));

        assert!(result.is_ok());
        let packages = result.expect("refresh_installed_cache should succeed");
        assert!(packages.contains("vim"));
        assert!(packages.contains("git"));
        assert!(packages.contains("python"));
        assert_eq!(cache.len(), 3);
    }

    #[cfg(unix)]
    #[tokio::test]
    /// What: Verify `refresh_explicit_cache_async` works with mock pacman.
    ///
    /// Inputs:
    /// - Override PATH with a fake pacman and call async refresh.
    ///
    /// Output:
    /// - Cache is populated after async operation completes.
    ///
    /// Details:
    /// - Tests async version with `LeafOnly` mode.
    #[allow(deprecated)]
    async fn refresh_explicit_cache_async_works_with_mock() {
        let tools = fake_pacman("-Qetq", "leaf1\nleaf2\n");
        let _path_guard = tools.isolate_path();

        let mut cache = HashSet::new();
        let result =
            refresh_explicit_cache_async(InstalledPackagesMode::LeafOnly, Some(&mut cache)).await;

        assert!(result.is_ok());
        let packages = result.expect("refresh_installed_cache should succeed");
        assert!(packages.contains("leaf1"));
        assert!(packages.contains("leaf2"));
        assert_eq!(cache.len(), 2);
    }

    #[test]
    /// What: Verify `is_installed` works with cache.
    ///
    /// Inputs:
    /// - Cache containing package names and function call.
    ///
    /// Output:
    /// - Returns correct boolean values for cached packages.
    ///
    /// Details:
    /// - Tests cache-based lookup without requiring pacman.
    fn is_installed_works_with_cache() {
        let cache = HashSet::from(["vim".to_string(), "git".to_string()]);
        assert!(is_installed("vim", Some(&cache)));
        assert!(is_installed("git", Some(&cache)));
        assert!(!is_installed("nonexistent", Some(&cache)));
    }

    #[test]
    /// What: Verify `is_explicit` works with cache.
    ///
    /// Inputs:
    /// - Cache containing explicit package names and function call.
    ///
    /// Output:
    /// - Returns correct boolean values for cached packages.
    ///
    /// Details:
    /// - Tests cache-based lookup for both modes without requiring pacman.
    fn is_explicit_works_with_cache() {
        let cache = HashSet::from(["vim".to_string(), "git".to_string()]);
        assert!(is_explicit(
            "vim",
            InstalledPackagesMode::AllExplicit,
            Some(&cache)
        ));
        assert!(is_explicit(
            "git",
            InstalledPackagesMode::LeafOnly,
            Some(&cache)
        ));
        assert!(!is_explicit(
            "nonexistent",
            InstalledPackagesMode::AllExplicit,
            Some(&cache)
        ));
    }

    #[test]
    /// What: Verify `get_installed_packages` returns `HashSet`.
    ///
    /// Inputs:
    /// - Direct call to `get_installed_packages`.
    ///
    /// Output:
    /// - Returns Ok(HashSet<String>) (may be empty if pacman unavailable).
    ///
    /// Details:
    /// - Tests that function returns correct type and handles errors gracefully.
    #[allow(deprecated)]
    fn get_installed_packages_returns_hashset() {
        #[cfg(unix)]
        let _tools = super::common::fake_tools::ToolPathGuard::host();
        let result = get_installed_packages();
        assert!(result.is_ok());
        // Result may be empty if pacman unavailable, which is graceful degradation
    }

    /// Helper to build a sample index for persistence tests.
    fn sample_index() -> arch_toolkit::index::OfficialIndex {
        let mut index = arch_toolkit::index::OfficialIndex {
            pkgs: vec![
                arch_toolkit::index::OfficialPackage {
                    name: "ripgrep".to_string(),
                    repo: "extra".to_string(),
                    arch: "x86_64".to_string(),
                    version: "14.0.0".to_string(),
                    description: "Fast grep".to_string(),
                },
                arch_toolkit::index::OfficialPackage {
                    name: "vim".to_string(),
                    repo: "extra".to_string(),
                    arch: "x86_64".to_string(),
                    version: "9.0".to_string(),
                    description: "Text editor".to_string(),
                },
            ],
            name_to_idx: std::collections::HashMap::new(),
        };
        index.rebuild_name_index();
        index
    }

    /// Helper to create a unique temp file path for persistence tests.
    fn temp_index_path(tag: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "arch_toolkit_index_integration_{tag}_{}_{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("System time is before UNIX epoch")
                .as_nanos()
        ));
        path
    }

    #[test]
    /// What: Verify the full save → load → search workflow.
    ///
    /// Inputs:
    /// - Sample index persisted to disk, reloaded, then queried.
    ///
    /// Output:
    /// - Loaded index supports both name lookup and substring search.
    ///
    /// Details:
    /// - Exercises persistence together with the query API end to end.
    fn persist_roundtrip_supports_queries() {
        use arch_toolkit::index::{load_from_disk, save_to_disk, search_official};

        let index = sample_index();
        let path = temp_index_path("query");

        save_to_disk(&index, &path).expect("save should succeed");
        let loaded = load_from_disk(&path).expect("load should succeed");

        // Name lookup works after rebuild on load
        let found = loaded.find_package_by_name("VIM");
        assert_eq!(found.map(|p| p.name.as_str()), Some("vim"));

        // Substring search works against the loaded index
        let results = search_official(&loaded, "rip", false);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].package.name, "ripgrep");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    /// What: Verify reloading a rewritten index replaces prior data.
    ///
    /// Inputs:
    /// - Two different snapshots written to the same path sequentially.
    ///
    /// Output:
    /// - Second load reflects only the second snapshot's data.
    ///
    /// Details:
    /// - Mirrors Pacsea's reload-replaces-index behavior without global state.
    fn persist_reload_replaces_previous_data() {
        use arch_toolkit::index::{OfficialIndex, OfficialPackage, load_from_disk, save_to_disk};

        let path = temp_index_path("reload");

        let first = sample_index();
        save_to_disk(&first, &path).expect("first save should succeed");

        let mut second = OfficialIndex {
            pkgs: vec![OfficialPackage {
                name: "bat".to_string(),
                repo: "extra".to_string(),
                arch: "x86_64".to_string(),
                version: "0.24".to_string(),
                description: "Cat clone".to_string(),
            }],
            name_to_idx: std::collections::HashMap::new(),
        };
        second.rebuild_name_index();
        save_to_disk(&second, &path).expect("second save should succeed");

        let loaded = load_from_disk(&path).expect("load should succeed");
        assert_eq!(loaded.pkgs.len(), 1);
        assert!(loaded.find_package_by_name("bat").is_some());
        assert!(loaded.find_package_by_name("ripgrep").is_none());

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    /// What: Verify the async persistence variants in an integration context.
    ///
    /// Inputs:
    /// - Sample index saved and loaded via `save_to_disk_async`/`load_from_disk_async`.
    ///
    /// Output:
    /// - Loaded index matches the saved data.
    ///
    /// Details:
    /// - Confirms the `spawn_blocking` wrappers work under a tokio runtime.
    async fn persist_async_roundtrip() {
        use arch_toolkit::index::{load_from_disk_async, save_to_disk_async};

        let index = sample_index();
        let path = temp_index_path("async");

        save_to_disk_async(index.clone(), path.clone())
            .await
            .expect("async save should succeed");
        let loaded = load_from_disk_async(path.clone())
            .await
            .expect("async load should succeed");

        assert_eq!(loaded.pkgs, index.pkgs);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    /// What: Verify loading a missing index file surfaces an `Io` error.
    ///
    /// Inputs:
    /// - Non-existent file path.
    ///
    /// Output:
    /// - `Err(ArchToolkitError::Io)` allowing callers to fall back to fetching.
    ///
    /// Details:
    /// - The load-or-fetch pattern from the module docs relies on this behavior.
    fn persist_load_missing_file_errors() {
        use arch_toolkit::error::ArchToolkitError;
        use arch_toolkit::index::load_from_disk;

        let path = temp_index_path("missing");
        let result = load_from_disk(&path);
        assert!(matches!(result, Err(ArchToolkitError::Io { .. })));
    }

    #[tokio::test]
    /// What: Verify caller-client mirror discovery and generation use bounded fixture data.
    ///
    /// Inputs:
    /// - Wiremock mirror-status JSON with valid, inactive, HTTP-only, and
    ///   malformed rows plus explicit response/result limits.
    ///
    /// Output:
    /// - Sorted discovery metadata and a mirrorlist containing only the active
    ///   HTTPS server line.
    ///
    /// Details:
    /// - Exercises no external mirror endpoint, shell command, or system file.
    async fn mirror_discovery_and_generation_use_wiremock_fixture() {
        let server = MockServer::start().await;
        let body = r#"{"urls":[
            {"url":"https://z.example/","active":true,"protocols":["https"]},
            {"url":"https://a.example/","active":false,"protocols":["https"]},
            {"url":"http://insecure.example/","active":true,"protocols":["http"]},
            {"active":true,"protocols":["https"]}
        ]}"#;
        Mock::given(method("GET"))
            .and(path("/mirrors.json"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        let mirrors = fetch_mirrors_from(
            &client,
            &format!("{}/mirrors.json", server.uri()),
            MirrorDiscoveryLimits {
                max_response_bytes: 8 * 1024,
                max_mirrors: 8,
            },
        )
        .await
        .expect("discover fixture mirrors");
        let mirrorlist = generate_mirrorlist(&mirrors, 4).expect("generate mirrorlist");

        assert_eq!(mirrors[0].url, "http://insecure.example");
        assert!(mirrorlist.contains("Server = https://z.example/$repo/os/$arch"));
        assert!(!mirrorlist.contains("a.example"));
        assert!(!mirrorlist.contains("insecure.example"));
    }

    #[tokio::test]
    /// What: Verify mirror discovery rejects a response above its explicit bound.
    ///
    /// Inputs:
    /// - Wiremock JSON response and a deliberately smaller byte limit.
    ///
    /// Output:
    /// - An explicit error before mirror JSON parsing completes.
    ///
    /// Details:
    /// - Guards caller-selected endpoints against unbounded response bodies.
    async fn mirror_discovery_rejects_oversized_response() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/large.json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(1025)))
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        let result = fetch_mirrors_from(
            &client,
            &format!("{}/large.json", server.uri()),
            MirrorDiscoveryLimits {
                max_response_bytes: 1024,
                max_mirrors: 4,
            },
        )
        .await;
        assert!(result.is_err());
    }

    #[test]
    /// What: Verify included pacman.conf fixtures retain derivative repositories.
    ///
    /// Inputs:
    /// - Temporary root `pacman.conf` with a sorted include glob and fixture
    ///   fragments for standard, derivative, duplicate, and ignored sections.
    ///
    /// Output:
    /// - Repository names in declaration/include order without duplicates and
    ///   with EndeavourOS/Chaotic-AUR sections preserved.
    ///
    /// Details:
    /// - Uses only local fixture files and exercises the documented one-level
    ///   include behavior deterministically.
    fn included_pacman_conf_fixture_preserves_derivative_repositories() {
        let root = tempfile::tempdir().expect("temporary pacman config root");
        let includes = root.path().join("pacman.d");
        std::fs::create_dir_all(&includes).expect("create include directory");
        std::fs::write(
            root.path().join("pacman.conf"),
            format!(
                "[options]\nInclude = {}/*.conf\n[core]\n[extra]\n",
                includes.display()
            ),
        )
        .expect("write root config");
        std::fs::write(
            includes.join("10-derivative.conf"),
            "# derivative repos\n[endeavouros]\n[chaotic-aur]\n[extra]\n",
        )
        .expect("write derivative fixture");
        std::fs::write(
            includes.join("20-standard.conf"),
            "[multilib]\n[options]\nIgnorePkg = linux\n",
        )
        .expect("write standard fixture");

        let repos = detect_enabled_repos_from(&root.path().join("pacman.conf"));
        assert_eq!(
            repos,
            ["endeavouros", "chaotic-aur", "extra", "multilib", "core"]
        );
    }

    #[cfg(unix)]
    /// What: Fake `pacman` answering `-Sl core` and `-Sl extra`, failing anything else.
    ///
    /// Inputs:
    /// - `fallback_stderr`: stderr of the failing fallback reply.
    ///
    /// Output:
    /// - Fake tool directory.
    ///
    /// Details:
    /// - One package per repository, the extra one marked installed.
    fn fake_sl_pacman(fallback_stderr: &str) -> FakeTools {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[
                ("-Sl core", FakeReply::ok("core glibc 2.40-1\n")),
                ("-Sl extra", FakeReply::ok("extra vim 9.1-1 [installed]\n")),
            ],
            &FakeReply::fail(1, fallback_stderr),
        );
        tools
    }

    #[cfg(unix)]
    /// What: Versions of an index, keyed by package name, for order-independent checks.
    ///
    /// Inputs:
    /// - `index`: Fetched index.
    ///
    /// Output:
    /// - `(name, version)` pairs sorted by name.
    ///
    /// Details:
    /// - None.
    fn name_versions(index: &arch_toolkit::index::OfficialIndex) -> Vec<(String, String)> {
        let mut pairs: Vec<(String, String)> = index
            .pkgs
            .iter()
            .map(|p| (p.name.clone(), p.version.clone()))
            .collect();
        pairs.sort();
        pairs
    }

    #[cfg(unix)]
    /// What: Expected `(name, version)` pairs for [`fake_sl_pacman`].
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - glibc 2.40-1 and vim 9.1-1, sorted by name.
    ///
    /// Details:
    /// - Values come from the documented `repo name version [installed]` line format.
    fn expected_sl_pairs() -> Vec<(String, String)> {
        vec![
            ("glibc".to_string(), "2.40-1".to_string()),
            ("vim".to_string(), "9.1-1".to_string()),
        ]
    }

    #[cfg(unix)]
    #[test]
    /// What: Verify `fetch_official_index_for_repos` reads `pacman -Sl` output.
    ///
    /// Inputs:
    /// - Fake pacman answering `-Sl core` and `-Sl extra` (with `[installed]`).
    ///
    /// Output:
    /// - Two packages with versions `2.40-1` and `9.1-1`.
    ///
    /// Details:
    /// - Public path Pacsea calls; host pacman is invisible under the isolated `PATH`.
    #[allow(deprecated)]
    fn fetch_official_index_for_repos_reads_sl_with_fake_pacman() {
        let tools = fake_sl_pacman("error: unexpected call\n");
        let _path_guard = tools.isolate_path();

        let index = arch_toolkit::index::fetch_official_index_for_repos(&["core", "extra"])
            .expect("fake pacman fetch");

        assert_eq!(name_versions(&index), expected_sl_pairs());
    }

    #[cfg(unix)]
    #[test]
    /// What: Verify an unknown repository fails `fetch_official_index_for_repos`.
    ///
    /// Inputs:
    /// - Fake pacman knowing `core` and `extra`; request adds `notyetapplied`.
    ///
    /// Output:
    /// - `Err` naming `notyetapplied`, after calls for core, extra, then notyetapplied.
    ///
    /// Details:
    /// - Pins the current documented all-or-nothing behavior only.
    #[allow(deprecated)]
    fn fetch_official_index_for_repos_fails_on_unknown_repo() {
        let tools = fake_sl_pacman("error: repository \"notyetapplied\" was not found.\n");
        let _path_guard = tools.isolate_path();

        let result = arch_toolkit::index::fetch_official_index_for_repos(&[
            "core",
            "extra",
            "notyetapplied",
        ]);

        let err = result.expect_err("unknown repository must fail the fetch");
        assert!(err.to_string().contains("notyetapplied"), "{err}");
        let calls: Vec<Vec<String>> = tools
            .invocations("pacman")
            .into_iter()
            .map(|args| args.into_iter().filter(|a| a != "--").collect())
            .collect();
        assert_eq!(
            calls,
            [
                vec!["-Sl".to_string(), "core".to_string()],
                vec!["-Sl".to_string(), "extra".to_string()],
                vec!["-Sl".to_string(), "notyetapplied".to_string()],
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    /// What: Verify `fetch_official_index_for_repos_async` reads `pacman -Sl` output.
    ///
    /// Inputs:
    /// - Same fake pacman as the sync test.
    ///
    /// Output:
    /// - Two packages with versions `2.40-1` and `9.1-1`.
    ///
    /// Details:
    /// - The guard is held across `.await` so no other test changes `PATH` meanwhile.
    #[allow(deprecated)]
    async fn fetch_official_index_for_repos_async_reads_sl_with_fake_pacman() {
        let tools = fake_sl_pacman("error: unexpected call\n");
        let _path_guard = tools.isolate_path();

        let index = arch_toolkit::index::fetch_official_index_for_repos_async(vec![
            "core".into(),
            "extra".into(),
        ])
        .await
        .expect("fake pacman fetch");

        assert_eq!(name_versions(&index), expected_sl_pairs());
    }

    /// No recorded invocations.
    #[cfg(unix)]
    const NO_CALLS: [Vec<String>; 0] = [];

    /// What: Fake `pacman` that parses options before `--` like the real tool.
    ///
    /// Inputs:
    /// - `replies`: Canned replies (matched with standalone `--` removed).
    ///
    /// Output:
    /// - Fake tool directory; unknown operands exit 1 with "not found".
    ///
    /// Details:
    /// - `-h`/`--help` before `--` prints usage and exits 0 (host evidence, wave-1 plan 6.2).
    #[cfg(unix)]
    fn getopt_pacman(replies: &[(&str, FakeReply)]) -> FakeTools {
        let tools = FakeTools::new();
        tools.canned_getopt(
            "pacman",
            replies,
            &FakeReply::fail(1, "error: package 'X' was not found\n"),
        );
        tools
    }

    /// What: Owned argv lists for comparison with [`FakeTools::invocations`].
    ///
    /// Inputs:
    /// - `calls`: Expected argument lists.
    ///
    /// Output:
    /// - Same lists as `Vec<Vec<String>>`.
    ///
    /// Details:
    /// - None.
    #[cfg(unix)]
    fn argv(calls: &[&[&str]]) -> Vec<Vec<String>> {
        calls
            .iter()
            .map(|call| call.iter().map(ToString::to_string).collect())
            .collect()
    }

    #[cfg(unix)]
    #[test]
    /// What: SON-08 reproduction: an option-like name is not installed and spawns nothing.
    ///
    /// Inputs:
    /// - `is_installed("--help", None)` with a getopt-emulating fake pacman.
    ///
    /// Output:
    /// - `false`; no pacman call.
    ///
    /// Details:
    /// - 0.3.0 ran `pacman -Q --help`, which prints usage and exits 0, so it answered `true`.
    fn son08_is_installed_option_like_name_is_false_without_subprocess() {
        let tools = getopt_pacman(&[]);
        let _path_guard = tools.isolate_path();

        assert!(!is_installed("--help", None));
        assert_eq!(tools.invocations("pacman"), NO_CALLS);
    }

    #[cfg(unix)]
    #[test]
    /// What: `is_installed` passes `--` before the package name.
    ///
    /// Inputs:
    /// - Fake pacman knowing `foo`.
    ///
    /// Output:
    /// - `true`; argv `["-Q", "--", "foo"]`.
    ///
    /// Details:
    /// - None.
    fn son08_is_installed_passes_end_of_options() {
        let tools = getopt_pacman(&[("-Q foo", FakeReply::ok("foo 1.0-1\n"))]);
        let _path_guard = tools.isolate_path();

        assert!(is_installed("foo", None));
        assert_eq!(tools.invocations("pacman"), argv(&[&["-Q", "--", "foo"]]));
    }

    #[cfg(unix)]
    #[test]
    /// What: `is_explicit` passes `--` in both modes and skips option-like names.
    ///
    /// Inputs:
    /// - Fake pacman knowing `foo` for `-Qet` and `-Qe`; then `is_explicit("-h", ..)`.
    ///
    /// Output:
    /// - `true` with argv `-Qet -- foo` / `-Qe -- foo`; `false` and no call for `-h`.
    ///
    /// Details:
    /// - 0.3.0 ran `pacman -Qe -h` (usage, exit 0) and answered `true`.
    fn son08_is_explicit_passes_end_of_options() {
        let tools = getopt_pacman(&[
            ("-Qet foo", FakeReply::ok("foo 1.0-1\n")),
            ("-Qe foo", FakeReply::ok("foo 1.0-1\n")),
        ]);
        let _path_guard = tools.isolate_path();

        assert!(is_explicit("foo", InstalledPackagesMode::LeafOnly, None));
        assert!(is_explicit("foo", InstalledPackagesMode::AllExplicit, None));
        assert!(!is_explicit("-h", InstalledPackagesMode::AllExplicit, None));
        assert_eq!(
            tools.invocations("pacman"),
            argv(&[&["-Qet", "--", "foo"], &["-Qe", "--", "foo"]])
        );
    }

    #[cfg(unix)]
    #[test]
    /// What: SON-08 reproduction: an option-like repository name fails the index fetch.
    ///
    /// Inputs:
    /// - `fetch_official_index_for_repos(&["--help"])` with a getopt-emulating fake.
    ///
    /// Output:
    /// - `Err` naming `--help`; no pacman call.
    ///
    /// Details:
    /// - 0.3.0 ran `pacman -Sl --help` (usage, exit 0) and returned an empty index.
    #[allow(deprecated)]
    fn son08_fetch_repos_option_like_repo_is_err() {
        let tools = getopt_pacman(&[]);
        let _path_guard = tools.isolate_path();

        let err = arch_toolkit::index::fetch_official_index_for_repos(&["--help"])
            .expect_err("option-like repository must fail");
        assert!(err.to_string().contains("--help"), "{err}");
        assert_eq!(tools.invocations("pacman"), NO_CALLS);
    }

    #[cfg(unix)]
    #[test]
    /// What: Regression: `pacman -Sl -- core` output still builds the index.
    ///
    /// Inputs:
    /// - Fake pacman printing `core acl 2.4.0-1 [installed]` for `-Sl core`.
    ///
    /// Output:
    /// - Index with `acl` in `core`; argv `["-Sl", "--", "core"]`.
    ///
    /// Details:
    /// - Output parsing is unchanged by the added `--`.
    #[allow(deprecated)]
    fn son08_fetch_repos_passes_end_of_options() {
        let tools = getopt_pacman(&[("-Sl core", FakeReply::ok("core acl 2.4.0-1 [installed]\n"))]);
        let _path_guard = tools.isolate_path();

        let index = arch_toolkit::index::fetch_official_index_for_repos(&["core"])
            .expect("fake pacman fetch");
        assert_eq!(index.pkgs.len(), 1);
        assert_eq!(index.pkgs[0].name, "acl");
        assert_eq!(index.pkgs[0].repo, "core");
        assert_eq!(tools.invocations("pacman"), argv(&[&["-Sl", "--", "core"]]));
    }

    #[tokio::test]
    /// What: SON-01 reproduction: hostile discovery rows never reach discovery results.
    ///
    /// Inputs:
    /// - Loopback wiremock status JSON with seven hostile URLs (`\n`, `\t`, `\r`, `?q`,
    ///   `#frag`, `user:pw@`, space) and one valid row.
    ///
    /// Output:
    /// - Only the valid row is returned; the mirrorlist has exactly one `Server` line.
    ///
    /// Details:
    /// - 0.3.0 accepted every hostile row, so a newline injected `Server`/`SigLevel` lines.
    async fn son01_discovery_rejects_hostile_mirror_urls() {
        let server = MockServer::start().await;
        let body = r#"{"urls":[
            {"url":"https://good.example/x\nServer = https://evil.example/$repo/os/$arch\n#","active":true,"protocols":["https"]},
            {"url":"https://tab.example/a\tb/","active":true,"protocols":["https"]},
            {"url":"https://cr.example/a\rSigLevel = Never","active":true,"protocols":["https"]},
            {"url":"https://q.example/?q","active":true,"protocols":["https"]},
            {"url":"https://frag.example/#frag","active":true,"protocols":["https"]},
            {"url":"https://user:pw@cred.example/","active":true,"protocols":["https"]},
            {"url":"https://sp.example/a b","active":true,"protocols":["https"]},
            {"url":"https://valid.example/arch/","active":true,"protocols":["https"]}
        ]}"#;
        Mock::given(method("GET"))
            .and(path("/status"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build client");

        let mirrors = fetch_mirrors_from(
            &client,
            &format!("{}/status", server.uri()),
            MirrorDiscoveryLimits::default(),
        )
        .await
        .expect("discover fixture mirrors");

        let urls: Vec<&str> = mirrors.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(urls, ["https://valid.example/arch"]);
        let out = generate_mirrorlist(&mirrors, 16).expect("generate mirrorlist");
        assert_eq!(
            out.lines()
                .filter(|l| !l.starts_with('#'))
                .collect::<Vec<_>>(),
            ["Server = https://valid.example/arch/$repo/os/$arch"]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    /// What: `fetch_official_index_with_async` reports an unknown repository and keeps the rest.
    ///
    /// Inputs:
    /// - Fake pacman knowing `core` and `extra`; request adds `notyetapplied`.
    ///
    /// Output:
    /// - `Ok` with both packages, `fetched_repos == ["core", "extra"]` and one
    ///   `UnknownRepository` failure.
    ///
    /// Details:
    /// - Public async path; the guard is held across `.await`.
    async fn fetch_official_index_with_async_reports_unknown_repo() {
        use arch_toolkit::index::{
            IndexFetchOptions, RepoFailureKind, fetch_official_index_with_async,
        };
        let tools = fake_sl_pacman("error: repository \"notyetapplied\" was not found.\n");
        let _path_guard = tools.isolate_path();

        let report = fetch_official_index_with_async(
            vec!["core".into(), "extra".into(), "notyetapplied".into()],
            IndexFetchOptions::new(),
        )
        .await
        .expect("lenient fetch");

        assert_eq!(name_versions(&report.index), expected_sl_pairs());
        assert_eq!(report.fetched_repos, ["core", "extra"]);
        assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
        assert_eq!(report.failures[0].repo, "notyetapplied");
        assert_eq!(report.failures[0].kind, RepoFailureKind::UnknownRepository);
        assert_eq!(report.failures[0].status, Some(1));
        assert!(!report.is_complete());
    }

    #[cfg(unix)]
    #[test]
    /// What: The new fetch API is reachable through the prelude.
    ///
    /// Inputs:
    /// - `use arch_toolkit::prelude::*`; fake pacman answering `-Sl core`.
    ///
    /// Output:
    /// - `Ok` report with one package; `IndexError` converts with `?`.
    ///
    /// Details:
    /// - Re-export check for `IndexFetchOptions`, `IndexFetchReport`, `IndexError` and
    ///   `fetch_official_index_with`.
    fn fetch_official_index_with_via_prelude_compiles() {
        use arch_toolkit::prelude::*;

        /// What: Fetch through the prelude names and convert the error with `?`.
        ///
        /// Inputs: none.
        ///
        /// Output: the report.
        ///
        /// Details: exercises `From<IndexError> for ArchToolkitError`.
        fn fetch() -> Result<IndexFetchReport> {
            let report = fetch_official_index_with(&["core"], &IndexFetchOptions::new())?;
            Ok(report)
        }

        let tools = fake_sl_pacman("error: unexpected call\n");
        let _path_guard = tools.isolate_path();
        let report = fetch().expect("prelude fetch");
        assert_eq!(report.index.pkgs.len(), 1);
        let error: IndexError =
            fetch_official_index_with(&[] as &[&str], &IndexFetchOptions::new())
                .expect_err("empty list");
        assert!(matches!(error, IndexError::NoRepositories), "{error:?}");
    }

    #[test]
    /// What: Downstream code can build the report types through their constructors.
    ///
    /// Inputs:
    /// - `RepoFetchFailure::new` with untrimmed stderr and `IndexFetchReport::new`.
    ///
    /// Output:
    /// - Trimmed stderr, the given lists unchanged, `is_complete() == false`.
    ///
    /// Details:
    /// - The types are `#[non_exhaustive]`, so `new` is the only external construction path.
    fn index_report_types_constructible_downstream() {
        use arch_toolkit::{
            IndexFetchReport, OfficialIndex, OfficialPackage, RepoFailureKind, RepoFetchFailure,
        };
        let failure = RepoFetchFailure::new(
            "multilib".to_string(),
            RepoFailureKind::UnknownRepository,
            Some(1),
            "  error: repository \"multilib\" was not found.\n".to_string(),
        );
        assert_eq!(
            failure.stderr,
            "error: repository \"multilib\" was not found."
        );
        let index = OfficialIndex::from_packages(vec![OfficialPackage {
            name: "glibc".to_string(),
            repo: "core".to_string(),
            arch: String::new(),
            version: "2.40-1".to_string(),
            description: String::new(),
        }]);
        let report = IndexFetchReport::new(index, vec!["core".to_string()], vec![failure.clone()]);
        assert_eq!(report.fetched_repos, ["core"]);
        assert_eq!(report.failures, [failure]);
        assert!(!report.is_complete());
        assert_eq!(report.into_index().pkgs.len(), 1);
    }

    /// What: Fake `pacman` failing every call like a broken local database.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Fake tool directory; every call exits 1 with `error: failed to init database`.
    ///
    /// Details:
    /// - Used by the `try_refresh_*` failure tests.
    #[cfg(unix)]
    fn failing_pacman() -> FakeTools {
        let tools = FakeTools::new();
        tools.canned(
            "pacman",
            &[],
            &FakeReply::fail(1, "error: failed to init database\n"),
        );
        tools
    }

    /// What: A cache holding only `vim`.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - `{"vim"}`.
    ///
    /// Details:
    /// - Test helper.
    #[cfg(unix)]
    fn vim_cache() -> HashSet<String> {
        HashSet::from(["vim".to_string()])
    }

    #[cfg(unix)]
    #[test]
    #[allow(deprecated)]
    /// What: SON-09: `try_refresh_installed_cache` returns `Err` and keeps the cache on failure.
    ///
    /// Inputs:
    /// - Fake pacman failing `-Qq` with exit 1; cache `{"vim"}`.
    ///
    /// Output:
    /// - `Err(ToolFailed { status: Some(1), stderr })` with `failed to init`; cache unchanged.
    ///
    /// Details:
    /// - Legacy pin: `refresh_installed_cache` returns `Ok(empty)` and clears the cache.
    fn try_refresh_installed_cache_keeps_cache_on_failure() {
        let tools = failing_pacman();
        let _path_guard = tools.isolate_path();

        let mut cache = vim_cache();
        let result = try_refresh_installed_cache(Some(&mut cache));

        let Err(IndexError::ToolFailed {
            command,
            status,
            stderr,
            ..
        }) = result
        else {
            panic!("expected ToolFailed, got {result:?}");
        };
        assert_eq!(command, "pacman -Qq");
        assert_eq!(status, Some(1));
        assert!(stderr.contains("failed to init"), "{stderr}");
        assert_eq!(cache, vim_cache());

        let legacy = refresh_installed_cache(Some(&mut cache)).expect("legacy never errs");
        assert_eq!(legacy, HashSet::new());
        assert_eq!(cache, HashSet::new());
    }

    #[cfg(unix)]
    #[tokio::test]
    /// What: SON-09: the async twin keeps the cache on failure.
    ///
    /// Inputs:
    /// - Fake pacman failing `-Qq`; cache `{"vim"}`.
    ///
    /// Output:
    /// - `Err(ToolFailed)`; cache unchanged.
    ///
    /// Details:
    /// - The guard is held across `.await`.
    async fn try_refresh_installed_cache_async_keeps_cache_on_failure() {
        let tools = failing_pacman();
        let _path_guard = tools.isolate_path();

        let mut cache = vim_cache();
        let result = try_refresh_installed_cache_async(Some(&mut cache)).await;

        assert!(
            matches!(
                result,
                Err(IndexError::ToolFailed {
                    status: Some(1),
                    ..
                })
            ),
            "{result:?}"
        );
        assert_eq!(cache, vim_cache());
    }

    #[cfg(unix)]
    #[test]
    /// What: Without pacman, `try_refresh_installed_cache` reports `ToolMissing`.
    ///
    /// Inputs:
    /// - Isolated empty `PATH`; cache `{"vim"}`.
    ///
    /// Output:
    /// - `Err(ToolMissing { tool: "pacman" })`; cache unchanged.
    ///
    /// Details:
    /// - Graceful degradation with an actionable error.
    fn try_refresh_installed_cache_without_pacman() {
        let tools = FakeTools::new();
        let _path_guard = tools.isolate_path();

        let mut cache = vim_cache();
        let result = try_refresh_installed_cache(Some(&mut cache));

        assert!(
            matches!(&result, Err(IndexError::ToolMissing { tool, .. }) if tool == "pacman"),
            "{result:?}"
        );
        assert_eq!(cache, vim_cache());
    }

    #[cfg(unix)]
    #[test]
    /// What: On success `try_refresh_installed_cache` replaces the cache with the result.
    ///
    /// Inputs:
    /// - Fake `-Qq` printing `alpha` and `beta`; cache `{"vim"}`.
    ///
    /// Output:
    /// - Result and cache both equal `{"alpha", "beta"}`.
    ///
    /// Details:
    /// - Replacement, not merge.
    fn try_refresh_installed_cache_replaces_cache_on_success() {
        let tools = fake_pacman("-Qq", "alpha\nbeta\n");
        let _path_guard = tools.isolate_path();

        let mut cache = vim_cache();
        let packages = try_refresh_installed_cache(Some(&mut cache)).expect("fake pacman");

        let expected = HashSet::from(["alpha".to_string(), "beta".to_string()]);
        assert_eq!(packages, expected);
        assert_eq!(cache, expected);
    }

    #[cfg(unix)]
    #[tokio::test]
    /// What: `try_refresh_explicit_cache` uses the right query per mode and keeps the cache on failure.
    ///
    /// Inputs:
    /// - Fake `-Qetq` → `leaf`, `-Qeq` → `leaf other`; then a failing pacman.
    ///
    /// Output:
    /// - Each mode returns its set; failures (sync and async) leave the cache untouched.
    ///
    /// Details:
    /// - Failure command text names the mode's arguments.
    async fn try_refresh_explicit_cache_modes() {
        {
            let tools = FakeTools::new();
            tools.canned(
                "pacman",
                &[
                    ("-Qetq", FakeReply::ok("leaf\n")),
                    ("-Qeq", FakeReply::ok("leaf\nother\n")),
                ],
                &FakeReply::fail(1, "error: unexpected call\n"),
            );
            let _path_guard = tools.isolate_path();

            let leaf = try_refresh_explicit_cache(InstalledPackagesMode::LeafOnly, None)
                .expect("leaf mode");
            assert_eq!(leaf, HashSet::from(["leaf".to_string()]));
            let mut cache = HashSet::new();
            let all = try_refresh_explicit_cache_async(
                InstalledPackagesMode::AllExplicit,
                Some(&mut cache),
            )
            .await
            .expect("all mode");
            let expected = HashSet::from(["leaf".to_string(), "other".to_string()]);
            assert_eq!(all, expected);
            assert_eq!(cache, expected);
        }

        let tools = failing_pacman();
        let _path_guard = tools.isolate_path();
        let mut cache = vim_cache();
        let result = try_refresh_explicit_cache(InstalledPackagesMode::LeafOnly, Some(&mut cache));
        assert!(
            matches!(&result, Err(IndexError::ToolFailed { command, .. }) if command == "pacman -Qetq"),
            "{result:?}"
        );
        assert_eq!(cache, vim_cache());
        let result =
            try_refresh_explicit_cache_async(InstalledPackagesMode::AllExplicit, Some(&mut cache))
                .await;
        assert!(
            matches!(&result, Err(IndexError::ToolFailed { command, .. }) if command == "pacman -Qeq"),
            "{result:?}"
        );
        assert_eq!(cache, vim_cache());
    }
}
