//! Repository and version of sync packages from one `pacman -Sl`.
//!
//! pacman loads every sync database for any `-S` query, so `pacman -Sl` costs as much as one
//! `pacman -Si <name>` and answers the repository and version of every package at once.

use crate::process::ToolCommand;
use std::collections::{HashMap, HashSet};

/// What: Sync-database entry pacman would use for a package name.
///
/// Inputs:
/// - Read by [`SyncList::origins`].
///
/// Output:
/// - Repository name as configured and full version.
///
/// Details:
/// - Same values as the first `Repository` and `Version` fields of `pacman -Si <name>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncOrigin {
    /// Repository name, not lowercased.
    pub repo: String,
    /// `[epoch:]pkgver-pkgrel`.
    pub version: String,
}

/// What: Raw `pacman -Sl` listing.
///
/// Inputs:
/// - Built by [`SyncList::load`].
///
/// Output:
/// - Answers name lookups through [`SyncList::origins`].
///
/// Details:
/// - Keeps the text (about 0.5 MB) instead of a map of all 15,000 packages, because callers
///   look up few names.
#[derive(Debug)]
pub struct SyncList {
    /// `repo name version [installed]` lines in pacman.conf repository order.
    text: String,
}

impl SyncList {
    /// What: Run `pacman -Sl` for every configured repository.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - The listing, or `None` when pacman is missing, fails or times out.
    ///
    /// Details:
    /// - The reason for `None` is logged at debug level.
    pub fn load() -> Option<Self> {
        tracing::debug!("Running: pacman -Sl");
        match ToolCommand::pacman().args(["-Sl"]).run() {
            Ok(output) if output.status.success() => Some(Self {
                text: String::from_utf8(output.stdout)
                    .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
            }),
            Ok(output) => {
                tracing::debug!(
                    "pacman -Sl failed ({:?}): {}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stderr).trim()
                );
                None
            }
            Err(e) => {
                tracing::debug!("pacman -Sl could not run: {e}");
                None
            }
        }
    }

    /// What: Tell whether pacman listed no package at all.
    ///
    /// Inputs:
    /// - None.
    ///
    /// Output:
    /// - `true` for an empty listing.
    ///
    /// Details:
    /// - None.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// What: Look up several package names in one pass.
    ///
    /// Inputs:
    /// - `names`: Exact package names.
    ///
    /// Output:
    /// - Entry per listed name; names no repository has are absent.
    ///
    /// Details:
    /// - pacman lists repositories in pacman.conf order, so the first line per name wins, as
    ///   for an install.
    pub fn origins<'n>(&self, names: &HashSet<&'n str>) -> HashMap<&'n str, SyncOrigin> {
        let mut origins = HashMap::with_capacity(names.len());
        for line in self.text.lines() {
            let mut fields = line.split_ascii_whitespace();
            if let (Some(repo), Some(name)) = (fields.next(), fields.next())
                && let Some(&name) = names.get(name)
            {
                origins.entry(name).or_insert_with(|| SyncOrigin {
                    repo: repo.to_string(),
                    version: fields.next().unwrap_or_default().to_string(),
                });
            }
        }
        origins
    }
}

#[cfg(test)]
mod tests {
    use super::{SyncList, SyncOrigin};
    use std::collections::HashSet;

    /// What: The first repository wins and unlisted names are absent.
    ///
    /// Inputs:
    /// - `dracut` in two repositories, `bash` installed, a lookup for `ghost`.
    ///
    /// Output:
    /// - `endeavouros`/`107-1` for `dracut`, `core`/`5.3-1` for `bash`, nothing for `ghost`.
    ///
    /// Details:
    /// - Line format of the host `pacman -Sl` output.
    #[test]
    fn origins_take_first_repository() {
        let list = SyncList {
            text: "core bash 5.3-1 [installed]\nendeavouros dracut 107-1 [installed]\nextra dracut 107-2\n"
                .to_string(),
        };
        let origins = list.origins(&HashSet::from(["bash", "dracut", "ghost"]));
        let origin = |repo: &str, version: &str| SyncOrigin {
            repo: repo.to_string(),
            version: version.to_string(),
        };
        assert_eq!(origins.len(), 2);
        assert_eq!(origins["bash"], origin("core", "5.3-1"));
        assert_eq!(origins["dracut"], origin("endeavouros", "107-1"));
    }
}
