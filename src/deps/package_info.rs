//! Direct dependencies and conflicts of the packages passed to the resolver.
//!
//! pacman loads every sync database for each `-Si` call, so all official (and all local)
//! packages are asked for in batches, and one record answers both the conflict and the
//! dependency question.

use crate::cli_operands::is_option_like;
use crate::deps::parse::{
    optdepend_spec, parse_pacman_si_conflict_specs, parse_pacman_si_deps,
    parse_pacman_si_field_deps, parse_pacman_si_optdeps,
};
use crate::deps::pkgbuild::parse_pkgbuild_deps;
use crate::process::ToolCommand;
use crate::types::dependency::{PackageRef, PackageSource, ResolverConfig};
use std::collections::{HashMap, HashSet};
use std::process::Output;

/// Most names passed to one pacman call.
const BATCH_SIZE: usize = 50;

/// What: Dependency lists of one package, by category.
///
/// Inputs:
/// - Filled from `-Si`/`-Qi` output or a PKGBUILD.
///
/// Output:
/// - Specs per category; a source that does not list a category leaves it empty.
///
/// Details:
/// - [`select_categories`] picks the categories a `ResolverConfig` asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DepCategories {
    /// `depends` / `Depends On`.
    pub depends: Vec<String>,
    /// `optdepends` / `Optional Deps`, as specs without descriptions.
    optdepends: Vec<String>,
    /// `makedepends` / `Make Deps`.
    makedepends: Vec<String>,
    /// `checkdepends` / `Check Deps`.
    checkdepends: Vec<String>,
}

impl DepCategories {
    /// What: Read every category from pacman or helper info output.
    ///
    /// Inputs:
    /// - `text`: One package's `-Si`/`-Qi` record.
    ///
    /// Output:
    /// - Categories found in the record.
    ///
    /// Details:
    /// - pacman prints `Depends On` and `Optional Deps`; paru and yay also print `Make Deps` and
    ///   `Check Deps` for AUR packages.
    fn from_info(text: &str) -> Self {
        Self {
            depends: parse_pacman_si_deps(text),
            optdepends: parse_pacman_si_optdeps(text),
            makedepends: parse_pacman_si_field_deps(text, "Make Deps"),
            checkdepends: parse_pacman_si_field_deps(text, "Check Deps"),
        }
    }
}

/// What: Dependency specs selected by the resolver's category flags.
///
/// Inputs:
/// - `categories`: All categories of one package.
/// - `config`: Resolver flags.
///
/// Output:
/// - `depends`, then optional, make and check deps when included, deduplicated first-seen.
///
/// Details:
/// - None.
fn select_categories(categories: DepCategories, config: &ResolverConfig) -> Vec<String> {
    let mut selected = categories.depends;
    if config.include_optdepends {
        selected.extend(categories.optdepends);
    }
    if config.include_makedepends {
        selected.extend(categories.makedepends);
    }
    if config.include_checkdepends {
        selected.extend(categories.checkdepends);
    }
    let mut seen = HashSet::new();
    selected.retain(|spec| seen.insert(spec.clone()));
    selected
}

/// What: Split multi-package `pacman -Si` output into per-package records.
///
/// Inputs:
/// - `text`: Output for several packages, separated by blank lines.
///
/// Output:
/// - Records, each newline-terminated.
///
/// Details:
/// - None.
fn split_info_records(text: &str) -> Vec<String> {
    let mut records = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !current.is_empty() {
                records.push(std::mem::take(&mut current));
            }
        } else {
            current.push_str(line);
            current.push('\n');
        }
    }
    if !current.is_empty() {
        records.push(current);
    }
    records
}

/// What: Read the `Name` field of one info record.
///
/// Inputs:
/// - `record`: One package's `-Si`/`-Qi` record.
///
/// Output:
/// - Package name, or `None` without a `Name` line.
///
/// Details:
/// - None.
fn record_name(record: &str) -> Option<&str> {
    record
        .lines()
        .find(|line| line.trim_start().starts_with("Name"))
        .and_then(|line| line.split_once(':'))
        .map(|(_, name)| name.trim())
}

