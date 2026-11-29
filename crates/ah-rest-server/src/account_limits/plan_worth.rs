// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The store join of the plan-cost oracle (`specs/Credentials-Management.md`
//! § Plan cost; `specs/Account-Limits-Dashboard.md` AL-AREQ12; milestones M6
//! and M6b).
//!
//! It reads the two inputs of `ah_account_limits::plan_cost` from the local
//! store: the account's served requests, from the session events of kind
//! `llm_usage` of every session (priced by `ah_llm_cost::plan_worth`), and the
//! weekly window's readings, from `AccountLimitStore::history`. The estimate
//! itself is the engine's; this module assembles its inputs, builds one row
//! per series the oracle prices ([`plan_worth_rows`]) and keeps the computed
//! listing per organization for a while ([`PlanWorthCache`]), since joining
//! every session's usage is too heavy to repeat for every summary frame.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_account_limits::model::WindowKind;
use ah_account_limits::plan_cost::{
    self, CapacityEstimate, PlanState, Prior, ServedUsage, WindowReading,
};
use ah_llm_cost::PriceTable;
use ah_llm_cost::mix_rescale::{RequestMix, mix_rescale};
use ah_llm_cost::plan_priors::{
    PlanPriors, plan_for, plan_price_usd_month, prior_series, windows_per_month,
};
use ah_llm_cost::plan_worth::{OTHER_CLASS, ServedRequest, served_request};
use ah_local_db::{AccountLimitStore, Database, SessionEventStore, WindowKey};
use ah_rest_api_contract::SessionEvent as ContractEvent;
pub use ah_rest_api_contract::{PlanWorthList, PlanWorthRow};
use anyhow::{Result, anyhow};
use chrono::NaiveDate;

/// The session-event kind of a served request's usage record.
pub const LLM_USAGE_KIND: &str = "llm_usage";

/// Every served request the store holds, priced and classed, in the order the
/// store returns them. A record that names no account, has no usage, is in no
/// class or is not priced is left out (see `ah_llm_cost::plan_worth`).
pub async fn served_requests(db: &Database, org_id: &str) -> Result<Vec<ServedRequest>> {
    let table = PriceTable::builtin_shared()
        .ok_or_else(|| anyhow!("the built-in price table does not load"))?;
    let rows = SessionEventStore::for_database(db, org_id)
        .find_with_text(LLM_USAGE_KIND, "")
        .await?;
    let mut served = Vec::new();
    for row in rows {
        let Some(payload) = row.payload.as_deref() else {
            continue;
        };
        // A payload that does not decode, or is not a usage record, is not a
        // served request; the other kinds of this query's rows never are.
        let Ok(ContractEvent::LlmUsage(event)) = serde_json::from_str::<ContractEvent>(payload)
        else {
            continue;
        };
        let record = ah_llm_usage::usage_record(&event);
        if let Some(request) = served_request(&record, table) {
            served.push(request);
        }
    }
    Ok(served)
}

/// One window's readings of an account, oldest first, from the store's history
/// (`AccountLimitStore::history`). An observation without a `used_percent` is
/// not a reading and is left out.
pub async fn window_readings(
    db: &Database,
    org_id: &str,
    account_id: &str,
    window_kind: WindowKind,
    scope: &str,
    limit: i64,
) -> Result<Vec<WindowReading>> {
    let key = WindowKey {
        account_id,
        window_kind,
        scope,
    };
    let rows = AccountLimitStore::for_database(db).history(org_id, key, None, limit).await?;
    let mut readings: Vec<WindowReading> = rows
        .into_iter()
        .filter_map(|row| {
            let values = &row.observation.values;
            Some(WindowReading {
                at_ms: values.observed_at_ms,
                used_percent: values.used_percent?,
                reset_at_ms: values.reset_at_ms,
            })
        })
        .collect();
    readings.sort_by_key(|reading| reading.at_ms);
    Ok(readings)
}

