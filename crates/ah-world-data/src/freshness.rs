// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The world-data freshness check (`specs/ah-lib/ah-lib-overview.md` § 5
//! "World Data", the contract's "Each catalog states its refresh interval").
//!
//! A provider catalog names how often its facts must be rechecked
//! (`refresh-interval-days`). The check reports each catalog holding a fact
//! (a model, a price, a tier) whose `as-of` is more than that many days
//! before a given day. The day is a parameter, not the clock, so a caller
//! decides what "today" is and a test is deterministic.
//!
//! The check only reports: it never refuses a catalog and never changes what
//! the loader returns, so a stale catalog stays in use. It reads each
//! catalog as the loader does ([`load_provider_catalog`]): the copy in
//! effect, which is the highest copy of the overlay chain the loader does
//! not refuse, ending at the copy embedded in the release. A copy the loader
//! refused is not in use, so its dates are not checked; the loader's own
//! report lines name it.

use std::fmt;

use ah_lib_loader::AhLib;

use crate::FactDate;
use crate::provider_models::{ProviderCatalog, load_provider_catalog, provider_catalogs};

/// One fact older than its catalog's refresh interval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleFact {
    /// What the fact is about (`model gpt-6-luna`, `price of gpt-6-luna`,
    /// `tier fast`; [`ProviderCatalog::facts`]).
    pub label: String,
    /// When it was last checked.
    pub as_of: FactDate,
    /// Whole days from `as_of` to the day checked.
    pub age_days: i64,
}

/// A provider catalog holding stale facts: the structured form of its report
/// line ([`fmt::Display`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleCatalog {
    /// The ah-lib path of the catalog (`world-data/providers/openai.toml`).
    pub asset: String,
    /// Which copy is in effect, as `<tier> copy, <location>`.
    pub copy: String,
    /// The catalog's `refresh-interval-days`.
    pub refresh_interval_days: u32,
    /// The day the check was made for.
    pub today: FactDate,
    /// The stale facts, in the catalog's order.
    pub stale: Vec<StaleFact>,
}

impl fmt::Display for StaleCatalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let facts: Vec<String> = self
            .stale
            .iter()
            .map(|fact| {
                format!(
                    "{} as of {} ({} days)",
                    fact.label, fact.as_of, fact.age_days
                )
            })
            .collect();
        write!(
            f,
            "ah-lib://{} ({}): {} older than its refresh interval of {} days on {}: {}; \
             the data stays in use",
            self.asset,
            self.copy,
            if self.stale.len() == 1 {
                "1 fact".to_string()
            } else {
                format!("{} facts", self.stale.len())
            },
            self.refresh_interval_days,
            self.today,
            facts.join(", ")
        )
    }
}

/// The facts of `catalog` whose `as-of` is more than its
/// `refresh-interval-days` before `today`, in the catalog's order.
pub fn stale_facts(catalog: &ProviderCatalog, today: FactDate) -> Vec<StaleFact> {
    let interval = i64::from(catalog.refresh_interval_days);
    catalog
        .facts()
        .into_iter()
        .filter_map(|(label, fact)| {
            let age_days = fact.as_of.days_until(today);
            (age_days > interval).then_some(StaleFact {
                label,
                as_of: fact.as_of,
                age_days,
            })
        })
        .collect()
}

/// The freshness check over every provider catalog `ah_lib`'s chain or this
/// release has ([`provider_catalogs`]): one [`StaleCatalog`] per catalog
/// whose copy in effect holds a fact older than its refresh interval on
/// `today`, sorted by provider. Reports only (module documentation).
pub fn check_provider_catalog_freshness(ah_lib: &AhLib, today: FactDate) -> Vec<StaleCatalog> {
    provider_catalogs(ah_lib)
        .iter()
        .filter_map(|provider| {
            let load = load_provider_catalog(ah_lib, provider)?;
            let file = load.loaded.as_ref()?;
            let stale = stale_facts(&file.data, today);
            (!stale.is_empty()).then(|| StaleCatalog {
                asset: load.asset.clone(),
                copy: format!("{} copy, {}", file.tier.label(), file.location),
                refresh_interval_days: file.data.refresh_interval_days,
                today,
                stale,
            })
        })
        .collect()
}