/// What: Batch fetch dependency categories for official packages using `pacman -Si`.
///
/// Inputs:
/// - `names`: Official (non-local) package names.
///
/// Output:
/// - Map from package name to its categories; names whose chunk failed are absent.
///
/// Details:
/// - Chunks of 50 names. A failed chunk is skipped (W1-D1: it used to stop the loop and drop
///   every later chunk).
pub fn batch_fetch_official_info(names: &[&str]) -> HashMap<String, DepCategories> {
    let mut categories = HashMap::new();
    for chunk in names.chunks(BATCH_SIZE) {
        let operands = askable(chunk, InfoDb::Sync);
        if operands.is_empty() {
            continue;
        }
        match InfoDb::Sync.run(&operands) {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                for record in split_info_records(&text) {
                    if let Some(name) = record_name(&record) {
                        categories.insert(name.to_string(), DepCategories::from_info(&record));
                    }
                }
            }
            Ok(output) => tracing::debug!(
                "pacman -Si batch of {} names failed with status {:?}",
                operands.len(),
                output.status.code()
            ),
            Err(error) => tracing::debug!(
                "pacman -Si batch of {} names failed: {error}",
                operands.len()
            ),
        }
    }
    categories
}

/// What: pacman database an info query reads.
///
/// Inputs:
/// - Chosen from the package source.
///
/// Output:
/// - Selects the pacman operation and how an unknown name is reported.
///
/// Details:
/// - None.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InfoDb {
    /// Sync databases, `pacman -Si`.
    Sync,
    /// Installed packages, `pacman -Qi`.
    Local,
}

impl InfoDb {
    /// What: pacman operation for this database.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - `-Si` or `-Qi`.
    ///
    /// Details:
    /// - None.
    const fn operation(self) -> &'static str {
        match self {
            Self::Sync => "-Si",
            Self::Local => "-Qi",
        }
    }

    /// What: Run the info query for several names.
    ///
    /// Inputs:
    /// - `names`: Operands, none starting with `-`.
    ///
    /// Output:
    /// - Tool output, or the spawn, deadline or output-cap error.
    ///
    /// Details:
    /// - None.
    fn run(self, names: &[&str]) -> std::io::Result<Output> {
        tracing::debug!(
            "Running: pacman {} ({} names)",
            self.operation(),
            names.len()
        );
        ToolCommand::pacman()
            .args([self.operation()])
            .operands(names)
            .run()
    }

    /// What: Info of a package pacman rejected.
    ///
    /// Inputs:
    /// - `name`: Package name.
    /// - `reason`: Why there is no record.
    ///
    /// Output:
    /// - No conflicts; an error for a sync package, no dependencies for a local one.
    ///
    /// Details:
    /// - The resolver reports an unknown official package as missing, but treats a local
    ///   package without a record as having no dependencies.
    fn rejected(self, name: &str, reason: &str) -> PackageInfo {
        PackageInfo {
            conflicts: Vec::new(),
            categories: match self {
                Self::Sync => Err(format!("pacman -Si failed for {name}: {reason}")),
                Self::Local => Ok(DepCategories::default()),
            },
        }
    }
}

/// What: Conflicts and dependency categories of one package.
///
/// Inputs:
/// - Built from one info record.
///
/// Output:
/// - Read by [`fetch_root_info`] and [`conflict_specs`].
///
/// Details:
/// - `categories` is `Err(reason)` when the package could not be queried.
#[derive(Clone, Debug)]
struct PackageInfo {
    /// Conflict specs such as `foo<1`.
    conflicts: Vec<String>,
    /// Dependency specs per category.
    categories: Result<DepCategories, String>,
}

