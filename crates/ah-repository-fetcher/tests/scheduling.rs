// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1 stage 2: the scheduler (`specs/Repository-State-Fetcher.md`
//! § "Scheduling, limits, failure and offline"; RSF-AREQ6): one unreachable
//! or slow remote never delays the others; rounds respect `max-concurrent`
//! and `max-per-host`; a hung round is killed at its timeout and backs off
//! exponentially; going offline pauses network rounds without losing the
//! model and without growing backoff, and coming back fetches every overdue
//! remote at once; nudges are coalesced and spaced.
//!
//! # Stand-ins
//!
//! The remotes, checkouts, Git, mirrors and database are real, and the
//! scheduler runs on its own task exactly as the server starts it. Three
//! things stand in for what a test cannot stage otherwise:
//!
//! * the fetcher's Git is a wrapper script: around every `ls-remote` and
//!   `fetch` it records start and end times (the only way to observe how
//!   many rounds ran at once against which host), holds each for 0.3 s so
//!   rounds overlap, and never answers for the one "hung" remote (a remote
//!   whose server accepts the connection and then says nothing), until the
//!   probe timeout kills it with its process group;
//! * the hosts `h1.test` and `h2.test` are local bare repositories reached
//!   through `url.<path>.insteadOf` in the fetcher's private global Git
//!   configuration, so each remote has a host the per-host limit counts by;
//! * the offline remotes are served over smart HTTP by `git http-backend`
//!   behind a loopback front (`ah-rest-server/tests/common/git_http_server.rs`);
//!   "offline" is that server stopped, so the port refuses connections,
//!   which is the connection error an offline machine's rounds get;
//! * the repository set's source is the fixed stand-in of `common`
//!   (`FixedSource`): the server's own source is covered by its tests.

#![cfg(unix)]

mod common;
#[path = "../../ah-rest-server/tests/common/git_http_server.rs"]
mod git_http_server;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_local_db::{RemoteRecord, RemoteState};
use ah_repository_fetcher::{FetcherConfig, FetcherService, NudgeOutcome, SetInputs};
use common::{
    FixedSource, ORG, Remote, TestLog, base_environment, checkout_candidate, configured_fetcher,
    database, epoch_seconds, git, real_git, recording_git, script, unix_now, wait_for,
};
use git_http_server::{GitHttpServer, ServerOptions};

/// A fast scheduler for tests: the production shape with short intervals.
fn test_config() -> FetcherConfig {
    FetcherConfig {
        interval: Duration::from_secs(4),
        dormant_interval: Duration::from_secs(4),
        max_concurrent: 3,
        max_per_host: 2,
        probe_timeout: Duration::from_secs(6),
        fetch_timeout: Duration::from_secs(20),
        max_backoff: Duration::from_secs(60),
        pass_interval: Duration::from_millis(100),
        set_refresh: Duration::from_secs(3600),
        nudge_spacing: Duration::from_secs(1),
        ..FetcherConfig::daemon()
    }
}

/// The wrapper Git of `one_failing_remote_does_not_delay_the_others`
/// (module documentation).
fn timing_git(dir: &Path, log: &Path) -> PathBuf {
    let wrapper = dir.join("timing-git");
    script(
        &wrapper,
        &format!(
            r#"#!/bin/sh
case " $* " in
  *" --get-url "*) exec '{git}' "$@" ;;
  *" ls-remote "*|*" fetch "*) ;;
  *) exec '{git}' "$@" ;;
esac
# A fetch names the mirror's origin; its URL says which host it reaches.
target="$*"
case " $* " in
  *" fetch "*) target=$('{git}' -C "$2" config --get remote.origin.url) ;;
esac
printf 'start %s %s %s\n' "$(date +%s.%N)" "$$" "$target" >> '{log}'
case "$target" in
  *hung.git*) sleep 600 ;;
