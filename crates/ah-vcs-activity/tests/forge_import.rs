// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M4: the forge import of author features
//! (`specs/VCS-Activity-Metrics.md` VAM-AREQ5, § "Forge import"): an email a
//! pass could not resolve gains its forge account, and the account its
//! public signing keys, so the author's other addresses and signed commits
//! resolve at the next pass; the token's own verified emails join the author
//! who owns its account; and the forges' rate-limit headers (GitHub
//! `x-ratelimit-remaining` / `x-ratelimit-reset`, GitLab `RateLimit-*`) and
//! the per-run request bound stop a run.
//!
//! Fixtures: `common` (module documentation) for the repositories, the real
//! fetcher, the real engine and a real SQLite database; the signatures are
//! the real ones of `tests/registry.rs`, written into the fixture commits'
//! `gpgsig` headers and never verified.
//!
//! # Mocks
//!
//! One stand-in, the justified fake the spec names (§ "Key Integration
//! Tests"): the GitHub and GitLab REST APIs are a local HTTP server (axum on
//! `127.0.0.1`, started in the test process) that replays responses written
//! by hand from the public API documentation, with the documented status
//! lines, rate-limit headers and bodies (`tests/fixtures/forge/*/*.http`, each
//! citing its documentation in its header). The test must run offline, must
//! not depend on a live account or a forge's current data, and must never
//! send anything to a real forge, so no response was recorded from a live
//! API either. Everything else is real: the importer's HTTP client (reqwest,
//! as in production, pointed at the server by the
//! `forge-import-<forge>-api-url` setting), its token read from a real file,
//! the database writes and the passes that read them.

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_config_types::vcs_activity_metrics::{
    ForgeImportEndpoint, TokenReference, VcsActivityMetricsConfig,
};
use ah_local_db::VcsAuthorStore;
use ah_vcs_activity::{
    FeatureKind, ForgeImportSettings, ForgeImporter, ForgeKind, Source, StopReason,
};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use common::{Author, DAY, World, commits, repo, unix_now};

/// An OpenPGP signature by the key with key id 79382D0B41C919BA (the fixture
/// `gpg-keys-carol.http` lists it as Carol's signing subkey).
const OPENPGP_SIGNATURE: &str = "-----BEGIN PGP SIGNATURE-----\n\
    \n\
    iHUEABYKAB0WIQSYSV9XsaWKXO7MynN5OC0LQckZugUCawkChgAKCRB5OC0LQckZ\n\
    uu66AP9O5zk2S6PgeQVxHPMfCl33k0/pG1VrXT8drquU7Z4kfwEAg5c7YEtn2ntA\n\
    U6nZON0CLCEWU+BJ4Hrk2R4kypxgegk=\n\
    =Ome9\n\
    -----END PGP SIGNATURE-----";

/// An SSH signature by the key `ssh-signing-keys-carol.http` lists, whose
/// fingerprint is [`CAROL_SSH`].
const SSH_SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\n\
    U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgvIOQcqLWFfSfONtFELrN8W9gsP\n\
    jAZQdHFIrkVk3B8K8AAAADZ2l0AAAAAAAAAAZzaGE1MTIAAABTAAAAC3NzaC1lZDI1NTE5\n\
    AAAAQNw37LkoT1jUE5Kbmd90GxwyTKzx8VFsgrFgK3sSY9yWzWRYwtEMS7olPZtxbkopx6\n\
    HWZ3HWaKg9o7W8vLiWwQ0=\n\
    -----END SSH SIGNATURE-----";

const CAROL_SSH: &str = "SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM";
/// The fingerprint of the key `ssh-signing-keys-zah.http` lists.
const ZAH_SSH: &str = "SHA256:hsdIhgzNhfetl4dkJm/atThnH/8vLdDv7IcwBByB7Bs";

/// The token the GitHub import reads from its file.
const TOKEN: &str = "test-token-not-a-secret";