/// The served requests of `account_id`, as the engine reads them. The engine
/// sorts them itself; `at_ms` is the request's completion time.
pub fn engine_usage(served: &[ServedRequest], account_id: &str) -> Vec<ServedUsage> {
    served
        .iter()
        .filter(|request| request.account == account_id)
        .map(|request| ServedUsage {
            at_ms: i64::try_from(request.at_ms).unwrap_or(i64::MAX),
            usd: request.usd,
            class: request.class.to_string(),
            mode: request.mode.to_string(),
        })
        .collect()
}

/// One series the listing considers: a model class in a speed mode, with its
/// prior when it has one, whether that prior is derived by `[weights]`, and
/// the cache share of the row it comes from.
struct Candidate {
    class: String,
    mode: String,
    prior: Option<Prior>,
    derived: bool,
    cache_share: Option<f64>,
}

/// `prior` rescaled to the account's own cache mix
/// (`specs/Credentials-Management.md` § Plan cost, "Mix rescale"): its three
/// percentiles times `ah_llm_cost::mix_rescale`'s factor for the account's
/// served requests of the series, with the meter weights in force for the
/// plan's provider and window. `None` when the prior cannot be rescaled (no
/// weights are recorded, the row states no cache share, the account was
/// served no request of the series, or a request holds a kind the weights
/// have no value for): the prior is then used as it is, and its row says
/// `unrescaled`.
fn rescaled_prior(
    prior: Prior,
    cache_share: Option<f64>,
    weights: Option<&ah_llm_cost::plan_priors::MeterWeights>,
    mixes: &[RequestMix],
) -> Option<Prior> {
    let factor = mix_rescale(mixes, weights?, cache_share?)?;
    (factor.is_finite() && factor > 0.0).then_some(Prior {
        low: prior.low * factor,
        median: prior.median * factor,
        high: prior.high * factor,
    })
}

/// The window every row is for: the weekly window, which every plan with a
/// prior row has (§ Plan cost: "the weekly window when the account has
/// one").
pub const PLAN_WORTH_WINDOW: &str = "weekly";