esac
sleep 0.3
'{git}' "$@"
status=$?
printf 'end %s %s\n' "$(date +%s.%N)" "$$" >> '{log}'
exit $status
"#,
            git = real_git().display(),
            log = log.display()
        ),
    );
    wrapper
}

/// The most network processes that overlapped, overall and per host, from a
/// [`timing_git`] log. A process with no `end` (killed) is taken to run until
/// `killed_after` past its start.
fn max_overlap(log: &Path, killed_after: f64) -> (usize, BTreeMap<String, usize>) {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let mut starts: BTreeMap<String, (f64, String)> = BTreeMap::new();
    let mut intervals: Vec<(f64, f64, String)> = Vec::new();
    for line in text.lines() {
        let mut fields = line.splitn(4, ' ');
        let (kind, time, pid) = (fields.next(), fields.next(), fields.next());
        let (Some(kind), Some(time), Some(pid)) = (kind, time, pid) else {
            continue;
        };
        let time: f64 = time.parse().expect("a time");
        match kind {
            "start" => {
                let args = fields.next().unwrap_or_default();
                let host = if args.contains("/h1/") { "h1" } else { "h2" };
                starts.insert(pid.to_string(), (time, host.to_string()));
            }
            "end" => {
                if let Some((start, host)) = starts.remove(pid) {
                    intervals.push((start, time, host));
                }
            }
            _ => {}
        }
    }
    for (start, host) in starts.into_values() {
        intervals.push((start, start + killed_after, host));
    }
    let mut overall = 0;
    let mut per_host: BTreeMap<String, usize> = BTreeMap::new();
    for (start, _, _) in &intervals {
        let running: Vec<&String> = intervals
            .iter()
            .filter(|(s, e, _)| s <= start && start < e)
            .map(|(_, _, host)| host)
            .collect();
        overall = overall.max(running.len());
        for host in ["h1", "h2"] {
            let count = running.iter().filter(|h| h.as_str() == host).count();
            let entry = per_host.entry(host.to_string()).or_default();
            *entry = (*entry).max(count);
        }
    }
    (overall, per_host)
}

async fn record(fetcher: &ah_repository_fetcher::RepositoryFetcher, id: &str) -> RemoteRecord {
    fetcher.remote(ORG, id).await.expect("read").expect("registered")
}