impl PackageInfo {
    /// What: Read conflicts and categories from info output.
    ///
    /// Inputs:
    /// - `text`: `-Si`/`-Qi` output for one package.
    ///
    /// Output:
    /// - Parsed info.
    ///
    /// Details:
    /// - None.
    fn from_info(text: &str) -> Self {
        Self {
            conflicts: parse_pacman_si_conflict_specs(text),
            categories: Ok(DepCategories::from_info(text)),
        }
    }
}

/// What: Drop names that pacman could read as options.
///
/// Inputs:
/// - `names`: Package names.
/// - `db`: Database about to be queried, for the log.
///
/// Output:
/// - Names that do not start with `-`.
///
/// Details:
/// - None.
fn askable<'n>(names: &[&'n str], db: InfoDb) -> Vec<&'n str> {
    names
        .iter()
        .copied()
        .filter(|name| {
            let skip = is_option_like(name);
            if skip {
                tracing::debug!(
                    "Skipping pacman {} {name}: operand starts with '-'",
                    db.operation()
                );
            }
            !skip
        })
        .collect()
}

/// What: Names a partly failed info query reported as unknown.
///
/// Inputs:
/// - `output`: Output of a query with exit status other than 0.
/// - `asked`: Names passed to pacman.
///
/// Output:
/// - The unknown names, or `None` when anything else went wrong.
///
/// Details:
/// - pacman still prints the records of the known names, prints
///   `error: package '<name>' was not found` for each other one and exits with 1. Any other
///   error line or status means that the printed records may be incomplete.
pub fn unknown_names<'n>(output: &Output, asked: &[&'n str]) -> Option<HashSet<&'n str>> {
    if output.status.code() != Some(1) {
        return None;
    }
    let asked: HashSet<&str> = asked.iter().copied().collect();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let unknown = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.strip_prefix("error: package '")
                .and_then(|rest| rest.strip_suffix("' was not found"))
                .and_then(|name| asked.get(name).copied())
        })
        .collect::<Option<HashSet<&str>>>()?;
    (!unknown.is_empty()).then_some(unknown)
}

/// What: Query one package.
///
/// Inputs:
/// - `db`: Database to read.
/// - `name`: Package name.
///
/// Output:
/// - Its info; `categories` is an error when pacman could not run, and as described at
///   [`InfoDb::rejected`] when pacman rejected the name.
///
/// Details:
/// - `-Qi` answers with a provider's record when no package has that name.
fn query_one(db: InfoDb, name: &str) -> PackageInfo {
    if askable(&[name], db).is_empty() {
        return db.rejected(name, "operand starts with '-'");
    }
    match db.run(&[name]) {
        Ok(output) if output.status.success() => {
            PackageInfo::from_info(&String::from_utf8_lossy(&output.stdout))
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            tracing::warn!(
                "pacman {} {name} failed with status {:?}: {stderr}",
                db.operation(),
                output.status.code()
            );
            db.rejected(name, &stderr)
        }
        Err(error) => {
            tracing::error!(
                "Failed to execute pacman {} {name}: {error}",
                db.operation()
            );
            PackageInfo {
                conflicts: Vec::new(),
                categories: Err(format!("pacman {} failed: {error}", db.operation())),
            }
        }
    }
}

