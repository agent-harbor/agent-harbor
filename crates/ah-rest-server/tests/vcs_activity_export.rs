// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M2 verification of the VCS activity metrics export
//! (`specs/VCS-Activity-Metrics.md` VAM-AREQ7, § "Series", § "Where the
//! series are exported" and § "Privacy and export controls"):
//!
//! * nothing is recorded by default (counting off), nor with counting on and
//!   `export` left at its default (`[]`), and the consumer never writes the
//!   badge ledger, with export on or off;
//! * with `export = ["otlp"]`, an OTLP collector receives exactly the series
//!   of the local report (`ah vcs-activity show --format json`, rendered by
//!   the same `render_json`), recorded again every `refresh-interval`, under
//!   the daemon's `service.instance.id`;
//! * a pair whose label the scrubber would change is not exported, and is
//!   counted in `ah_vcs_activity_series_dropped`.
//!
//! The production path: the real repository state fetcher with its rounds
//! run one at a time, a real SQLite database migrated by `ah-local-db`, the
//! real consumer (`VcsActivityConsumer`, its timers included in the refresh
//! test), and the real `ah-otel` exporter over HTTP.
//!
//! # Stand-ins
//!
//! * The collector is `ah_otel::test_support::OtlpHttpReceiver`, an
//!   in-process OTLP/HTTP server: the assertions are on what a collector
//!   receives, and no real collector may be reached. It speaks the real OTLP
//!   wire contract; nothing in the exporter is stubbed.
//! * The forges are local bare repositories reached through `insteadOf` in
//!   the fetcher's private global Git configuration
//!   (`https://forge.test/acme/<repo>.git`), so no network is used.
//! * The scrubber test gives the daemon's emitter a shield with a known
//!   value (`KnownValueScanner`), because no real author email matches the
//!   built-in secret patterns; that is the input under test.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::telemetry::OtelConfig;
use ah_config_types::vcs_activity_metrics::ExportSurface;
use ah_local_db::{Database, PoolConfig};
use ah_otel::test_support::OtlpHttpReceiver;
use ah_otel::{
    ContentPolicy, ExportPipeline, ExporterSettings, KnownValueScanner, TelemetryEmitter,
    TelemetryShield,
};
use ah_process_output::ReliableOutput;
use ah_repository_fetcher::{
    DaemonMirrors, FetcherConfig, FetcherService, FetcherSettings, MirrorFilter, RepositoryFetcher,
    RoundReport,
};
use ah_rest_server::repository_fetcher::ServerRepositorySet;
use ah_rest_server::vcs_activity_consumer::VcsActivityConsumer;
use ah_vcs_activity::EngineSettings;
use ah_vcs_activity::report::render_json;

const ORG: &str = "default";
const DAY: u64 = 86_400;
const INSTANCE: &str = "0123456789abcdef0123456789abcdef";

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs()
}

/// The test's forge: a private home and global Git configuration routing
/// `https://forge.test/acme/<repo>.git` to local bare repositories.
struct Forge {
    root: PathBuf,
    home: PathBuf,
    global: PathBuf,
}

impl Forge {
    fn new(root: &Path) -> Self {
        let home = root.join("home");
        std::fs::create_dir_all(&home).expect("home");
        let global = home.join("gitconfig");
        std::fs::write(&global, "[protocol \"file\"]\n\tallow = always\n").expect("gitconfig");
        Self {
            root: root.to_path_buf(),
            home,
            global,
        }
    }

    fn url(repo: &str) -> String {
        format!("https://forge.test/acme/{repo}.git")
    }