/// With a remote whose Git hangs, the others are fetched on schedule; the
/// hung round is killed at the probe timeout and backs off exponentially;
/// `max-concurrent` and `max-per-host` are never exceeded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_failing_remote_does_not_delay_the_others() {
    let mut log = TestLog::new("one_failing_remote_does_not_delay_the_others");
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let environment = base_environment(&home, &[]);
    let global = home.join("gitconfig");

    // Six remotes on two hosts; `hung` never answers.
    let names = [
        ("h1", "a"),
        ("h1", "b"),
        ("h1", "c"),
        ("h2", "d"),
        ("h2", "e"),
        ("h2", "hung"),
    ];
    let mut remotes = BTreeMap::new();
    let mut inputs = SetInputs::default();
    for (host, name) in names {
        std::fs::create_dir_all(dir.path().join(host)).expect("host dir");
        let remote = Remote::new(&dir.path().join(host), name);
        let checkout = remote.clone_to(&dir.path().join("ws").join(name));
        let url = format!("https://{host}.test/r/{name}.git");
        git(&checkout, &["remote", "set-url", "origin", &url]);
        inputs.checkouts.push(checkout_candidate(ORG, &checkout, Some(unix_now())));
        remotes.insert(name, (remote, checkout));
    }
    for host in ["h1", "h2"] {
        git(
            dir.path(),
            &[
                "config",
                "--file",
                &global.display().to_string(),
                &format!("url.{}/{host}/.insteadOf", dir.path().display()),
                &format!("https://{host}.test/r/"),
            ],
        );
    }

    let timing = dir.path().join("timing.log");
    let wrapper = timing_git(dir.path(), &timing);
    let config = test_config();
    let db = database(dir.path()).await;
    let fetcher = configured_fetcher(
        db,
        dir.path(),
        environment,
        Some(&wrapper),
        &config,
        Duration::from_secs(86400),
    );
    let source = Arc::new(FixedSource {
        inputs: std::sync::Mutex::new(inputs),
    });
    let service =
        FetcherService::new(Arc::clone(&fetcher), source, config.clone()).expect("service");
    let set = service.refresh_set().await.expect("the set");
    assert_eq!(set.len(), 6, "{set:?}");
    let id_of = |name: &str| {
        let canonical = format!(
            "{}.test/r/{name}",
            if "abc".contains(name) { "h1" } else { "h2" }
        );
        ah_repository_fetcher::RemoteKey::Canonical(canonical).remote_id()
    };
    for member in set.values() {
        // The fetches go to local paths (the insteadOf targets), so the
        // remotes are not network remotes, but they count against the host
        // their canonical form names.
        assert!(member.host.is_some(), "{member:?}");
    }

    let started = Instant::now();
    let task = service.spawn();
    let healthy = ["a", "b", "c", "d", "e"];
    let all_ok = wait_for(Duration::from_secs(20), || {
        let fetcher = Arc::clone(&fetcher);
        let ids: Vec<String> = healthy.iter().map(|name| id_of(name)).collect();
        async move {
            for id in &ids {
                if record(&fetcher, id).await.state != RemoteState::Ok {
                    return None;
                }
            }
            Some(())
        }
    })
    .await;
    let healthy_at = started.elapsed();
    log.record(format_args!("healthy remotes fetched after {healthy_at:?}"));
    assert!(
        all_ok.is_some(),
        "the healthy remotes are fetched (log {})",
        log.path().display()
    );
    let hung = record(&fetcher, &id_of("hung")).await;
    assert_eq!(
        hung.state,
        RemoteState::Pending,
        "the healthy remotes were all fetched before the hung round was killed: {hung:?}"
    );

    // A push to a healthy remote is modelled one interval later, while the
    // hung remote is still failing.
    let (remote_a, _) = &remotes["a"];
    let pushed = remote_a.commit("second");
    remote_a.push("main");
    let a_id = id_of("a");
    let modelled = wait_for(Duration::from_secs(15), || {
        let fetcher = Arc::clone(&fetcher);
        let (a_id, pushed) = (a_id.clone(), pushed.clone());
        async move {
            let branches = fetcher.branches(ORG, &a_id).await.ok()?;
            (branches.get("main") == Some(&pushed)).then_some(())
        }
    })
    .await;
    assert!(modelled.is_some(), "a's push reaches the model on schedule");

    // The hung round is killed at the probe timeout and backs off: interval
    // × 2^(failures-1).
    let hung_id = id_of("hung");
    for failures in 1..=2 {
        let failed = wait_for(Duration::from_secs(30), || {
            let fetcher = Arc::clone(&fetcher);
            let hung_id = hung_id.clone();
            async move {
                let record = record(&fetcher, &hung_id).await;
                (record.consecutive_failures >= failures).then_some(record)
            }
        })
        .await
        .expect("the hung round fails");
        log.record(format_args!("hung after {failures} failures: {failed:?}"));
        assert_eq!(failed.state, RemoteState::TimedOut, "{failed:?}");
        assert!(
            failed.last_error.as_deref().unwrap_or_default().contains("was killed"),
            "{failed:?}"
        );
        let wait = epoch_seconds(failed.next_due_at.as_deref().expect("due"))
            - epoch_seconds(failed.last_attempt_at.as_deref().expect("attempted"));
        let expected = config.interval.as_secs_f64() * f64::from(1_u32 << (failures - 1));
        assert!(
            (wait - expected).abs() < 0.25,
            "backoff after {failures} failures is {wait}s, not {expected}s"
        );
    }
    task.abort();

    let (overall, per_host) = max_overlap(&timing, config.probe_timeout.as_secs_f64());
    log.record(format_args!(
        "overlap: {overall} overall, {per_host:?} per host"
    ));
    assert!(
        overall <= config.max_concurrent,
        "max-concurrent exceeded: {overall}"
    );
    assert!(overall >= 2, "rounds ran concurrently: {overall}");
    for (host, count) in &per_host {
        assert!(
            *count <= config.max_per_host,
            "max-per-host exceeded on {host}: {count}"
        );
    }
}

