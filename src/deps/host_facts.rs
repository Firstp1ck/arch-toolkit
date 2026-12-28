//! What the resolver needs to know about the host, collected with a fixed number of queries.
//!
//! Every value belongs to one resolver call; nothing is kept between calls.

use crate::cli_operands::is_option_like;
use crate::deps::deptest::{DepTest, run_deptest};
use crate::deps::query::{
    get_available_full_version, get_installed_full_versions, get_installed_packages,
    get_upgradable_packages, query_installed_package,
};
use crate::deps::resolve::{StatusFacts, classify_status, status_questions};
use crate::deps::source::determine_dependency_source;
use crate::deps::sync_list::{SyncList, SyncOrigin};
use crate::process::overlap;
use crate::types::dependency::{DependencySource, DependencyStatus};
use std::collections::{BTreeSet, HashMap, HashSet};

/// What: Installed packages from `pacman -Q`, or from `pacman -Qq` when that fails.
///
/// Inputs:
/// - Built by [`Installed::load`].
///
/// Output:
/// - Presence and version by exact package name.
///
/// Details:
/// - None.
enum Installed {
    /// Name to full version of every installed package.
    Versions(HashMap<String, String>),
    /// Names only; versions are queried per package.
    Names(HashSet<String>),
}

impl Installed {
    /// What: List the installed packages.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - Names with versions when `pacman -Q` answers, else what `pacman -Qq` answers.
    ///
    /// Details:
    /// - Empty when pacman is missing.
    fn load() -> Self {
        let versions = get_installed_full_versions();
        if versions.is_empty() {
            Self::Names(get_installed_packages().unwrap_or_default())
        } else {
            Self::Versions(versions)
        }
    }

    /// What: Tell whether a package of this exact name is installed.
    ///
    /// Inputs:
    /// - `name`: Package name.
    ///
    /// Output:
    /// - `true` when it is listed.
    ///
    /// Details:
    /// - Providers do not count.
    fn contains(&self, name: &str) -> bool {
        match self {
            Self::Versions(versions) => versions.contains_key(name),
            Self::Names(names) => names.contains(name),
        }
    }

    /// What: Full version of an installed package.
    ///
    /// Inputs:
    /// - `name`: Package name.
    ///
    /// Output:
    /// - `[epoch:]pkgver-pkgrel`, or `None` when no package of that exact name is installed.
    ///
    /// Details:
    /// - Spawns `pacman -Q <name>` only when the full listing was not available. That query
    ///   can answer with a provider, whose version is ignored.
    fn version(&self, name: &str) -> Option<String> {
        match self {
            Self::Versions(versions) => versions.get(name).cloned(),
            Self::Names(_) => query_installed_package(name)
                .ok()
                .and_then(|(package, version)| (package == name).then_some(version)),
        }
    }
}

/// What: Package state of the host for one resolver call.
///
/// Inputs:
/// - Built by [`HostState::load_during`].
///
/// Output:
/// - Installed versions, and [`HostState::facts`] for a set of dependencies.
///
/// Details:
/// - None.
pub struct HostState {
    /// Installed packages.
    installed: Installed,
    /// Names pacman reports as upgradable.
    upgradable: HashSet<String>,
    /// Sync listing; `None` when pacman gave no usable one.
    sync: Option<SyncList>,
}

impl HostState {
    /// What: Query the host while the caller does other work.
    ///
    /// Inputs:
    /// - `work`: Work for the calling thread that does not need the host state.
    ///
    /// Output:
    /// - The host state and the result of `work`.
    ///
    /// Details:
    /// - `pacman -Q`, `-Qu` and `-Sl` only read the databases, so they run at the same time.
    pub fn load_during<T>(work: impl FnOnce() -> T) -> (Self, T) {
        std::thread::scope(|scope| {
            let upgradable = overlap(scope, || get_upgradable_packages().unwrap_or_default());
            let sync = overlap(scope, || SyncList::load().filter(|list| !list.is_empty()));
            let installed = overlap(scope, Installed::load);
            let result = work();
            let state = Self {
                installed: installed.join(),
                upgradable: upgradable.join(),
                sync: sync.join(),
            };
            (state, result)
        })
    }

    /// What: Tell whether a package of this exact name is installed.
    ///
    /// Inputs:
    /// - `name`: Package name.
    ///
    /// Output:
    /// - `true` when it is.
    ///
    /// Details:
    /// - None.
    pub fn is_installed(&self, name: &str) -> bool {
        self.installed.contains(name)
    }

    /// What: Full version of an installed package.
    ///
    /// Inputs:
    /// - `name`: Package name.
    ///
    /// Output:
    /// - The version, or `None` when no package of that exact name is installed.
    ///
    /// Details:
    /// - None.
    pub fn installed_version(&self, name: &str) -> Option<String> {
        self.installed.version(name)
    }