/// What: Query several packages with as few pacman calls as possible.
///
/// Inputs:
/// - `db`: Database to read.
/// - `names`: Package names; repeats are asked once.
///
/// Output:
/// - Info for every name.
///
/// Details:
/// - Unknown names in a batch do not affect the others. A name is queried on its own when its
///   batch failed in another way, or when the batch neither printed a record with that name
///   nor reported it unknown (a provider's record). `extra/firefox` is always queried on its
///   own, because its record has the same `Name` as the one for `firefox`.
/// - When several repositories have a name, pacman prints one record for each. A batch without
///   errors takes the dependencies from the last record and the conflicts from the first, as
///   the separate queries for them did.
fn query_all<'n>(
    db: InfoDb,
    names: impl Iterator<Item = &'n str>,
) -> HashMap<&'n str, PackageInfo> {
    let mut seen = HashSet::new();
    let names: Vec<&str> = names.filter(|name| seen.insert(*name)).collect();
    let mut infos = HashMap::with_capacity(names.len());
    for chunk in names.chunks(BATCH_SIZE) {
        let mut operands = askable(chunk, db);
        operands.retain(|name| !name.contains('/'));
        if !operands.is_empty()
            && let Ok(output) = db.run(&operands)
        {
            read_batch(db, &operands, &output, &mut infos);
        }
        for &name in chunk {
            infos.entry(name).or_insert_with(|| query_one(db, name));
        }
    }
    infos
}

/// What: Take over what one batch answered.
///
/// Inputs:
/// - `db`: Database the batch read.
/// - `asked`: Names passed to pacman.
/// - `output`: pacman's output.
/// - `infos`: Receives an entry per answered name.
///
/// Output:
/// - Updates `infos`; unanswered names stay absent.
///
/// Details:
/// - See [`query_all`] for names with several records.
fn read_batch<'n>(
    db: InfoDb,
    asked: &[&'n str],
    output: &Output,
    infos: &mut HashMap<&'n str, PackageInfo>,
) {
    let complete = output.status.success();
    let unknown = if complete {
        HashSet::new()
    } else if let Some(unknown) = unknown_names(output, asked) {
        unknown
    } else {
        tracing::debug!(
            "pacman {} batch of {} names failed with status {:?}; querying them individually",
            db.operation(),
            asked.len(),
            output.status.code()
        );
        return;
    };
    let names: HashSet<&str> = asked.iter().copied().collect();
    let text = String::from_utf8_lossy(&output.stdout);
    for record in split_info_records(&text) {
        let Some(&name) = record_name(&record).and_then(|name| names.get(name)) else {
            continue;
        };
        if let Some(info) = infos.get_mut(name) {
            if complete {
                info.categories = Ok(DepCategories::from_info(&record));
            }
        } else {
            infos.insert(name, PackageInfo::from_info(&record));
        }
    }
    for name in unknown {
        infos
            .entry(name)
            .or_insert_with(|| db.rejected(name, &format!("package '{name}' was not found")));
    }
}