/// Three due remotes on one host with three free slots: `max-per-host` (2)
/// holds the third round back until one of the first two ends, although
/// `max-concurrent` (3) would admit it. Every remote is still fetched.
///
/// `one_failing_remote_does_not_delay_the_others` spreads six remotes over
/// two hosts with three slots, where the order the scheduler takes due
/// remotes in can keep any host under two rounds, so it does not show the
/// limit holding a round back; here the first pass alone would start three
/// rounds against the one host without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn max_per_host_holds_back_a_third_round_against_one_host() {
    let mut log = TestLog::new("max_per_host_holds_back_a_third_round_against_one_host");
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let environment = base_environment(&home, &[]);
    let global = home.join("gitconfig");
    let host_dir = dir.path().join("h1");
    std::fs::create_dir_all(&host_dir).expect("host dir");
    let mut inputs = SetInputs::default();
    let names = ["a", "b", "c"];
    for name in names {
        let remote = Remote::new(&host_dir, name);
        let checkout = remote.clone_to(&dir.path().join("ws").join(name));
        git(
            &checkout,
            &[
                "remote",
                "set-url",
                "origin",
                &format!("https://h1.test/r/{name}.git"),
            ],
        );
        inputs.checkouts.push(checkout_candidate(ORG, &checkout, Some(unix_now())));
    }
    git(
        dir.path(),
        &[
            "config",
            "--file",
            &global.display().to_string(),
            &format!("url.{}/.insteadOf", host_dir.display()),
            "https://h1.test/r/",
        ],
    );

    let timing = dir.path().join("timing.log");
    let wrapper = timing_git(dir.path(), &timing);
    let config = FetcherConfig {
        // One round each: the next is an hour away.
        interval: Duration::from_secs(3600),
        dormant_interval: Duration::from_secs(3600),
        ..test_config()
    };
    assert_eq!((config.max_concurrent, config.max_per_host), (3, 2));
    let fetcher = configured_fetcher(
        database(dir.path()).await,
        dir.path(),
        environment,
        Some(&wrapper),
        &config,
        Duration::from_secs(86400),
    );
    let source = Arc::new(FixedSource {
        inputs: std::sync::Mutex::new(inputs),
    });
    let service =
        FetcherService::new(Arc::clone(&fetcher), source, config.clone()).expect("service");
    let ids: Vec<String> = names
        .iter()
        .map(|name| {
            ah_repository_fetcher::RemoteKey::Canonical(format!("h1.test/r/{name}")).remote_id()
        })
        .collect();
    let task = service.spawn();
    let fetched = wait_for(Duration::from_secs(20), || {
        let fetcher = Arc::clone(&fetcher);
        let ids = ids.clone();
        async move {
            for id in &ids {
                let record = fetcher.remote(ORG, id).await.ok().flatten()?;
                if record.state != RemoteState::Ok {
                    return None;
                }
            }
            Some(())
        }
    })
    .await;
    task.abort();
    let (overall, per_host) = max_overlap(&timing, config.probe_timeout.as_secs_f64());
    log.record(format_args!(
        "overlap: {overall} overall, {per_host:?} per host"
    ));
    assert!(
        fetched.is_some(),
        "every remote is fetched (log {})",
        log.path().display()
    );
    assert_eq!(
        per_host.get("h1").copied(),
        Some(config.max_per_host),
        "two rounds ran against the host at once, never three (log {})",
        log.path().display()
    );
}