    /// What: Determine status and source of many dependencies.
    ///
    /// Inputs:
    /// - `specs`: `(name, version requirement)` pairs.
    ///
    /// Output:
    /// - [`HostFacts`] answering for exactly these pairs.
    ///
    /// Details:
    /// - One batched `pacman -T` covers everything the listings cannot decide. When it gives
    ///   no answer, each dependency is asked for separately, so one bad spec cannot affect
    ///   the others.
    /// - Without a usable sync listing, sources and available versions are queried per name.
    pub fn facts(self, specs: &BTreeSet<(String, String)>) -> HostFacts {
        let names: BTreeSet<&str> = specs.iter().map(|(name, _)| name.as_str()).collect();
        let versions: HashMap<&str, Option<String>> = names
            .iter()
            .map(|&name| (name, self.installed.version(name)))
            .collect();
        let version_of = |name: &str| versions.get(name).and_then(Option::as_deref);

        let questions: Vec<Vec<String>> = specs
            .iter()
            .map(|(name, req)| {
                status_questions(name, req, self.is_installed(name), version_of(name))
            })
            .collect();
        let batch = run_deptest(&questions.concat());

        let origins = Origins::new(self.sync.as_ref(), &names);
        let statuses = specs
            .iter()
            .zip(&questions)
            .map(|((name, req), ask)| {
                let own: DepTest;
                let deptest = if batch.is_answered() || ask.is_empty() {
                    &batch
                } else {
                    own = run_deptest(ask);
                    &own
                };
                let facts = StatusFacts {
                    in_sets: self.is_installed(name),
                    installed_version: version_of(name),
                    upgradable: self.upgradable.contains(name),
                    deptest,
                };
                let status = classify_status(name, req, &facts, || origins.available(name));
                ((name.clone(), req.clone()), status)
            })
            .collect();
        let sources = names
            .iter()
            .map(|&name| {
                (
                    name.to_string(),
                    origins.source(name, self.is_installed(name)),
                )
            })
            .collect();
        HostFacts { statuses, sources }
    }
}

/// What: Sync-database entries of the names under analysis.
///
/// Inputs:
/// - Built from the sync listing.
///
/// Output:
/// - Source and available version per name.
///
/// Details:
/// - Falls back to one pacman query per name when `listed` is `None`.
struct Origins<'n> {
    /// Entries by name; `None` without a usable listing.
    listed: Option<HashMap<&'n str, SyncOrigin>>,
}

impl<'n> Origins<'n> {
    /// What: Look up all names in the listing.
    ///
    /// Inputs:
    /// - `sync`: Sync listing, if pacman printed one.
    /// - `names`: Names to look up.
    ///
    /// Output:
    /// - Lookup table.
    ///
    /// Details:
    /// - None.
    fn new(sync: Option<&SyncList>, names: &BTreeSet<&'n str>) -> Self {
        Self {
            listed: sync.map(|list| list.origins(&names.iter().copied().collect())),
        }
    }

    /// What: Entries, if they can answer for this name.
    ///
    /// Inputs:
    /// - `name`: Package name.
    ///
    /// Output:
    /// - The table, or `None` when the name has to be queried separately.
    ///
    /// Details:
    /// - `pacman -Si` reads `repo/name` as a package of that repository, which the listing
    ///   does not contain as a name.
    fn answering(&self, name: &str) -> Option<&HashMap<&'n str, SyncOrigin>> {
        self.listed
            .as_ref()
            .filter(|_| !name.contains('/') && !is_option_like(name))
    }

    /// What: Version the repositories offer.
    ///
    /// Inputs:
    /// - `name`: Package name.
    ///
    /// Output:
    /// - Full version, or `None` when no repository has the package.
    ///
    /// Details:
    /// - None.
    fn available(&self, name: &str) -> Option<String> {
        self.answering(name).map_or_else(
            || get_available_full_version(name),
            |listed| listed.get(name).map(|origin| origin.version.clone()),
        )
    }

    /// What: Where a dependency comes from.
    ///
    /// Inputs:
    /// - `name`: Package name.
    /// - `installed`: Whether a package of that name is installed.
    ///
    /// Output:
    /// - Same result as [`determine_dependency_source`].
    ///
    /// Details:
    /// - A name no repository has is foreign (`Local`) when installed, else `Aur`.
    fn source(&self, name: &str, installed: bool) -> (DependencySource, bool) {
        self.answering(name).map_or_else(
            || {
                let installed: HashSet<String> =
                    installed.then(|| name.to_string()).into_iter().collect();
                determine_dependency_source(name, &installed)
            },
            |listed| match listed.get(name) {
                Some(origin) => {
                    let repo = origin.repo.to_lowercase();
                    let is_core = repo == "core";
                    (DependencySource::Official { repo }, is_core)
                }
                None if installed => (DependencySource::Local, false),
                None => (DependencySource::Aur, false),
            },
        )
    }
}

/// What: Status and source of the dependencies of one resolver call.
///
/// Inputs:
/// - Built by [`HostState::facts`].
///
/// Output:
/// - Lookups by name and requirement.
///
/// Details:
/// - None.
pub struct HostFacts {
    /// Status by `(name, version requirement)`.
    statuses: HashMap<(String, String), DependencyStatus>,
    /// Source and core flag by name.
    sources: HashMap<String, (DependencySource, bool)>,
}

impl HostFacts {
    /// What: Status of a dependency.
    ///
    /// Inputs:
    /// - `name`, `version_req`: One of the pairs passed to [`HostState::facts`].
    ///
    /// Output:
    /// - The status; `ToInstall` for a pair that was not asked for.
    ///
    /// Details:
    /// - None.
    pub fn status(&self, name: &str, version_req: &str) -> DependencyStatus {
        self.statuses
            .get(&(name.to_string(), version_req.to_string()))
            .cloned()
            .unwrap_or(DependencyStatus::ToInstall)
    }

    /// What: Source of a dependency.
    ///
    /// Inputs:
    /// - `name`: One of the names passed to [`HostState::facts`].
    ///
    /// Output:
    /// - Source and core flag; `Aur` for a name that was not asked for.
    ///
    /// Details:
    /// - None.
    pub fn source(&self, name: &str) -> (DependencySource, bool) {
        self.sources
            .get(name)
            .cloned()
            .unwrap_or((DependencySource::Aur, false))
    }
}
