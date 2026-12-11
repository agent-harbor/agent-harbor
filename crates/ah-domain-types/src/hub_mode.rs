// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What selects a hub's single-owner PostgreSQL mode
//! (`specs/One-Click-Cloud-Launchers.md` § "Single-owner PostgreSQL mode"):
//! the one predicate the daemon resolves its database with
//! (`ah-cli`'s `daemon::hub_database`), here so that a writer that finds no
//! daemon (a wrapper, a command, the proxy) asks exactly the same question
//! before it decides it may create `daemon.sqlite`
//! (`specs/Auto-Daemonization.md` § "Work that runs once per host").

/// The environment variable that selects the mode, whose value is the hub
/// database's PostgreSQL URL. It is the only selector.
pub const HUB_POSTGRES_URL_ENV: &str = "AH_HUB_POSTGRES_URL";

/// Whether `url` names a PostgreSQL database (`postgres://`, `postgresql://`):
/// the one test of a hub database URL every crate uses.
#[must_use]
pub fn is_postgres_url(url: &str) -> bool {
    let url = url.trim_start();
    url.starts_with("postgres://") || url.starts_with("postgresql://")
}

/// Whether `lookup` (an environment) selects the single-owner PostgreSQL
/// mode: the selector is set at all. A value that is empty or not a
/// PostgreSQL URL still selects it; the daemon then refuses to start rather
/// than come up on SQLite, and a writer refuses the file.
#[must_use]
pub fn selects_single_owner_postgres(lookup: impl Fn(&str) -> Option<String>) -> bool {
    lookup(HUB_POSTGRES_URL_ENV).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_selector_set_at_all_selects_the_mode() {
        assert!(!selects_single_owner_postgres(|_| None));
        for value in ["postgresql:///hub", "", "not a url"] {
            assert!(selects_single_owner_postgres(|name| {
                (name == HUB_POSTGRES_URL_ENV).then(|| value.to_string())
            }));
        }
        assert!(!selects_single_owner_postgres(|name| {
            (name == "AH_SOMETHING_ELSE").then(|| "postgresql:///hub".to_string())
        }));
    }
}