const fn who(name: &'static str, email: &'static str) -> Author {
    Author { name, email }
}

/// What the stand-in saw of one request.
#[derive(Debug, Clone)]
struct Seen {
    target: String,
    authorization: Option<String>,
    private_token: Option<String>,
}

/// The stand-in API (module documentation, "Mocks"): routes from a request
/// target (path and query) to a fixture; every other target is a 404.
struct Replay {
    fixtures: PathBuf,
    reset: Mutex<u64>,
    routes: Mutex<HashMap<String, String>>,
    seen: Mutex<Vec<Seen>>,
}

impl Replay {
    fn route(&self, target: &str, fixture: &str) {
        self.routes
            .lock()
            .expect("routes")
            .insert(target.to_string(), fixture.to_string());
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("seen").clone()
    }

    fn targets(&self) -> Vec<String> {
        self.seen().into_iter().map(|seen| seen.target).collect()
    }

    /// The fixture's response: the status line, the headers up to the blank
    /// line and the body after it, with `{reset}` replaced.
    fn respond(&self, fixture: &str) -> Response {
        let text = std::fs::read_to_string(self.fixtures.join(fixture)).expect("fixture");
        let text = text.replace("{reset}", &self.reset.lock().expect("reset").to_string());
        let mut lines = text.lines().skip_while(|line| line.starts_with('#'));
        let status: u16 = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .expect("a status line");
        let mut headers = HeaderMap::new();
        for line in lines.by_ref() {
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(": ").expect("a header");
            headers.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("header name"),
                value.parse().expect("header value"),
            );
        }
        let body: String = lines.collect::<Vec<_>>().join("\n");
        (StatusCode::from_u16(status).expect("status"), headers, body).into_response()
    }
}

async fn replay(State(replay): State<Arc<Replay>>, uri: Uri, headers: HeaderMap) -> Response {
    let target = uri.path_and_query().map(|t| t.as_str().to_string()).unwrap_or_default();
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    replay.seen.lock().expect("seen").push(Seen {
        target: target.clone(),
        authorization: header("authorization"),
        private_token: header("private-token"),
    });
    let fixture = replay.routes.lock().expect("routes").get(&target).cloned();
    match fixture {
        Some(fixture) => replay.respond(&fixture),
        None => (StatusCode::NOT_FOUND, "{\"message\": \"Not Found\"}").into_response(),
    }
}

/// Start a stand-in serving `fixtures/forge/<forge>`; answers it and its
/// base URL.
async fn stand_in(forge: &str, reset: u64) -> (Arc<Replay>, String) {
    let state = Arc::new(Replay {
        fixtures: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/forge")
            .join(forge),
        reset: Mutex::new(reset),
        routes: Mutex::new(HashMap::new()),
        seen: Mutex::new(Vec::new()),
    });
    let app = Router::new().fallback(replay).with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (state, format!("http://{address}"))
}

fn settings(github: ForgeImportEndpoint, gitlab: ForgeImportEndpoint) -> ForgeImportSettings {
    ForgeImportSettings {
        enabled: true,
        github,
        gitlab,
        ..ForgeImportSettings::default()
    }
}