/// What: AUR helper answers collected during one resolver call.
///
/// Inputs:
/// - Starts empty.
///
/// Output:
/// - Answers through [`HelperInfo::get`].
///
/// Details:
/// - Lives for one call only. A failed query is not remembered, so the next question checks
///   the helper and asks again.
#[derive(Default)]
struct HelperInfo {
    /// Successful answers by helper and package name.
    infos: HashMap<(&'static str, String), PackageInfo>,
}

impl HelperInfo {
    /// What: Info of an AUR package from one helper.
    ///
    /// Inputs:
    /// - `helper`: `paru` or `yay`.
    /// - `name`: Package name, not starting with `-`.
    ///
    /// Output:
    /// - The info, or `None` when the helper is missing, fails or times out.
    ///
    /// Details:
    /// - None.
    fn get(&mut self, helper: &'static str, name: &str) -> Option<&PackageInfo> {
        let key = (helper, name.to_string());
        if !self.infos.contains_key(&key) {
            ToolCommand::tool(helper)
                .args(["--version"])
                .discard_stderr()
                .run()
                .ok()?;
            tracing::debug!("Trying {helper} -Si {name}");
            let output = ToolCommand::helper(helper)
                .args(["-Si"])
                .operands([name])
                .run()
                .ok()?;
            if !output.status.success() {
                tracing::debug!(
                    "{helper} -Si {name} failed (will try other methods): {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
                return None;
            }
            let info = PackageInfo::from_info(&String::from_utf8_lossy(&output.stdout));
            self.infos.insert(key.clone(), info);
        }
        self.infos.get(&key)
    }

    /// What: Conflict specs of an AUR package.
    ///
    /// Inputs:
    /// - `name`: Package name.
    ///
    /// Output:
    /// - Specs from paru, or from yay when paru lists none; empty when neither does.
    ///
    /// Details:
    /// - `.SRCINFO` is not consulted: fetching it needs an async context.
    fn conflicts(&mut self, name: &str) -> Vec<String> {
        if is_option_like(name) {
            tracing::debug!("Skipping conflict query for {name}: operand starts with '-'");
            return Vec::new();
        }
        ["paru", "yay"]
            .into_iter()
            .find_map(|helper| {
                self.get(helper, name)
                    .map(|info| info.conflicts.clone())
                    .filter(|conflicts| !conflicts.is_empty())
            })
            .unwrap_or_default()
    }

    /// What: Dependency specs of an AUR package.
    ///
    /// Inputs:
    /// - `name`: Package name.
    /// - `config`: Category flags and the optional PKGBUILD cache.
    ///
    /// Output:
    /// - Specs from the first helper that lists any, else from the cached PKGBUILD, else none.
    ///
    /// Details:
    /// - `.SRCINFO` is not consulted: fetching it needs an async context.
    fn dependencies(&mut self, name: &str, config: &ResolverConfig) -> Vec<String> {
        if is_option_like(name) {
            tracing::debug!("Skipping helper query for {name}: operand starts with '-'");
        } else {
            for helper in ["paru", "yay"] {
                let specs = self
                    .get(helper, name)
                    .and_then(|info| info.categories.clone().ok())
                    .map(|categories| select_categories(categories, config))
                    .unwrap_or_default();
                if !specs.is_empty() {
                    tracing::info!("Using {helper} to resolve dependencies for {name}");
                    return specs;
                }
            }
        }
        cached_pkgbuild_dependencies(name, config)
    }
}

/// What: Dependency specs from a cached PKGBUILD.
///
/// Inputs:
/// - `name`: Package name.
/// - `config`: Category flags and the optional PKGBUILD cache.
///
/// Output:
/// - Selected specs; empty without a cached PKGBUILD.
///
/// Details:
/// - Offline fallback when no AUR helper answered.
fn cached_pkgbuild_dependencies(name: &str, config: &ResolverConfig) -> Vec<String> {
    let Some(pkgbuild) = config.pkgbuild_cache.as_ref().and_then(|cache| cache(name)) else {
        tracing::debug!(
            "No cached PKGBUILD available for {name} (offline, no dependencies resolved)"
        );
        return Vec::new();
    };
    tracing::info!("Using cached PKGBUILD for {name} to resolve dependencies (offline fallback)");
    let (depends, makedepends, checkdepends, optdepends) = parse_pkgbuild_deps(&pkgbuild);
    let categories = DepCategories {
        depends,
        optdepends: optdepends
            .iter()
            .map(|entry| optdepend_spec(entry).to_string())
            .filter(|spec| !spec.is_empty())
            .collect(),
        makedepends,
        checkdepends,
    };
    select_categories(categories, config)
}

/// What: Database holding a package's info record.
///
/// Inputs:
/// - `source`: Package source.
///
/// Output:
/// - `None` for AUR packages, which only a helper knows.
///
/// Details:
/// - The repository name `local` marks a package that exists only on this system.
fn info_db(source: &PackageSource) -> Option<InfoDb> {
    match source {
        PackageSource::Official { repo, .. } if repo == "local" => Some(InfoDb::Local),
        PackageSource::Official { .. } => Some(InfoDb::Sync),
        PackageSource::Aur => None,
    }
}

/// What: Conflict and dependency specs of one resolver root.
///
/// Inputs:
/// - Built by [`fetch_root_info`].
///
/// Output:
/// - Read by the resolver.
///
/// Details:
/// - None.
#[derive(Debug)]
pub struct RootInfo {
    /// Conflict specs such as `foo<1`.
    pub conflicts: Vec<String>,
    /// Selected dependency specs, or why the package could not be queried.
    pub depends: Result<Vec<String>, String>,
}

/// What: Fetch conflicts and direct dependencies of all resolver roots.
///
/// Inputs:
/// - `packages`: Root packages.
/// - `config`: Category flags and the optional PKGBUILD cache.
///
/// Output:
/// - One entry per package, in input order.
///
/// Details:
/// - The PKGBUILD cache is called at most once per AUR root, in input order.
pub fn fetch_root_info(packages: &[PackageRef], config: &ResolverConfig) -> Vec<RootInfo> {
    let names_in = |db: InfoDb| {
        packages
            .iter()
            .filter(move |package| info_db(&package.source) == Some(db))
            .map(|package| package.name.as_str())
    };
    let sync = query_all(InfoDb::Sync, names_in(InfoDb::Sync));
    let local = query_all(InfoDb::Local, names_in(InfoDb::Local));
    let mut helpers = HelperInfo::default();
    packages
        .iter()
        .map(|package| {
            let name = package.name.as_str();
            let known = match info_db(&package.source) {
                Some(InfoDb::Sync) => sync.get(name),
                Some(InfoDb::Local) => local.get(name),
                None => {
                    return RootInfo {
                        conflicts: helpers.conflicts(name),
                        depends: Ok(helpers.dependencies(name, config)),
                    };
                }
            };
            known.map_or_else(
                || RootInfo {
                    conflicts: Vec::new(),
                    depends: Err(format!("{name} was not queried")),
                },
                |info| RootInfo {
                    conflicts: info.conflicts.clone(),
                    depends: info
                        .categories
                        .clone()
                        .map(|categories| select_categories(categories, config)),
                },
            )
        })
        .collect()
}

/// What: Fetch full conflict specs (with version constraints) for one package.
///
/// Inputs:
/// - `name`: Package identifier.
/// - `source`: Official repository (including `local`) or AUR.
///
/// Output:
/// - Specs such as `foo<1` or `bar`; empty on error or when the name starts with `-`.
///
/// Details:
/// - Queries `pacman -Qi`/`-Si` or `paru`/`yay -Si`, all with `--`.
pub fn conflict_specs(name: &str, source: &PackageSource) -> Vec<String> {
    info_db(source).map_or_else(
        || HelperInfo::default().conflicts(name),
        |db| query_one(db, name).conflicts,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_batch_fetch_official_deps_parsing() {
        let sample_output = "Name            : firefox\nDepends On      : glibc\n\nName            : vim\nDepends On      : glibc\n";
        let package_blocks = split_info_records(sample_output);
        assert_eq!(package_blocks.len(), 2);
        assert!(package_blocks[0].contains("firefox"));
        assert!(package_blocks[1].contains("vim"));
    }

    /// What: Category selection keeps `depends` first and deduplicates.
    ///
    /// Inputs:
    /// - Categories sharing `glibc`; all flags on.
    ///
    /// Output:
    /// - `depends`, optional, make, check order without the repeat.
    ///
    /// Details:
    /// - None.
    #[test]
    fn select_categories_orders_and_dedups() {
        let categories = DepCategories {
            depends: vec!["glibc".into()],
            optdepends: vec!["cups".into(), "glibc".into()],
            makedepends: vec!["cmake".into()],
            checkdepends: vec!["check".into()],
        };
        let all = ResolverConfig {
            include_optdepends: true,
            include_makedepends: true,
            include_checkdepends: true,
            ..ResolverConfig::default()
        };
        assert_eq!(
            select_categories(categories.clone(), &all),
            ["glibc", "cups", "cmake", "check"]
        );
        assert_eq!(
            select_categories(categories, &ResolverConfig::default()),
            ["glibc"]
        );
    }
}