/// The plan-worth rows of one account: one per model class and speed mode
/// the oracle prices, in the order of the plan's prior series and then the
/// observed series (`specs/Account-Limits-Dashboard.md` AL-AREQ12, as the
/// operator decided on 2026-11-23). A series is listed when it has a prior
/// (`ah_llm_cost::plan_priors::prior_series`) or window observations the fit
/// can use (`plan_cost::estimate` gives an estimate without a prior); a
/// series with neither, and an account whose `plan_tier` is unpriced
/// ([`plan_for`]), has no row. Served traffic of no described class
/// ([`OTHER_CLASS`]) is never a series of its own.
///
/// `requests` are the account's served requests with their token mixes,
/// which rescale each prior to the account's cache mix ([`rescaled_prior`]);
/// a row whose prior is rescaled is not `unrescaled`.
#[allow(clippy::too_many_arguments)]
pub fn plan_worth_rows(
    priors: &PlanPriors,
    table: &PriceTable,
    account_id: &str,
    account_name: &str,
    limit_provider: &str,
    plan_tier: &str,
    served: &[ServedUsage],
    requests: &[ServedRequest],
    readings: &[WindowReading],
    today: NaiveDate,
) -> Vec<PlanWorthRow> {
    let Some(choice) = plan_for(limit_provider, plan_tier) else {
        return Vec::new();
    };
    let window = PLAN_WORTH_WINDOW;
    let Some(per_month) = windows_per_month(window) else {
        return Vec::new();
    };
    // The plan's price: the account's own `plan_price_usd_month` is not
    // stored yet (M6 open item), so the plan rows' price, which every row of
    // a plan states alike.
    let Some(price) = plan_price_usd_month(
        None,
        priors
            .rows()
            .iter()
            .find(|row| row.provider == choice.provider && row.plan == choice.plan),
    ) else {
        return Vec::new();
    };
    let with_prior = prior_series(priors, table, choice.provider, choice.plan, window, today);
    let mut series: Vec<Candidate> = with_prior
        .iter()
        .map(|known| Candidate {
            class: known.class.clone(),
            mode: known.mode.to_string(),
            prior: Some(Prior {
                low: known.prior.0,
                median: known.prior.1,
                high: known.prior.2,
            }),
            derived: known.derived,
            cache_share: known.cache_share,
        })
        .collect();
    let observed: BTreeSet<(&str, &str)> = served
        .iter()
        .filter(|usage| usage.class != OTHER_CLASS)
        .map(|usage| (usage.class.as_str(), usage.mode.as_str()))
        .collect();
    for (class, mode) in observed {
        if !series.iter().any(|known| known.class == class && known.mode == mode) {
            series.push(Candidate {
                class: class.to_string(),
                mode: mode.to_string(),
                prior: None,
                derived: false,
                cache_share: None,
            });
        }
    }
    let weights = priors.meter_weights_in_force(choice.provider, window, today);
    let mut rows = Vec::new();
    for Candidate {
        class,
        mode,
        prior,
        derived,
        cache_share,
    } in series
    {
        let mixes: Vec<RequestMix> = requests
            .iter()
            .filter(|request| {
                request.account == account_id && request.class == class && request.mode == mode
            })
            .filter_map(|request| request.mix)
            .collect();
        let rescaled = prior.and_then(|prior| rescaled_prior(prior, cache_share, weights, &mixes));
        let prior = rescaled.or(prior);
        let Some(estimate): Option<CapacityEstimate> =
            plan_cost::estimate(prior, readings, served, &class, &mode)
        else {
            continue;
        };
        let worth_month_usd = estimate.k_usd * per_month;
        let state = match estimate.state {
            PlanState::Prior => "prior",
            PlanState::Blended => "blended",
            PlanState::Measured => "measured",
        };
        rows.push(PlanWorthRow {
            account_id: account_id.to_string(),
            account_name: account_name.to_string(),
            provider: choice.provider.to_string(),
            plan: choice.plan.to_string(),
            assumed_tier: choice.assumed_tier,
            mapping_source: choice.source.to_string(),
            model_class: class,
            mode,
            window: window.to_string(),
            plan_price_usd_month: price,
            k_usd: estimate.k_usd,
            k_interval_90_usd: estimate.interval_90,
            state: state.to_string(),
            // A prior-state row whose prior could not be rescaled to the
            // account's cache mix says so (operator decision of 2026-11-23).
            unrescaled: estimate.state == PlanState::Prior && rescaled.is_none(),
            prior_derived: derived,
            observations: estimate.observations,
            worth_month_usd,
            worth_per_dollar: (price > 0.0).then(|| worth_month_usd / price),
        });
    }
    rows
}

/// How long a computed listing is served before it is computed again. The
/// weekly window's `K` moves over hours, and each computation reads every
/// session's usage records.
pub const PLAN_WORTH_TTL: Duration = Duration::from_secs(300);

/// The computed plan-worth listing of each organization, kept for
/// [`PLAN_WORTH_TTL`] (the `plan_worth` of `AppState`). The REST route waits
/// for a computation when the kept listing is stale; the usage summary never
/// waits: it prices with the listing it has and asks for a new one
/// ([`Self::begin_refresh`]).
#[derive(Debug, Default)]
pub struct PlanWorthCache {
    inner: Mutex<CacheInner>,
}

#[derive(Debug, Default)]
struct CacheInner {
    lists: HashMap<String, (Arc<PlanWorthList>, Instant)>,
    /// Organizations whose listing is being computed for the summary.
    refreshing: HashSet<String>,
}