/// Remotes behind a closed loopback port make the fetcher offline; the model
/// keeps the last tips with their `confirmed_at`; offline failures do not
/// grow backoff; when the port serves again every overdue remote is fetched
/// in the next pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_pauses_and_resumes_without_losing_state() {
    let mut log = TestLog::new("offline_pauses_and_resumes_without_losing_state");
    let dir = tempfile::tempdir().expect("tempdir");
    let served = dir.path().join("served");
    std::fs::create_dir_all(&served).expect("served");
    let server = GitHttpServer::start(&served, ServerOptions::default()).expect("serve");
    let port = server.port;
    let mut remotes = Vec::new();
    let mut inputs = SetInputs::default();
    for name in ["a", "b"] {
        let remote = Remote::new(&served, name);
        let checkout = remote.clone_to(&dir.path().join("ws").join(name));
        git(
            &checkout,
            &["remote", "set-url", "origin", &server.url(name)],
        );
        inputs.checkouts.push(checkout_candidate(ORG, &checkout, Some(unix_now())));
        let id =
            ah_repository_fetcher::RemoteKey::Canonical(format!("127.0.0.1/{name}")).remote_id();
        remotes.push((remote, id));
    }
    let attempts = dir.path().join("attempts.log");
    let wrapper = recording_git(dir.path(), &attempts);
    let config = FetcherConfig {
        interval: Duration::from_secs(2),
        dormant_interval: Duration::from_secs(2),
        probe_timeout: Duration::from_secs(5),
        fetch_timeout: Duration::from_secs(20),
        pass_interval: Duration::from_millis(100),
        set_refresh: Duration::from_secs(3600),
        ..FetcherConfig::daemon()
    };
    let db = database(dir.path()).await;
    let fetcher = configured_fetcher(
        db,
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        Some(&wrapper),
        &config,
        Duration::from_secs(86400),
    );
    let source = Arc::new(FixedSource {
        inputs: std::sync::Mutex::new(inputs),
    });
    let service =
        FetcherService::new(Arc::clone(&fetcher), source, config.clone()).expect("service");
    let task = service.spawn();

    let ids: Vec<String> = remotes.iter().map(|(_, id)| id.clone()).collect();
    let online = wait_for(Duration::from_secs(20), || {
        let fetcher = Arc::clone(&fetcher);
        let ids = ids.clone();
        async move {
            let mut records = Vec::new();
            for id in &ids {
                // Not registered until the first pass computes the set.
                let record = fetcher.remote(ORG, id).await.ok().flatten()?;
                if record.state != RemoteState::Ok {
                    return None;
                }
                records.push(record);
            }
            Some(records)
        }
    })
    .await
    .expect("both remotes are fetched while online");
    let mut before = Vec::new();
    for (id, record) in ids.iter().zip(&online) {
        before.push((
            fetcher.branches(ORG, id).await.expect("branches"),
            record.clone(),
        ));
    }

    // The port closes: offline.
    drop(server);
    let went_offline = Instant::now();
    assert!(
        wait_for(Duration::from_secs(20), || {
            let offline = service.is_offline();
            async move { offline.then_some(()) }
        })
        .await
        .is_some(),
        "the fetcher notices it is offline (log {})",
        log.path().display()
    );
    let probes_before = common::count_invocations(&attempts, "ls-remote", Some("--symref"));
    // Stay offline for a few intervals.
    tokio::time::sleep(config.interval * 3).await;
    let probes =
        common::count_invocations(&attempts, "ls-remote", Some("--symref")) - probes_before;
    log.record(format_args!(
        "offline for {:?}: {probes} probes",
        went_offline.elapsed()
    ));
    assert!(service.is_offline());
    assert!(
        (1..=4).contains(&probes),
        "one probe per interval while offline, not every remote: {probes}"
    );
    let mut offline_seen = false;
    for ((tips, earlier), id) in before.iter().zip(&ids) {
        let now = record(&fetcher, id).await;
        log.record(format_args!("offline: {now:?}"));
        offline_seen |= now.state == RemoteState::Offline;
        assert_eq!(
            &fetcher.branches(ORG, id).await.expect("branches"),
            tips,
            "the tips are kept"
        );
        assert_eq!(
            now.confirmed_at, earlier.confirmed_at,
            "confirmed_at is kept"
        );
        assert_eq!(
            now.consecutive_failures, 0,
            "offline failures do not count: {now:?}"
        );
        assert_eq!(now.generation, earlier.generation);
    }
    assert!(offline_seen, "a remote's state says offline");

    // Both remotes move while offline; the port serves again.
    let pushed: Vec<String> = remotes
        .iter()
        .map(|(remote, _)| {
            let tip = remote.commit("while-offline");
            remote.push("main");
            tip
        })
        .collect();
    let server = GitHttpServer::start(
        &served,
        ServerOptions {
            port,
            ..ServerOptions::default()
        },
    )
    .expect("serve again on the same port");
    let mut updated_at = Vec::new();
    for ((_, id), tip) in remotes.iter().zip(&pushed) {
        let caught = wait_for(Duration::from_secs(20), || {
            let fetcher = Arc::clone(&fetcher);
            let (id, tip) = (id.clone(), tip.clone());
            async move {
                let branches = fetcher.branches(ORG, &id).await.ok()?;
                (branches.get("main") == Some(&tip)).then(Instant::now)
            }
        })
        .await
        .expect("the remote is fetched once online");
        updated_at.push(caught);
    }
    let spread = updated_at
        .iter()
        .max()
        .expect("two")
        .duration_since(*updated_at.iter().min().expect("two"));
    log.record(format_args!("both remotes caught up {spread:?} apart"));
    assert!(
        spread < config.interval,
        "every overdue remote is fetched in the pass after the probe succeeds, not an interval later: {spread:?}"
    );
    assert!(!service.is_offline());
    for (id, (_, earlier)) in ids.iter().zip(&before) {
        let now = record(&fetcher, id).await;
        assert_eq!(now.state, RemoteState::Ok);
        assert_eq!(now.consecutive_failures, 0);
        assert!(now.confirmed_at > earlier.confirmed_at);
    }
    task.abort();
    drop(server);
}