    fn git_at(&self, dir: &Path, args: &[&str], at: Option<(&str, u64)>) -> String {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_CONFIG_COUNT")
            .env("GIT_CONFIG_GLOBAL", &self.global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
        if let Some((email, at)) = at {
            let date = format!("@{at} +0000");
            for (name, value) in [
                ("GIT_AUTHOR_NAME", "Author"),
                ("GIT_COMMITTER_NAME", "Author"),
                ("GIT_AUTHOR_EMAIL", email),
                ("GIT_COMMITTER_EMAIL", email),
                ("GIT_AUTHOR_DATE", &date),
                ("GIT_COMMITTER_DATE", &date),
            ] {
                command.env(name, value);
            }
        }
        let output = command.reliable_output().expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        self.git_at(dir, args, None)
    }

    /// A forge repository `repo` and its working clone; answers the clone.
    fn repository(&self, repo: &str) -> PathBuf {
        let bare = self.root.join(format!("forge/{repo}.git"));
        std::fs::create_dir_all(&bare).expect("mkdir");
        self.git(&bare, &["init", "-q", "--bare", "-b", "main"]);
        self.git(&bare, &["config", "uploadpack.allowFilter", "true"]);
        self.git(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        self.git(
            &self.root,
            &[
                "config",
                "--file",
                &self.global.display().to_string(),
                &format!("url.file://{}.insteadOf", bare.display()),
                &Self::url(repo),
            ],
        );
        let work = self.root.join(format!("{repo}-work"));
        std::fs::create_dir_all(&work).expect("mkdir");
        self.git(&work, &["init", "-q", "-b", "main"]);
        self.git(&work, &["remote", "add", "origin", &Self::url(repo)]);
        work
    }

    /// Commit `files` in `work` as `email` at `at` and push `main`.
    fn commit(&self, work: &Path, email: &str, at: u64, message: &str, files: &[(&str, &str)]) {
        for (path, contents) in files {
            let full = work.join(path);
            std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
            std::fs::write(full, contents).expect("write");
        }
        self.git(work, &["add", "-A"]);
        self.git_at(work, &["commit", "-q", "-m", message], Some((email, at)));
        self.git(work, &["push", "-q", "origin", "main"]);
    }
}

/// The fetcher's environment: the forge's home and global configuration.
fn environment(forge: &Forge) -> Arc<Vec<(OsString, OsString)>> {
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| !name.to_string_lossy().starts_with("GIT_"))
        .filter(|(name, _)| name != "HOME" && name != "XDG_CONFIG_HOME")
        .collect();
    vars.push(("HOME".into(), forge.home.clone().into()));
    vars.push(("XDG_CONFIG_HOME".into(), forge.home.join(".config").into()));
    vars.push(("GIT_CONFIG_GLOBAL".into(), forge.global.clone().into()));
    vars.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
    Arc::new(vars)
}

/// The daemon under test: database, fetcher service and a forge with two
/// authors' commits in one repository.
struct Daemon {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    service: Arc<FetcherService>,
}

impl Daemon {
    /// A daemon tracking `widget`, committed to by Alice (Rust) and by
    /// `second` (Markdown).
    async fn new(second: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("root");
        let forge = Forge::new(&root);
        let work = forge.repository("widget");
        let now = unix_now();
        forge.commit(
            &work,
            "alice@example.com",
            now - 2 * DAY,
            "one",
            &[("src/a.rs", "1\n2\n")],
        );
        forge.commit(&work, second, now - DAY, "two", &[("README.md", "r\n")]);
        let db = Arc::new(
            Database::open_sqlite_path(&root.join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("database"),
        );
        let mut settings = FetcherSettings::daemon(root.join("scratch"));
        settings.base_environment = Some(environment(&forge));
        settings.low_priority = false;
        let fetcher = Arc::new(RepositoryFetcher::new(
            Arc::clone(&db),
            Arc::new(DaemonMirrors::new(
                root.join("mirrors"),
                MirrorFilter::BlobNone,
            )),
            settings,
        ));
        let source = Arc::new(ServerRepositorySet::new(Arc::clone(&db), None));
        let config = FetcherConfig {
            pass_interval: Duration::from_secs(3600),
            set_refresh: Duration::from_secs(3600),
            low_priority: false,
            ..FetcherConfig::daemon()
        };
        let service = FetcherService::new(Arc::clone(&fetcher), source, config).expect("service");
        let spec = fetcher
            .register_checkout(ORG, &work, "origin", None, None)
            .await
            .expect("register");
        match fetcher.run_round(ORG, &spec.remote_id).await.expect("round") {
            RoundReport::Recorded { recorded, .. } => assert_eq!(
                recorded.record.state,
                ah_local_db::RemoteState::Ok,
                "{recorded:?}"
            ),
            RoundReport::Deferred(reason) => panic!("deferred: {reason}"),
        }
        Self {
            _dir: dir,
            db,
            service,
        }
    }

    fn consumer(
        &self,
        settings: EngineSettings,
        emitter: Option<TelemetryEmitter>,
    ) -> VcsActivityConsumer {
        VcsActivityConsumer::new(Arc::clone(&self.db), Arc::clone(&self.service), settings)
            .expect("consumer")
            .with_otlp(emitter)
    }

    /// Every row of every badge table, rendered, by table.
    async fn badge_tables(&self) -> BTreeMap<String, Vec<String>> {
        use sqlx::Row as _;
        let pool = self.db.pool();
        let tables: Vec<String> = sqlx::query(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE '%badge%' ORDER BY name",
        )
        .fetch_all(pool)
        .await
        .expect("list the badge tables")
        .iter()
        .map(|row| row.get::<String, _>(0))
        .collect();
        assert!(
            tables.iter().any(|t| t == "badge_attributed_commits")
                && tables.iter().any(|t| t == "badge_attributed_prs"),
            "{tables:?}"
        );
        let mut dump = BTreeMap::new();
        for table in tables {
            // Every row rendered by SQLite itself (`quote()` of each column,
            // in rowid order), so any change to any value shows.
            let columns: Vec<String> =
                sqlx::query(&format!("SELECT name FROM pragma_table_info('{table}')"))
                    .fetch_all(pool)
                    .await
                    .expect("columns")
                    .iter()
                    .map(|row| row.get::<String, _>(0))
                    .collect();
            let rendered = columns
                .iter()
                .map(|column| format!("quote(\"{column}\")"))
                .collect::<Vec<_>>()
                .join(" || '|' || ");
            let rows = sqlx::query(&format!("SELECT {rendered} FROM {table} ORDER BY rowid"))
                .fetch_all(pool)
                .await
                .expect("read a badge table");
            dump.insert(
                table,
                rows.iter().map(|row| row.get::<String, _>(0)).collect(),
            );
        }
        dump
    }
}

/// An exporter to `receiver` with the daemon's instance id, as
/// `DaemonTelemetry` installs it (a 50 ms export cycle for the test).
fn pipeline(receiver: &OtlpHttpReceiver) -> Arc<ExportPipeline> {
    let config: OtelConfig = toml::from_str(&format!(
        "enabled = true\nendpoint = \"{}\"\nscheduled_delay_ms = 50\nexport_timeout_ms = 2000",
        receiver.endpoint()
    ))
    .expect("table");
    let settings = ExporterSettings::from_config(&config, |_| None).expect("settings");
    ExportPipeline::start_with_instance_id(settings, Some(INSTANCE.into())).expect("pipeline")
}

fn emitter(pipeline: &Arc<ExportPipeline>, shield: TelemetryShield) -> TelemetryEmitter {
    TelemetryEmitter::new(Arc::clone(pipeline), shield, ContentPolicy::default())
}

fn counting(export: Vec<ExportSurface>) -> EngineSettings {
    EngineSettings {
        enabled: true,
        export,
        ..EngineSettings::default()
    }
}

/// The OTel name of a report series' Prometheus name.
fn otel_name(prometheus: &str) -> &'static str {
    match prometheus {
        "ah_vcs_author_commits" => "ah.vcs.author.commits",
        "ah_vcs_author_lines" => "ah.vcs.author.lines",
        "ah_vcs_author_merges" => "ah.vcs.author.merges",
        other => panic!("not a per-author series: {other}"),
    }
}

/// Every `ah.vcs.*` point the collector holds, latest per series:
/// `(OTel name, attributes) -> value`.
fn received(receiver: &OtlpHttpReceiver) -> BTreeMap<(String, BTreeMap<String, String>), f64> {
    ah_vcs_activity::export::INSTRUMENTS
        .iter()
        .flat_map(|instrument| {
            receiver
                .latest_points(instrument.name)
                .into_iter()
                .map(move |point| ((instrument.name.to_string(), point.attributes), point.value))
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn vam_exports_nothing_by_default_and_never_feeds_the_badge_ledger() {
    let daemon = Daemon::new("bob@example.com").await;
    let receiver = OtlpHttpReceiver::start().await;
    let pipeline = pipeline(&receiver);
    let shield = TelemetryShield::without_session_secrets;
    let badges_before = daemon.badge_tables().await;

    // The default configuration: counting off. Nothing is computed or
    // recorded, though the daemon's exporter is there.
    let defaults = daemon.consumer(
        EngineSettings::default(),
        Some(emitter(&pipeline, shield())),
    );
    assert!(!defaults.exports_otlp());
    let report = defaults.pass().await.expect("pass");
    assert!(report.series.is_empty());
    assert_eq!(defaults.refresh(), None);

    // Counting on, `export` at its default: the local report only.
    let local = daemon.consumer(counting(Vec::new()), Some(emitter(&pipeline, shield())));
    assert!(!local.exports_otlp());
    let report = local.pass().await.expect("pass");
    assert!(!report.series.is_empty(), "counting ran: {report:#?}");
    assert_eq!(local.refresh(), None);
    assert!(pipeline.flush(Duration::from_secs(10)).await);
    assert_eq!(
        pipeline.stats().metric_series,
        0,
        "no instrument was recorded"
    );
    assert!(received(&receiver).is_empty());

    // Export on, but the host has no `[telemetry.otel]` exporter: nothing.
    let unconfigured = daemon.consumer(counting(vec![ExportSurface::Otlp]), None);
    assert!(!unconfigured.exports_otlp());
    unconfigured.pass().await.expect("pass");

    // Export on: the series leave, and the badge ledger is untouched.
    let exporting = daemon.consumer(
        counting(vec![ExportSurface::Otlp]),
        Some(emitter(&pipeline, shield())),
    );
    assert!(exporting.exports_otlp());
    exporting.pass().await.expect("pass");
    assert!(pipeline.flush(Duration::from_secs(10)).await);
    assert!(!received(&receiver).is_empty());
    assert_eq!(daemon.badge_tables().await, badges_before);
}

#[tokio::test(flavor = "multi_thread")]
async fn vam_otlp_series_match_the_local_report() {
    let daemon = Daemon::new("bob@example.com").await;
    let receiver = OtlpHttpReceiver::start().await;
    let pipeline = pipeline(&receiver);
    let mut settings = counting(vec![ExportSurface::Otlp]);
    // Below the configurable floor (5 s), so the test sees several
    // refreshes; the timer is the consumer's own.
    settings.refresh_interval = Duration::from_millis(300);
    let consumer = Arc::new(daemon.consumer(
        settings,
        Some(emitter(
            &pipeline,
            TelemetryShield::without_session_secrets(),
        )),
    ));
    let task = Arc::clone(&consumer).spawn();

    // The first pass's report, as `ah vcs-activity show --format json`
    // prints it from the daemon's database.
    let stored = loop {
        if let Some((_, report)) = ah_local_db::VcsActivityStore::new(daemon.db.pool())
            .report()
            .await
            .expect("report")
        {
            break report;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let report: ah_vcs_activity::Report = serde_json::from_value(stored).expect("a report");
    let shown = render_json(&report, None);
    let series = shown["series"].as_array().expect("series");
    assert!(!series.is_empty(), "{shown:#}");

    // Wait for at least three accepted metric requests carrying the
    // per-author commits: the pass's record and two refreshes.
    let carrying = |receiver: &OtlpHttpReceiver| -> Vec<u64> {
        receiver
            .metrics_requests()
            .iter()
            .flat_map(|request| &request.resource_metrics)
            .flat_map(|r| &r.scope_metrics)
            .flat_map(|s| &s.metrics)
            .filter(|m| m.name == "ah.vcs.author.commits")
            .filter_map(|m| match &m.data {
                Some(ah_otel::proto::tonic::metrics::v1::metric::Data::Gauge(gauge)) => {
                    gauge.data_points.first().map(|p| p.time_unix_nano)
                }
                _ => None,
            })
            .collect()
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while carrying(&receiver).len() < 3 {
        assert!(
            std::time::Instant::now() < deadline,
            "the series were not re-sent: {:?}",
            carrying(&receiver)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    task.abort();
    let times = carrying(&receiver);
    assert!(
        times.windows(2).all(|pair| pair[0] < pair[1]),
        "each re-send is a new sample of the unchanged series: {times:?}"
    );

    // Exactly the report's per-author series, with its values.
    let got = received(&receiver);
    let mut expected: BTreeMap<(String, BTreeMap<String, String>), f64> = BTreeMap::new();
    for series in series {
        let name = otel_name(series["name"].as_str().expect("name"));
        let labels: BTreeMap<String, String> =
            serde_json::from_value(series["labels"].clone()).expect("labels");
        expected.insert(
            (name.to_string(), labels),
            series["value"].as_u64().expect("value") as f64,
        );
    }
    let per_author: BTreeMap<_, _> = got
        .iter()
        .filter(|((name, _), _)| name.starts_with("ah.vcs.author."))
        .map(|(key, value)| (key.clone(), *value))
        .collect();
    assert_eq!(per_author, expected);
    let alice = |window: &str| {
        let labels: BTreeMap<String, String> = [
            ("author", "alice@example.com"),
            ("repo", "forge.test/acme/widget"),
            ("window", window),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        got.get(&("ah.vcs.author.commits".to_string(), labels)).copied()
    };
    assert_eq!(alice("7d"), Some(1.0));

    // The fixed series, as the report states them.
    let fixed = |name: &str, labels: &[(&str, &str)]| {
        let labels: BTreeMap<String, String> =
            labels.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        got.get(&(name.to_string(), labels)).copied()
    };
    assert_eq!(
        fixed(
            "ah.vcs.activity.info",
            &[
                (
                    "counting_rules",
                    &ah_vcs_activity::COUNTING_RULES_VERSION.to_string()
                ),
                ("file_type_map", "1")
            ]
        ),
        Some(1.0)
    );
    assert_eq!(
        fixed("ah.vcs.activity.identity_conflicts", &[]),
        Some(shown["identity_conflicts"].as_u64().expect("conflicts") as f64)
    );
    assert_eq!(
        fixed("ah.vcs.activity.last_pass_timestamp", &[]),
        Some(shown["computed_at"].as_u64().expect("computed_at") as f64)
    );
    assert_eq!(fixed("ah.vcs.activity.series_dropped", &[]), Some(0.0));
    for reason in ["backlog", "blob_unavailable"] {
        assert_eq!(
            fixed("ah.vcs.activity.pending_commits", &[("reason", reason)]),
            Some(shown["pending"][reason].as_u64().expect("pending") as f64)
        );
    }
    assert_eq!(
        got.keys().filter(|(name, _)| name.starts_with("ah.vcs.activity.")).count(),
        8,
        "the eight fixed series"
    );

    // Every request names the daemon's instance.
    for request in receiver.metrics_requests() {
        for resource in &request.resource_metrics {
            let id = resource
                .resource
                .as_ref()
                .and_then(|r| r.attributes.iter().find(|kv| kv.key == "service.instance.id"))
                .and_then(|kv| kv.value.as_ref())
                .and_then(|v| v.value.as_ref());
            assert!(
                matches!(id, Some(ah_otel::proto::tonic::common::v1::any_value::Value::StringValue(id)) if id == INSTANCE),
                "{id:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn vam_a_label_the_scrubber_would_change_drops_its_pair() {
    // A commit email that is, to the shield, a known secret value.
    let secret = "token-0123456789@example.com";
    let daemon = Daemon::new(secret).await;
    let receiver = OtlpHttpReceiver::start().await;
    let pipeline = pipeline(&receiver);
    let scanner = KnownValueScanner::new([(secret.to_string(), "[AH_TKN_0000]".to_string())])
        .expect("scanner");
    let shield = TelemetryShield::ready(vec![Arc::new(scanner)]);
    let consumer = daemon.consumer(
        counting(vec![ExportSurface::Otlp]),
        Some(emitter(&pipeline, shield)),
    );
    let report = consumer.pass().await.expect("pass");
    let secret_series = report
        .series
        .iter()
        .filter(|s| s.labels.get("author").map(String::as_str) == Some(secret))
        .count();
    assert!(secret_series > 0, "{report:#?}");
    assert!(pipeline.flush(Duration::from_secs(10)).await);
    let got = received(&receiver);
    assert!(
        got.keys()
            .all(|(_, labels)| labels.get("author").is_none_or(|a| a == "alice@example.com")),
        "only Alice's pair was exported: {got:?}"
    );
    assert!(
        got.keys().any(
            |(_, labels)| labels.get("author").map(String::as_str) == Some("alice@example.com")
        )
    );
    let dropped: BTreeMap<String, String> = BTreeMap::new();
    assert_eq!(
        got.get(&("ah.vcs.activity.series_dropped".to_string(), dropped)).copied(),
        Some(secret_series as f64)
    );
    let bodies = receiver.raw_metric_bodies().concat();
    assert!(!bodies.windows(secret.len()).any(|w| w == secret.as_bytes()));
    assert!(!bodies.windows(12).any(|w| w == b"[AH_TKN_0000"));
}