impl PlanWorthCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, CacheInner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `org_id`'s listing when one computed less than `ttl` ago is kept.
    pub fn fresh(&self, org_id: &str, ttl: Duration) -> Option<Arc<PlanWorthList>> {
        let inner = self.lock();
        let (list, at) = inner.lists.get(org_id)?;
        (at.elapsed() < ttl).then(|| Arc::clone(list))
    }

    /// `org_id`'s last listing, however old.
    pub fn latest(&self, org_id: &str) -> Option<Arc<PlanWorthList>> {
        self.lock().lists.get(org_id).map(|(list, _)| Arc::clone(list))
    }

    /// Keep `list` as `org_id`'s listing, computed now.
    pub fn store(&self, org_id: &str, list: PlanWorthList) -> Arc<PlanWorthList> {
        let list = Arc::new(list);
        self.lock()
            .lists
            .insert(org_id.to_string(), (Arc::clone(&list), Instant::now()));
        list
    }

    /// Claim `org_id`'s background refresh: `Some` when none is running, so
    /// the caller starts one and holds the claim until it ends. The claim is
    /// released when it is dropped, so a refresh whose task panics or is
    /// cancelled with its runtime does not keep every later summary from
    /// asking for a new listing.
    pub fn begin_refresh(self: &Arc<Self>, org_id: &str) -> Option<RefreshClaim> {
        self.lock().refreshing.insert(org_id.to_string()).then(|| RefreshClaim {
            cache: Arc::clone(self),
            org_id: org_id.to_string(),
        })
    }
}

/// An organization's claimed background refresh ([`PlanWorthCache::begin_refresh`]),
/// released on drop.
#[derive(Debug)]
pub struct RefreshClaim {
    cache: Arc<PlanWorthCache>,
    org_id: String,
}