/// A nudge makes a remote due now and wakes the scheduler: the round runs
/// although the next pass is an hour away; a second nudge within
/// `nudge-spacing` is coalesced; an unknown remote is answered as such; a
/// checkout's nudge reaches the remotes that matter of its repositories.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nudges_wake_the_scheduler_and_are_coalesced() {
    let mut log = TestLog::new("nudges_wake_the_scheduler_and_are_coalesced");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));
    let config = FetcherConfig {
        pass_interval: Duration::from_secs(3600),
        nudge_spacing: Duration::from_secs(2),
        ..test_config()
    };
    let db = database(dir.path()).await;
    let fetcher = configured_fetcher(
        db,
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
        &config,
        Duration::from_secs(86400),
    );
    // The set is empty: the checkout is known only through the nudge, as a
    // session's workspace is before the next set refresh.
    let service = FetcherService::new(
        Arc::clone(&fetcher),
        Arc::new(FixedSource::default()),
        config.clone(),
    )
    .expect("service");
    let task = service.spawn();
    assert!(service.settle(Duration::from_secs(10)).await);

    let outcomes = service
        .request_refresh_for_checkout(ORG, &checkout)
        .await
        .expect("nudge the checkout");
    log.record(format_args!("first nudge: {outcomes:?}"));
    assert_eq!(outcomes.len(), 1, "the checkout's one remote");
    let (id, outcome) = outcomes[0].clone();
    assert_eq!(outcome, NudgeOutcome::Scheduled);
    let first = wait_for(Duration::from_secs(15), || {
        let fetcher = Arc::clone(&fetcher);
        let id = id.clone();
        async move {
            let record = record(&fetcher, &id).await;
            (record.state == RemoteState::Ok).then_some(record)
        }
    })
    .await
    .expect("the nudge runs a round although the next pass is an hour away");
    assert_eq!(first.tier, ah_local_db::RemoteTier::Active);

    // Within the spacing: coalesced, no round.
    assert_eq!(
        service.request_refresh(ORG, &id).await.expect("nudge"),
        NudgeOutcome::Coalesced
    );
    assert_eq!(
        service
            .request_refresh(ORG, "0123456789abcdef0123456789abcdef")
            .await
            .expect("nudge"),
        NudgeOutcome::Unknown
    );
    tokio::time::sleep(config.nudge_spacing).await;
    assert!(service.settle(Duration::from_secs(10)).await);
    let pushed = remote.commit("second");
    remote.push("main");
    assert_eq!(
        service.request_refresh(ORG, &id).await.expect("nudge"),
        NudgeOutcome::Scheduled,
        "after the spacing a nudge schedules again"
    );
    let caught = wait_for(Duration::from_secs(15), || {
        let fetcher = Arc::clone(&fetcher);
        let (id, pushed) = (id.clone(), pushed.clone());
        async move {
            let record = record(&fetcher, &id).await;
            (record.default_tip.as_deref() == Some(pushed.as_str())).then_some(record)
        }
    })
    .await
    .expect("the second nudge's round models the push");
    log.record(format_args!("after the second nudge: {caught:?}"));
    assert_eq!(caught.generation, first.generation + 1);
    task.abort();
}