/// The registry's configuration source: the user, with their work email and
/// their GitHub account (the one the token authenticates).
const AUTHORS: &str = "\
[authors.zahary]
display-name = \"Zahary\"
emails = [\"zahary@work.example\"]
forge-accounts = [\"github:99\"]
";

#[tokio::test(flavor = "multi_thread")]
async fn vam_forge_import_adds_login_and_keys() {
    let now = unix_now();
    let mut world = World::new().await;
    let forge = world.forge("acme", "widgets", now - 30 * DAY);
    let file = |n: usize| format!("src/f{n}.rs");
    let carol = who("Carol", "carol@example.com");
    forge.commit(&carol, now - 5 * DAY, "c1", &[(&file(1), Some(b"a\n"))]);
    forge.commit(&carol, now - 4 * DAY, "c2", &[(&file(2), Some(b"b\n"))]);
    forge.commit_signed(
        &who("Carol", "carol@laptop.example"),
        now - 3 * DAY,
        "c3",
        &[(&file(3), Some(b"c\n"))],
        SSH_SIGNATURE,
    );
    forge.commit_signed(
        &who("Carol", "carol@old-box.example"),
        now - 3 * DAY + 60,
        "c4",
        &[(&file(4), Some(b"d\n"))],
        OPENPGP_SIGNATURE,
    );
    forge.commit(
        &who("Dave", "dave@example.com"),
        now - 2 * DAY,
        "d1",
        &[(&file(5), Some(b"e\n"))],
    );
    forge.commit(
        &who("Zahary", "z@second.example"),
        now - DAY,
        "z1",
        &[(&file(6), Some(b"f\n"))],
    );
    forge.push("main");
    world.track(&forge).await;
    let repo = repo(&forge);

    let configured = toml::from_str::<VcsActivityMetricsConfig>(AUTHORS)
        .expect("parse")
        .validate()
        .expect("valid")
        .authors
        .expect("authors");
    let engine = world.engine(|settings| settings.authors = configured);
    let first = engine.pass(now).await.expect("pass");
    assert_eq!(commits(&first, &repo, "carol@example.com", "30d"), Some(2));
    let unresolved = engine.unresolved().await;
    let emails: Vec<&str> = unresolved.iter().map(|u| u.email.as_str()).collect();
    assert_eq!(
        emails,
        vec![
            "carol@example.com",
            "carol@laptop.example",
            "carol@old-box.example",
            "dave@example.com",
            "seed@example.com",
            "z@second.example",
        ]
    );

    let reset = now + 3600;
    let (github, github_url) = stand_in("github", reset).await;
    let (gitlab, gitlab_url) = stand_in("gitlab", reset).await;
    for author in &unresolved {
        let fixture = if author.email == "carol@example.com" {
            "commit-carol.http"
        } else {
            "commit-no-account.http"
        };
        github.route(
            &format!("/repos/acme/widgets/commits/{}", author.commit_id),
            fixture,
        );
    }
    for (target, fixture) in [
        ("/user", "user.http"),
        ("/user/emails?per_page=100", "user-emails.http"),
        ("/users/zah-me/gpg_keys?per_page=100", "gpg-keys-none.http"),
        (
            "/users/zah-me/ssh_signing_keys?per_page=100",
            "ssh-signing-keys-zah.http",
        ),
        (
            "/users/carol-dev/gpg_keys?per_page=100",
            "gpg-keys-carol.http",
        ),
        (
            "/users/carol-dev/ssh_signing_keys?per_page=100",
            "ssh-signing-keys-carol.http",
        ),
    ] {
        github.route(target, fixture);
    }
    let token = world.root.join("github-import-token");
    std::fs::write(&token, format!("{TOKEN}\n")).expect("token file");
    let endpoints = || {
        (
            ForgeImportEndpoint {
                api_url: Some(github_url.clone()),
                token: Some(TokenReference::File(token.clone())),
            },
            ForgeImportEndpoint {
                api_url: Some(gitlab_url.clone()),
                token: None,
            },
        )
    };
    let (gh, gl) = endpoints();
    let importer = ForgeImporter::new(Arc::clone(&world.db), settings(gh, gl)).expect("importer");
    let registry = engine.registry().await.expect("registry");
    let summary = importer.run(&registry, &unresolved, now).await;

    // Self (2), the five unknown emails z@second.example is not among (the
    // self step made it the user's), and two keys requests per account.
    let github_run = summary.forge(ForgeKind::GitHub).expect("github ran");
    assert_eq!(github_run.stopped, None, "{:?}", github.targets());
    assert_eq!(github_run.requests, 11, "{:?}", github.targets());
    assert!(
        !github
            .targets()
            .iter()
            .any(|t| t.contains("commits/") && t.ends_with(&unresolved[5].commit_id)),
        "the email the self step resolved is not asked about"
    );
    assert!(gitlab.seen().is_empty(), "GitLab has nothing to be asked");
    for seen in github.seen() {
        assert!(!seen.target.contains(TOKEN));
        let keys = seen.target.starts_with("/users/");
        let expected = (!keys).then(|| format!("Bearer {TOKEN}"));
        assert_eq!(seen.authorization, expected, "{}", seen.target);
    }

    let registry = engine.registry().await.expect("registry");
    let owner = |kind: FeatureKind, value: &str| {
        registry.owner(kind, value).map(|f| (f.author.clone(), f.source))
    };
    let carol_dev = Some(("carol-dev".to_string(), Source::Forge));
    assert_eq!(owner(FeatureKind::Email, "carol@example.com"), carol_dev);
    assert_eq!(owner(FeatureKind::ForgeAccount, "github:583231"), carol_dev);
    assert_eq!(
        registry
            .owner(FeatureKind::ForgeAccount, "github:583231")
            .and_then(|f| f.display.clone()),
        Some("carol-dev".into())
    );
    assert_eq!(owner(FeatureKind::SshKey, CAROL_SSH), carol_dev);
    assert_eq!(
        owner(FeatureKind::OpenpgpKey, "3262EFF25BA0D270"),
        carol_dev
    );
    assert_eq!(
        owner(FeatureKind::OpenpgpKey, "79382D0B41C919BA"),
        carol_dev
    );
    assert_eq!(
        owner(FeatureKind::OpenpgpKey, "4A595D4C72EE49C7"),
        None,
        "cannot sign"
    );
    assert_eq!(
        owner(FeatureKind::OpenpgpKey, "1111111111111111"),
        None,
        "revoked"
    );
    let carol_author = registry.author("carol-dev").expect("the imported author");
    assert_eq!(
        (carol_author.source, carol_author.display_name.as_deref()),
        (Source::Forge, Some("carol-dev"))
    );
    let zahary_forge = Some(("zahary".to_string(), Source::Forge));
    assert_eq!(owner(FeatureKind::Email, "z@second.example"), zahary_forge);
    assert_eq!(owner(FeatureKind::SshKey, ZAH_SSH), zahary_forge);
    assert_eq!(
        owner(FeatureKind::Email, "zahary@work.example"),
        Some(("zahary".to_string(), Source::Config)),
        "the configuration's feature is not rewritten"
    );
    assert_eq!(owner(FeatureKind::Email, "unconfirmed@example.net"), None);
    assert_eq!(owner(FeatureKind::Email, "dave@example.com"), None);
    let lookups: Vec<(String, String, String)> = VcsAuthorStore::new(world.db.pool())
        .forge_lookups("github.com")
        .await
        .expect("lookups")
        .into_iter()
        .map(|l| (l.kind, l.subject, l.outcome))
        .collect();
    for expected in [
        ("email", "carol@example.com", "found"),
        ("email", "dave@example.com", "not_found"),
        ("keys", "github:583231", "found"),
        ("keys", "github:99", "found"),
        ("self", "", "found"),
    ] {
        let expected = (expected.0.into(), expected.1.into(), expected.2.into());
        assert!(lookups.contains(&expected), "{expected:?} in {lookups:?}");
    }

    // The next pass: Carol's other addresses resolve through her keys.
    let second = engine.pass(now).await.expect("pass");
    assert_eq!(commits(&second, &repo, "carol-dev", "30d"), Some(4));
    assert_eq!(commits(&second, &repo, "zahary", "30d"), Some(1));
    assert_eq!(commits(&second, &repo, "dave@example.com", "30d"), Some(1));
    assert_eq!(commits(&second, &repo, "carol@example.com", "30d"), None);

    // Nothing is due again the same day.
    let before = github.seen().len();
    let again = importer
        .run(
            &engine.registry().await.expect("registry"),
            &engine.unresolved().await,
            now + 60,
        )
        .await;
    assert_eq!(again.requests(), 0, "{:?}", &github.targets()[before..]);

    // Two days on, the self and keys lookups are due; the forge answers the
    // first with its rate limit, which stops the run and silences the forge
    // until the reset time.
    let later = now + 2 * DAY;
    *github.reset.lock().expect("reset") = later + 600;
    github.route("/user", "rate-limited.http");
    let (gh, gl) = endpoints();
    let limited = ForgeImporter::new(Arc::clone(&world.db), settings(gh, gl)).expect("importer");
    let registry = engine.registry().await.expect("registry");
    let unresolved = engine.unresolved().await;
    let before = github.seen().len();
    let summary = limited.run(&registry, &unresolved, later).await;
    let github_run = summary.forge(ForgeKind::GitHub).expect("github ran");
    assert_eq!(github_run.requests, 1, "{:?}", &github.targets()[before..]);
    assert_eq!(
        github_run.stopped,
        Some(StopReason::RateLimited { until: later + 600 })
    );
    let summary = limited.run(&registry, &unresolved, later + 300).await;
    assert_eq!(summary.requests(), 0, "nothing before the reset");
    let self_lookup = VcsAuthorStore::new(world.db.pool())
        .forge_lookups("github.com")
        .await
        .expect("lookups")
        .into_iter()
        .find(|l| l.kind == "self")
        .expect("self");
    assert_eq!(
        self_lookup.looked_up_at, now as i64,
        "a rate-limited lookup is not recorded"
    );

    // The per-run bound: one request, then the run stops.
    github.route("/user", "user.http");
    let (gh, gl) = endpoints();
    let bounded = ForgeImporter::new(
        Arc::clone(&world.db),
        ForgeImportSettings {
            max_requests: 1,
            ..settings(gh, gl)
        },
    )
    .expect("importer");
    let summary = bounded.run(&registry, &unresolved, later).await;
    let github_run = summary.forge(ForgeKind::GitHub).expect("github ran");
    assert_eq!(
        (github_run.requests, github_run.stopped.clone()),
        (1, Some(StopReason::Budget))
    );

    // Off by default: nothing is asked.
    let (gh, gl) = endpoints();
    let off = ForgeImporter::new(
        Arc::clone(&world.db),
        ForgeImportSettings {
            enabled: false,
            ..settings(gh, gl)
        },
    )
    .expect("importer");
    let before = github.seen().len();
    assert!(off.run(&registry, &unresolved, later).await.forges.is_empty());
    assert_eq!(github.seen().len(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn vam_forge_import_reads_gitlab_and_stops_at_its_rate_limit_headers() {
    let now = unix_now();
    let mut world = World::new().await;
    let forge = world.forge_on("gitlab.com", "acme", "tools", now - 30 * DAY);
    let erin = who("Erin", "erin@example.org");
    forge.commit(&erin, now - 5 * DAY, "e1", &[("a.py", Some(b"a\n"))]);
    forge.commit(&erin, now - 4 * DAY, "e2", &[("b.py", Some(b"b\n"))]);
    forge.commit(
        &who("Frank", "frank@example.org"),
        now - 3 * DAY,
        "f1",
        &[("c.py", Some(b"c\n"))],
    );
    forge.push("main");
    world.track(&forge).await;
    let repo = repo(&forge);
    let engine = world.engine(|_| {});
    engine.pass(now).await.expect("pass");
    let unresolved = engine.unresolved().await;

    let reset = now + 3600;
    let (gitlab, gitlab_url) = stand_in("gitlab", reset).await;
    let (github, github_url) = stand_in("github", reset).await;
    for (target, fixture) in [
        ("/users?search=erin%40example.org", "users-search-erin.http"),
        (
            "/users?search=frank%40example.org",
            "users-search-none-last.http",
        ),
        ("/users/4242/gpg_keys?per_page=100", "gpg-keys-erin.http"),
        ("/users/4242/keys?per_page=100", "keys-erin.http"),
    ] {
        gitlab.route(target, fixture);
    }
    let importer = ForgeImporter::new(
        Arc::clone(&world.db),
        settings(
            ForgeImportEndpoint {
                api_url: Some(github_url),
                token: None,
            },
            ForgeImportEndpoint {
                api_url: Some(gitlab_url),
                token: None,
            },
        ),
    )
    .expect("importer");

    // Erin's search, then Frank's, answered with the last request of the
    // quota (RateLimit-Remaining: 0): the run stops there, before the seed
    // author's search and the keys.
    let registry = engine.registry().await.expect("registry");
    let summary = importer.run(&registry, &unresolved, now).await;
    let gitlab_run = summary.forge(ForgeKind::GitLab).expect("gitlab ran");
    assert_eq!(
        gitlab.targets(),
        vec![
            "/users?search=erin%40example.org".to_string(),
            "/users?search=frank%40example.org".to_string()
        ]
    );
    assert_eq!(
        gitlab_run.stopped,
        Some(StopReason::RateLimited { until: reset })
    );
    assert!(github.seen().is_empty(), "nothing of GitHub's to ask");
    assert!(
        gitlab
            .seen()
            .iter()
            .all(|seen| seen.private_token.is_none() && seen.authorization.is_none()),
        "no token configured, none sent"
    );
    let registry = engine.registry().await.expect("registry");
    let erin_forge = Some(("erin".to_string(), Source::Forge));
    let owner = |registry: &ah_vcs_activity::Registry, kind, value: &str| {
        registry.owner(kind, value).map(|f| (f.author.clone(), f.source))
    };
    assert_eq!(
        owner(&registry, FeatureKind::Email, "erin@example.org"),
        erin_forge
    );
    assert_eq!(
        owner(&registry, FeatureKind::ForgeAccount, "gitlab:4242"),
        erin_forge
    );
    assert_eq!(
        owner(&registry, FeatureKind::Email, "frank@example.org"),
        None
    );
    let primary = "E47978E222448638D61A582A1D076CF2CBAB6AB1";
    assert_eq!(
        owner(&registry, FeatureKind::OpenpgpKey, primary),
        None,
        "not yet"
    );

    // Before the reset: nothing is sent.
    assert_eq!(
        importer.run(&registry, &engine.unresolved().await, now + 60).await.requests(),
        0
    );
    assert_eq!(gitlab.seen().len(), 2);

    // After it: the seed author's search (no such user) and Erin's keys.
    let after = reset + 100;
    let summary = importer.run(&registry, &engine.unresolved().await, after).await;
    let gitlab_run = summary.forge(ForgeKind::GitLab).expect("gitlab ran");
    assert_eq!(
        (gitlab_run.requests, gitlab_run.stopped.clone()),
        (3, None),
        "{:?}",
        gitlab.targets()
    );
    let registry = engine.registry().await.expect("registry");
    for key in [primary, "991A520AE3CBECA24B45A5F9DF010A170E3B1475"] {
        assert_eq!(
            owner(&registry, FeatureKind::OpenpgpKey, key),
            erin_forge,
            "{key}"
        );
    }
    assert_eq!(
        owner(
            &registry,
            FeatureKind::SshKey,
            "SHA256:5kvaWuyNcX4R0/HmKFtO7wLe1p9iuWFJZZQ/vu6o2SE"
        ),
        erin_forge
    );
    assert_eq!(
        owner(
            &registry,
            FeatureKind::SshKey,
            "SHA256:g63HUeGmUvT2j0HjJ8bVxniHYg838qZ3LGs7zPYB6RY"
        ),
        None,
        "an auth-only key cannot sign"
    );
    let report = engine.pass(after).await.expect("pass");
    assert_eq!(commits(&report, &repo, "erin", "30d"), Some(2));
    assert_eq!(commits(&report, &repo, "frank@example.org", "30d"), Some(1));
}