impl Drop for RefreshClaim {
    fn drop(&mut self) {
        self.cache.lock().refreshing.remove(&self.org_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::DEFAULT_TENANT_ID;
    use ah_rest_api_contract::{SessionLlmUsageEvent, TokenUsage};
    use std::sync::Arc;

    fn request(account: &str, at_ms: u64, class: &'static str) -> ServedRequest {
        ServedRequest {
            account: account.to_string(),
            at_ms,
            usd: 2.5,
            class,
            mode: "standard",
            mix: None,
        }
    }

    fn priced(
        provider: &str,
        tier: &str,
        served: &[ServedUsage],
        readings: &[WindowReading],
    ) -> Vec<PlanWorthRow> {
        let priors = PlanPriors::builtin().unwrap();
        let table = PriceTable::builtin().unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
        plan_worth_rows(
            &priors,
            &table,
            "acct:a",
            "a",
            provider,
            tier,
            served,
            &[],
            readings,
            today,
        )
    }

    fn series(rows: &[PlanWorthRow]) -> Vec<(String, String, String, bool)> {
        rows.iter()
            .map(|row| {
                (
                    row.model_class.clone(),
                    row.mode.clone(),
                    row.state.clone(),
                    row.unrescaled,
                )
            })
            .collect()
    }

    /// With no traffic and no readings each series with a prior is listed in
    /// the prior state, unrescaled: a Claude plan's Opus and Sonnet (the
    /// Sonnet prior derived from the Opus row), a ChatGPT plan's Sol in both
    /// modes. A bare `max` is Claude Max and an assumed tier; the ChatGPT
    /// labels are assumed until the operator confirms them; other labels are
    /// unpriced.
    #[test]
    fn every_series_with_a_prior_is_listed_and_unpriced_labels_have_no_rows() {
        let max = priced("anthropic", "max", &[], &[]);
        let prior = |class: &str, mode: &str| {
            (
                class.to_string(),
                mode.to_string(),
                "prior".to_string(),
                true,
            )
        };
        assert_eq!(
            series(&max),
            [prior("opus", "standard"), prior("sonnet", "standard")]
        );
        assert!(max.iter().all(|row| row.plan == "claude-max" && row.assumed_tier));
        assert!(
            (max[0].k_usd - 775.0).abs() < 1e-9,
            "Max's weekly median is 775"
        );
        assert!((max[0].worth_month_usd - 775.0 * 30.45 / 7.0).abs() < 1e-6);
        assert!(!max[0].prior_derived && max[1].prior_derived);
        let ultra = priced("anthropic", "max_20x", &[], &[]);
        assert!(ultra.iter().all(|row| row.plan == "claude-ultra" && !row.assumed_tier));
        let plus = priced("openai-chatgpt", "plus", &[], &[]);
        assert_eq!(
            series(&plus),
            [prior("sol", "standard"), prior("sol", "fast")]
        );
        assert!(plus.iter().all(|row| row.assumed_tier && row.provider == "openai"));
        assert!((plus[1].k_usd - 60.0 / 2.5).abs() < 1e-9);
        assert!(priced("anthropic", "team", &[], &[]).is_empty());
        assert!(priced("openai-chatgpt", "team", &[], &[]).is_empty());
        // A Gemini tier has no mapping by evidence yet.
        assert!(priced("google-code-assist", "g1-pro-tier", &[], &[]).is_empty());
    }

    /// A week of readings with one served Opus request per increment, each
    /// moving the window by `usd / k * 100` points: `k` is what the fit
    /// recovers.
    fn measured_week(class: &str, mode: &str, k: f64) -> (Vec<ServedUsage>, Vec<WindowReading>) {
        let hour = 3_600_000_i64;
        let mut served = Vec::new();
        let mut readings = vec![WindowReading {
            at_ms: 0,
            used_percent: 0.0,
            reset_at_ms: Some(7 * 24 * hour),
        }];
        let mut used = 0.0;
        for step in 1..=40_i64 {
            let usd = 2.0 + (step % 3) as f64;
            served.push(ServedUsage {
                at_ms: step * hour - hour / 2,
                usd,
                class: class.to_string(),
                mode: mode.to_string(),
            });
            used += usd / k * 100.0;
            readings.push(WindowReading {
                at_ms: step * hour,
                used_percent: used,
                reset_at_ms: Some(7 * 24 * hour),
            });
        }
        (served, readings)
    }

    /// A series with observations and no prior is listed (Claude's fast mode,
    /// which the priors give no weight), in the measured state and not
    /// unrescaled; a series with a prior and observations moves off the
    /// prior. Traffic of no described class is not a series.
    #[test]
    fn a_series_with_observations_is_listed_and_one_with_neither_is_not() {
        let (served, readings) = measured_week("opus", "fast", 400.0);
        let rows = priced("anthropic", "max_5x", &served, &readings);
        let fast = rows
            .iter()
            .find(|row| row.model_class == "opus" && row.mode == "fast")
            .expect("the observed fast series has a row");
        assert_eq!(fast.state, "measured");
        assert!(!fast.unrescaled && !fast.prior_derived);
        assert!((fast.k_usd - 400.0).abs() / 400.0 < 0.05, "{}", fast.k_usd);
        assert!(fast.observations >= 5);

        let (served, readings) = measured_week("opus", "standard", 400.0);
        let rows = priced("anthropic", "max_5x", &served, &readings);
        let opus = rows.iter().find(|row| row.model_class == "opus").unwrap();
        assert_ne!(opus.state, "prior");
        assert!(!opus.unrescaled);
        assert!(
            opus.k_usd < 775.0,
            "moved toward the measured 400: {}",
            opus.k_usd
        );
        assert!(!rows.iter().any(|row| row.mode == "fast"), "{rows:?}");

        let (served, readings) = measured_week(OTHER_CLASS, "standard", 400.0);
        let rows = priced("anthropic", "max_5x", &served, &readings);
        assert!(rows.iter().all(|row| row.model_class != OTHER_CLASS));
    }

    /// The cache keeps each organization's listing apart, reports it fresh
    /// only within the time it is given, and lets one refresh run at a time.
    #[test]
    fn the_cache_keeps_each_organizations_listing_and_one_refresh() {
        let cache = Arc::new(PlanWorthCache::default());
        let list = |now_ms| PlanWorthList {
            now_ms,
            rows: Vec::new(),
        };
        assert!(cache.latest("org-a").is_none());
        cache.store("org-a", list(1));
        assert_eq!(cache.fresh("org-a", PLAN_WORTH_TTL).unwrap().now_ms, 1);
        assert!(cache.fresh("org-a", Duration::ZERO).is_none());
        assert_eq!(cache.latest("org-a").unwrap().now_ms, 1);
        assert!(cache.latest("org-b").is_none());
        let claim_a = cache.begin_refresh("org-a").expect("no refresh of org-a runs");
        assert!(
            cache.begin_refresh("org-a").is_none(),
            "one refresh at a time"
        );
        let claim_b = cache.begin_refresh("org-b").expect("org-b's is its own");
        drop(claim_a);
        assert!(
            cache.begin_refresh("org-a").is_some(),
            "an ended refresh frees it"
        );
        // A refresh whose task panics releases its claim as it unwinds.
        std::thread::spawn(move || {
            let _claim = claim_b;
            panic!("the refresh task fails");
        })
        .join()
        .expect_err("the refresh panicked");
        assert!(
            cache.begin_refresh("org-b").is_some(),
            "a failed refresh frees it"
        );
    }

    /// Meter weights for Anthropic's weekly window, written as a fit records
    /// them (synthetic: the fleet's are not fitted yet), appended to the
    /// builtin priors, whose rows state their cache shares.
    fn priors_with_weights() -> PlanPriors {
        let text = format!(
            "{}\n{}",
            ah_llm_cost::plan_priors::BUILTIN_PLAN_PRIORS,
            r#"
[[meter_weights]]
provider = "anthropic"
window = "weekly"
effective_from = "2026-11-20"
hypothesis = "H1"
evidence = "synthetic"
fitted_from = "synthetic"
accounts = 6
increments = 2268
input = { weight = 1.0, spread = 0.0 }
output = { weight = 5.0, spread = 0.1 }
cache_read = { weight = 0.01, spread = 0.001 }
cache_creation = { weight = 1.25, spread = 0.05 }
"#
        );
        PlanPriors::from_toml_str(&text).expect("the priors with weights load")
    }

    /// An Opus 5.5 request of `acct:a` with 97% of its input read from the
    /// cache, as the store join builds it.
    fn cache_heavy_request(at_ms: u64) -> ServedRequest {
        let event = SessionLlmUsageEvent {
            usage: Some(Arc::new(TokenUsage {
                input_tokens: Some(1_000),
                cache_read_input_tokens: Some(97_000),
                cache_creation_input_tokens: Some(2_000),
                output_tokens: Some(500),
                ..TokenUsage::default()
            })),
            ..usage_event("acct:a", "claude-opus-5-5", at_ms, 0)
        };
        let table = PriceTable::builtin().unwrap();
        served_request(&ah_llm_usage::usage_record(&event), &table).expect("priced")
    }

    fn rows_with(
        priors: &PlanPriors,
        requests: &[ServedRequest],
        readings: &[WindowReading],
    ) -> Vec<PlanWorthRow> {
        let table = PriceTable::builtin().unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 11, 27).unwrap();
        let served = engine_usage(requests, "acct:a");
        plan_worth_rows(
            priors,
            &table,
            "acct:a",
            "a",
            "anthropic",
            "max_5x",
            &served,
            requests,
            readings,
            today,
        )
    }

    /// With fitted weights, a row's cache share and the account's own Opus
    /// requests, the Opus prior is rescaled to the account's mix (by the
    /// factor the weights give, every percentile alike) and its row is no
    /// longer `unrescaled`; the Sonnet series, which the account was not
    /// served, keeps its prior and the label. Without weights nothing is
    /// rescaled.
    #[test]
    fn a_rescaled_prior_row_is_not_unrescaled_and_the_others_are() {
        let requests = vec![
            cache_heavy_request(1_000_000),
            cache_heavy_request(2_000_000),
        ];
        let priors = priors_with_weights();
        let rows = rows_with(&priors, &requests, &[]);
        let opus = rows.iter().find(|row| row.model_class == "opus").unwrap();
        let sonnet = rows.iter().find(|row| row.model_class == "sonnet").unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 11, 27).unwrap();
        let weights = priors.meter_weights_in_force("anthropic", "weekly", today).unwrap();
        let mixes: Vec<RequestMix> = requests.iter().filter_map(|request| request.mix).collect();
        let factor = mix_rescale(&mixes, weights, 0.92).unwrap();
        // Vacuity guard: the account's mix is far enough from the row's that
        // the factor is not 1.
        assert!(factor > 1.1, "{factor}");
        assert_eq!(opus.state, "prior");
        assert!(!opus.unrescaled, "the rescaled Opus row: {opus:?}");
        assert!((opus.k_usd - 775.0 * factor).abs() < 1e-6, "{}", opus.k_usd);
        let (low, high) = opus.k_interval_90_usd;
        let (prior_low, prior_high) = {
            let mu = 775.0_f64.ln();
            let sigma = (1316.0_f64.ln() - 520.0_f64.ln()) / (2.0 * 1.645);
            ((mu - 1.645 * sigma).exp(), (mu + 1.645 * sigma).exp())
        };
        assert!(
            (low - prior_low * factor).abs() < 1e-6 && (high - prior_high * factor).abs() < 1e-6
        );
        assert_eq!(sonnet.state, "prior");
        assert!(sonnet.unrescaled, "no Sonnet request, no mix: {sonnet:?}");
        assert!((sonnet.k_usd - 775.0).abs() < 1e-9);

        let builtin = PlanPriors::builtin().unwrap();
        let rows = rows_with(&builtin, &requests, &[]);
        assert!(
            rows.iter().all(|row| row.unrescaled),
            "no weights: {rows:?}"
        );
        assert!((rows[0].k_usd - 775.0).abs() < 1e-9);
    }