/// Nudge spacing is kept per remote: nudging another remote in between does
/// not forget a remote's recent nudge, so its second nudge within
/// `nudge-spacing` is still coalesced (§ "Nudges"). The scheduler is not
/// spawned, so no pass starts a round and only the spacing can coalesce.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nudge_spacing_is_kept_per_remote() {
    let mut log = TestLog::new("nudge_spacing_is_kept_per_remote");
    let dir = tempfile::tempdir().expect("tempdir");
    let widget = Remote::new(dir.path(), "widget");
    let gadget = Remote::new(dir.path(), "gadget");
    let checkouts = [
        widget.clone_to(&dir.path().join("ws/widget")),
        gadget.clone_to(&dir.path().join("ws/gadget")),
    ];
    let config = FetcherConfig {
        pass_interval: Duration::from_secs(3600),
        nudge_spacing: Duration::from_secs(3600),
        ..test_config()
    };
    let db = database(dir.path()).await;
    let fetcher = configured_fetcher(
        db,
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
        &config,
        Duration::from_secs(86400),
    );
    let source = FixedSource::default();
    *source.inputs.lock().expect("inputs") = SetInputs {
        checkouts: checkouts
            .iter()
            .map(|checkout| checkout_candidate(ORG, checkout, Some(unix_now())))
            .collect(),
        ..SetInputs::default()
    };
    let service =
        FetcherService::new(Arc::clone(&fetcher), Arc::new(source), config).expect("service");
    let set = service.refresh_set().await.expect("the set");
    let ids: Vec<String> = set.keys().map(|(_, id)| id.clone()).collect();
    assert_eq!(ids.len(), 2, "{set:?}");

    for (id, expected) in [
        (&ids[0], NudgeOutcome::Scheduled),
        (&ids[1], NudgeOutcome::Scheduled),
        (&ids[0], NudgeOutcome::Coalesced),
        (&ids[1], NudgeOutcome::Coalesced),
    ] {
        let outcome = service.request_refresh(ORG, id).await.expect("nudge");
        log.record(format_args!("nudge {id}: {outcome:?}"));
        assert_eq!(outcome, expected, "nudge of {id}");
    }
    assert!(service.is_idle(), "no round started");
}