    /// A row that states no cache share cannot be rescaled, weights or not.
    #[test]
    fn a_row_without_a_cache_share_stays_unrescaled() {
        let text = format!(
            "{}\n{}",
            ah_llm_cost::plan_priors::BUILTIN_PLAN_PRIORS,
            r#"
[[meter_weights]]
provider = "anthropic"
window = "weekly"
effective_from = "2026-11-20"
hypothesis = "H1"
evidence = "synthetic"
fitted_from = "synthetic"
accounts = 6
increments = 2268
input = { weight = 1.0, spread = 0.0 }
output = { weight = 5.0, spread = 0.1 }
cache_read = { weight = 0.01, spread = 0.001 }
cache_creation = { weight = 1.25, spread = 0.05 }
"#
        );
        // The Max rows without their share.
        let text = text.replace(
            "cache_mix = \"as claude-pro\"\ncache_share = 0.92\n",
            "cache_mix = \"as claude-pro\"\n",
        );
        let priors = PlanPriors::from_toml_str(&text).expect("loads");
        let requests = vec![cache_heavy_request(1_000_000)];
        let rows = rows_with(&priors, &requests, &[]);
        let opus = rows.iter().find(|row| row.model_class == "opus").unwrap();
        assert!(
            opus.unrescaled && (opus.k_usd - 775.0).abs() < 1e-9,
            "{opus:?}"
        );
    }

    #[test]
    fn engine_usage_keeps_only_the_account_and_converts_its_fields() {
        let served = vec![
            request("claude:work", 1_000, "opus"),
            request("claude:home", 2_000, "opus"),
            request("claude:work", 3_000, "sol"),
        ];
        let usage = engine_usage(&served, "claude:work");
        assert_eq!(usage.len(), 2);
        assert_eq!(usage[0].at_ms, 1_000);
        assert_eq!(usage[0].class, "opus");
        assert_eq!(usage[0].mode, "standard");
        assert!((usage[1].usd - 2.5).abs() < 1e-12);
        assert!(engine_usage(&served, "claude:none").is_empty());
    }

    /// A usage event of `account` on `model`, completed at `at_ms`, with
    /// `input` uncached input tokens and no account when `account` is empty.
    fn usage_event(account: &str, model: &str, at_ms: u64, input: u64) -> SessionLlmUsageEvent {
        SessionLlmUsageEvent {
            request_id: format!("{account}-{at_ms}").into_bytes(),
            role: b"main".to_vec(),
            model: model.as_bytes().to_vec(),
            usage: Some(Arc::new(TokenUsage {
                input_tokens: Some(input),
                output_tokens: Some(0),
                ..TokenUsage::default()
            })),
            source: b"remote-proxy".to_vec(),
            account: (!account.is_empty()).then(|| account.as_bytes().to_vec()),
            started_at_ms: at_ms - 1_000,
            completed_at_ms: at_ms,
            ..Default::default()
        }
    }