/// An interest registered through the scheduler is withdrawn by
/// [`FetcherService::release_interest`], which answers whether there was one
/// to withdraw: yes once, then no (§ "Which repositories", "Interests").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn releasing_an_interest_answers_whether_it_was_held() {
    let mut log = TestLog::new("releasing_an_interest_answers_whether_it_was_held");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));
    let config = FetcherConfig {
        pass_interval: Duration::from_secs(3600),
        ..test_config()
    };
    let db = database(dir.path()).await;
    let fetcher = configured_fetcher(
        db,
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
        &config,
        Duration::from_secs(86400),
    );
    let spec = fetcher
        .register_checkout(ORG, &checkout, "origin", None, None)
        .await
        .expect("register the checkout");
    let id = spec.remote_id;
    let service = FetcherService::new(
        Arc::clone(&fetcher),
        Arc::new(FixedSource::default()),
        config,
    )
    .expect("service");
    let interest = service
        .register_interest(ORG, &id, "badges", "pr-1", Duration::from_secs(600))
        .await
        .expect("register the interest");
    log.record(format_args!("interest: {interest:?}"));
    assert_eq!(
        fetcher.live_interests_in(ORG).await.expect("interests").len(),
        1
    );
    assert!(
        service.release_interest(ORG, &id, "badges", "pr-1").await.expect("release"),
        "the interest was held"
    );
    assert!(fetcher.live_interests_in(ORG).await.expect("interests").is_empty());
    assert!(
        !service
            .release_interest(ORG, &id, "badges", "pr-1")
            .await
            .expect("release again"),
        "nothing is left to release"
    );
}

/// A round that could not even start (an internal error: here the mirror's
/// lock file cannot be opened, a directory being in its place) keeps its
/// remote out until its interval passes rather than retrying it every pass,
/// although the remote is still due. The passes are run by hand, so what
/// the second one starts does not depend on time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_round_that_could_not_start_is_not_retried_at_the_next_pass() {
    let mut log = TestLog::new("a_round_that_could_not_start_is_not_retried_at_the_next_pass");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));
    let config = FetcherConfig {
        interval: Duration::from_secs(3600),
        dormant_interval: Duration::from_secs(3600),
        pass_interval: Duration::from_secs(3600),
        ..test_config()
    };
    let db = database(dir.path()).await;
    let fetcher = configured_fetcher(
        db,
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
        &config,
        Duration::from_secs(86400),
    );
    let source = FixedSource::default();
    *source.inputs.lock().expect("inputs") = SetInputs {
        checkouts: vec![checkout_candidate(ORG, &checkout, Some(unix_now()))],
        ..SetInputs::default()
    };
    let service =
        FetcherService::new(Arc::clone(&fetcher), Arc::new(source), config).expect("service");
    let set = service.refresh_set().await.expect("the set");
    let (_, id) = set.keys().next().cloned().expect("the checkout's remote");
    let mut lock = fetcher.mirror(ORG, &id).expect("mirror").path.into_os_string();
    lock.push(".rsf-lock");
    std::fs::create_dir_all(&lock).expect("a directory in place of the lock file");

    let started = service.pass().await.expect("first pass");
    log.record(format_args!("first pass started {started}"));
    assert_eq!(started, 1, "the due remote's round starts");
    assert!(
        service.settle(Duration::from_secs(30)).await,
        "the round ended"
    );
    let model = record(&fetcher, &id).await;
    log.record(format_args!("after the first pass: {model:?}"));
    assert_eq!(
        model.last_attempt_at, None,
        "the round could not run: {model:?}"
    );

    let started = service.pass().await.expect("second pass");
    log.record(format_args!("second pass started {started}"));
    assert_eq!(
        started, 0,
        "the remote is kept out until its interval passes"
    );
    assert!(service.is_idle());
}