    /// The store join reads the `llm_usage` events of every session of the
    /// organization, in session order, and skips what is not a served request
    /// (another kind, an undecodable payload, no account). A Sonnet request
    /// is its own class; a model in no described class (a Haiku) is kept as
    /// `other`, so its movement is not read as drain.
    #[tokio::test]
    async fn served_requests_reads_every_session_and_keeps_other_classes() {
        let db = Database::open_in_memory().await.expect("database");
        let store = SessionEventStore::for_database(&db, DEFAULT_TENANT_ID);
        let payload = |event: SessionLlmUsageEvent| {
            serde_json::to_string(&ContractEvent::LlmUsage(event)).expect("json")
        };
        store
            .append(
                "sess-a",
                LLM_USAGE_KIND,
                Some(&payload(usage_event(
                    "claude:work",
                    "claude-opus-5-5",
                    1_000_000,
                    1_000_000,
                ))),
            )
            .await
            .expect("append");
        store.append("sess-a", "status", Some("{}")).await.expect("append");
        store
            .append("sess-a", LLM_USAGE_KIND, Some("not a usage record"))
            .await
            .expect("append");
        store
            .append(
                "sess-b",
                LLM_USAGE_KIND,
                Some(&payload(usage_event(
                    "claude:work",
                    "claude-sonnet-5-5",
                    2_000_000,
                    1_000_000,
                ))),
            )
            .await
            .expect("append");
        store
            .append(
                "sess-b",
                LLM_USAGE_KIND,
                Some(&payload(usage_event(
                    "claude:home",
                    "claude-opus-5-5",
                    3_000_000,
                    1_000_000,
                ))),
            )
            .await
            .expect("append");
        store
            .append(
                "sess-b",
                LLM_USAGE_KIND,
                Some(&payload(usage_event(
                    "",
                    "claude-opus-5-5",
                    4_000_000,
                    1_000_000,
                ))),
            )
            .await
            .expect("append");
        store
            .append(
                "sess-b",
                LLM_USAGE_KIND,
                Some(&payload(usage_event(
                    "claude:work",
                    "claude-haiku-4-5",
                    5_000_000,
                    1_000_000,
                ))),
            )
            .await
            .expect("append");

        let served = served_requests(&db, DEFAULT_TENANT_ID).await.expect("join");
        let seen: Vec<(&str, &str, u64)> = served
            .iter()
            .map(|request| (request.account.as_str(), request.class, request.at_ms))
            .collect();
        assert_eq!(
            seen,
            [
                ("claude:work", "opus", 1_000_000),
                ("claude:work", "sonnet", 2_000_000),
                ("claude:home", "opus", 3_000_000),
                ("claude:work", "other", 5_000_000),
            ]
        );
        assert!(served.iter().all(|request| request.usd > 0.0));
    }
}
