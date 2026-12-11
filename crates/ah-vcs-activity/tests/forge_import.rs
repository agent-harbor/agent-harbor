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
//! Tests:
//!
//! - `vam_forge_import_adds_login_and_keys` (GitHub): an unknown email's
//!   sample commit names its account, the account its keys, and the token
//!   its own verified emails, which join the configured author of its
//!   account; the next pass resolves the author's other addresses; nothing
//!   is due again the same day; a 403 with `x-ratelimit-remaining: 0`
//!   silences the forge until its reset; the request bound stops a run; an
//!   import that is off asks nothing.
//! - `vam_forge_import_reads_gitlab_and_stops_at_its_rate_limit_headers`:
//!   GitLab's user search and keys (an `auth` key skipped), and
//!   `RateLimit-Remaining: 0`, which stops the run until the reset.
//! - `vam_forge_import_reads_an_unrecorded_login_and_never_overrides_the_configuration`:
//!   a configured account's login is read with `GET /user/{id}` before its
//!   keys, a key the configuration gives another author is not written, and
//!   a daily refresh that finds nothing new stores nothing.
//! - `vam_forge_import_gives_an_unowned_token_account_to_self`: the token's
//!   account and verified emails, which no author owns, go to `self`; the
//!   summary counts each author and feature written; no `{:?}` shows the
//!   token.
//! - `vam_forge_import_bounds_and_checks_the_forges_answers`: an answer is
//!   read up to 4 MiB, one byte more fails the run unrecorded; a commit
//!   author whose login no account can have is no account.
//! - `vam_forge_import_reaches_other_api_hosts_through_the_environments_proxy`:
//!   an API host that is not loopback is reached through the environment's
//!   proxy (`HTTP_PROXY`), in a child process whose environment names it.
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
//! API either. Two answers leave the documentation on purpose: a commit
//! author with a login no account can have, and an answer padded with JSON
//! whitespace to the 4 MiB the import reads (and one byte past it). In the
//! proxy test the stand-in also serves as the environment's HTTP proxy. The
//! last four tests need no repository: the registry is the real engine's,
//! and the unresolved authors, the import's other input, are given as
//! values. Everything else is real: the importer's HTTP client (reqwest,
//! as in production, pointed at the server by the
//! `forge-import-<forge>-api-url` setting), its token read from a real file,
//! the database writes and the passes that read them.

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_config_types::vcs_activity_metrics::{
    ConfiguredAuthor, ForgeImportEndpoint, TokenReference, VcsActivityMetricsConfig,
};
use ah_local_db::VcsAuthorStore;
use ah_vcs_activity::{
    FeatureKind, ForgeImportSettings, ForgeImporter, ForgeKind, Registry, Source, StopReason,
    UnresolvedAuthor,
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
    /// Targets whose fixture body is padded to a length in bytes.
    padded: Mutex<HashMap<String, usize>>,
    seen: Mutex<Vec<Seen>>,
}

impl Replay {
    fn route(&self, target: &str, fixture: &str) {
        self.routes
            .lock()
            .expect("routes")
            .insert(target.to_string(), fixture.to_string());
    }

    /// [`Self::route`], the fixture's body padded with trailing spaces
    /// (JSON whitespace, <https://www.rfc-editor.org/rfc/rfc8259#section-2>)
    /// to `len` bytes.
    fn route_padded(&self, target: &str, fixture: &str, len: usize) {
        self.route(target, fixture);
        self.padded.lock().expect("padded").insert(target.to_string(), len);
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("seen").clone()
    }

    fn targets(&self) -> Vec<String> {
        self.seen().into_iter().map(|seen| seen.target).collect()
    }

    /// The fixture's response: the status line, the headers up to the blank
    /// line and the body after it, with `{reset}` replaced, padded to
    /// `padded` bytes when given.
    fn respond(&self, fixture: &str, padded: Option<usize>) -> Response {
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
        let mut body: String = lines.collect::<Vec<_>>().join("\n");
        if let Some(len) = padded {
            let pad = len.checked_sub(body.len()).expect("a fixture shorter than its padding");
            body.push_str(&" ".repeat(pad));
        }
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
    let padded = replay.padded.lock().expect("padded").get(&target).copied();
    match fixture {
        Some(fixture) => replay.respond(&fixture, padded),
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
        padded: Mutex::new(HashMap::new()),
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

/// The endpoint of the stand-in at `url`, its token read from the file
/// `token` when one is given.
fn endpoint(url: &str, token: Option<&Path>) -> ForgeImportEndpoint {
    ForgeImportEndpoint {
        api_url: Some(url.to_string()),
        token: token.map(|path| TokenReference::File(path.to_path_buf())),
    }
}

/// The author owning `(kind, value)` in `registry`, and the source that
/// assigned it.
fn owner_of(registry: &Registry, kind: FeatureKind, value: &str) -> Option<(String, Source)> {
    registry
        .owner(kind, value)
        .map(|feature| (feature.author.clone(), feature.source))
}

/// The lookups recorded for `forge` (its host), each as
/// `"<kind> <subject> <outcome>"`.
async fn lookups(world: &World, forge: &str) -> Vec<String> {
    VcsAuthorStore::new(world.db.pool())
        .forge_lookups(forge)
        .await
        .expect("lookups")
        .into_iter()
        .map(|l| format!("{} {} {}", l.kind, l.subject, l.outcome))
        .collect()
}

/// A sample commit id: 40 lowercase hex digits, the form the import checks
/// before it puts one in a URL.
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// An author a pass could not resolve: `email`, first seen in `repo` (its
/// `repo` label) at [`COMMIT`].
fn unknown_author(email: &str, repo: &str, commits: u64) -> UnresolvedAuthor {
    UnresolvedAuthor {
        email: email.to_string(),
        repo: repo.to_string(),
        commit_id: COMMIT.to_string(),
        raw_email: email.to_string(),
        commits,
    }
}

/// Carol's GitHub account, whose login no source records, and a colleague
/// configured with a key GitHub lists under Carol's account (the guide's
/// example fingerprint, key id 79382D0B41C919BA).
const CAROL_AND_COLLEAGUE: &str = "\
[authors.carol]
forge-accounts = [\"github:583231\"]

[authors.colleague]
openpgp-keys = [\"98495F57B1A58A5CEECCCA7379382D0B41C919BA\"]
";

/// The authors [`CAROL_AND_COLLEAGUE`] configures.
fn carol_and_colleague() -> Vec<ConfiguredAuthor> {
    toml::from_str::<VcsActivityMetricsConfig>(CAROL_AND_COLLEAGUE)
        .expect("parse")
        .validate()
        .expect("valid")
        .authors
        .expect("authors")
}

/// The GitHub requests that read the keys of `github:583231` when no source
/// recorded its login, in the order the import sends them, and their
/// fixtures.
const CAROL_KEYS: [(&str, &str); 3] = [
    ("/user/583231", "user-by-id-carol.http"),
    (
        "/users/carol-dev/gpg_keys?per_page=100",
        "gpg-keys-carol.http",
    ),
    (
        "/users/carol-dev/ssh_signing_keys?per_page=100",
        "ssh-signing-keys-carol.http",
    ),
];

/// § "Forge import", "Keys" and "Authors": a configured account whose login
/// no source recorded has it read first (`GET /user/{id}`), then its keys; a
/// key the configuration assigns to another author is not written; and the
/// daily refresh that finds nothing new writes nothing, so it calls for no
/// other pass.
#[tokio::test(flavor = "multi_thread")]
async fn vam_forge_import_reads_an_unrecorded_login_and_never_overrides_the_configuration() {
    let now = unix_now();
    let world = World::new().await;
    let engine = world.engine(|settings| settings.authors = carol_and_colleague());
    let (github, github_url) = stand_in("github", now + 3600).await;
    let (gitlab, gitlab_url) = stand_in("gitlab", now + 3600).await;
    for (target, fixture) in CAROL_KEYS {
        github.route(target, fixture);
    }
    let importer = ForgeImporter::new(
        Arc::clone(&world.db),
        settings(endpoint(&github_url, None), endpoint(&gitlab_url, None)),
    )
    .expect("importer");

    let registry = engine.registry().await.expect("registry");
    let summary = importer.run(&registry, &[], now).await;
    assert_eq!(
        github.targets(),
        CAROL_KEYS.map(|(target, _)| target),
        "the login is read first"
    );
    // Two of the three signing keys: the third is the colleague's.
    assert_eq!(
        (summary.requests(), summary.stored()),
        (3, 2),
        "{summary:?}"
    );
    let registry = engine.registry().await.expect("registry");
    let carol_forge = Some(("carol".to_string(), Source::Forge));
    assert_eq!(
        owner_of(&registry, FeatureKind::OpenpgpKey, "3262EFF25BA0D270"),
        carol_forge
    );
    assert_eq!(
        owner_of(&registry, FeatureKind::SshKey, CAROL_SSH),
        carol_forge
    );
    assert_eq!(
        owner_of(&registry, FeatureKind::OpenpgpKey, "79382D0B41C919BA"),
        Some(("colleague".to_string(), Source::Config))
    );
    assert!(
        registry.shadowed().is_empty(),
        "no forge row names the configured key: {:?}",
        registry.shadowed()
    );

    // Two days on, the keys are due again and answered as before.
    let later = now + 2 * DAY;
    let registry = engine.registry().await.expect("registry");
    let again = importer.run(&registry, &[], later).await;
    assert_eq!(
        (again.requests(), again.stored()),
        (3, 0),
        "{:?}",
        github.targets()
    );
    assert!(gitlab.seen().is_empty(), "nothing of GitLab's to ask");
}

/// § "Forge import", "The user's own verified emails": the token's account
/// and its verified emails, which no author owns, go to `self`, an author
/// the import declares; the account's keys follow. The summary counts the
/// author and each feature written, and no `{:?}` shows the token.
#[tokio::test(flavor = "multi_thread")]
async fn vam_forge_import_gives_an_unowned_token_account_to_self() {
    let now = unix_now();
    let world = World::new().await;
    let engine = world.engine(|_| {});
    let (github, github_url) = stand_in("github", now + 3600).await;
    let (gitlab, gitlab_url) = stand_in("gitlab", now + 3600).await;
    for (target, fixture) in [
        ("/user", "user.http"),
        ("/user/emails?per_page=100", "user-emails.http"),
        ("/users/zah-me/gpg_keys?per_page=100", "gpg-keys-none.http"),
        (
            "/users/zah-me/ssh_signing_keys?per_page=100",
            "ssh-signing-keys-zah.http",
        ),
    ] {
        github.route(target, fixture);
    }
    let token = world.root.join("github-import-token");
    std::fs::write(&token, format!("{TOKEN}\n")).expect("token file");
    let importer = ForgeImporter::new(
        Arc::clone(&world.db),
        settings(
            endpoint(&github_url, Some(token.as_path())),
            endpoint(&gitlab_url, None),
        ),
    )
    .expect("importer");

    let registry = engine.registry().await.expect("registry");
    let summary = importer.run(&registry, &[], now).await;
    // The author, the account, the two verified emails and the SSH key.
    let github_run = summary.forge(ForgeKind::GitHub).expect("github ran");
    assert_eq!(
        (
            github_run.requests,
            github_run.stored,
            github_run.stopped.clone()
        ),
        (4, 5, None),
        "{:?}",
        github.targets()
    );
    assert_eq!(summary.stored(), 5, "{summary:?}");
    let registry = engine.registry().await.expect("registry");
    assert_eq!(
        registry.author("self").map(|author| author.source),
        Some(Source::Forge)
    );
    for (kind, value) in [
        (FeatureKind::ForgeAccount, "github:99"),
        (FeatureKind::Email, "zahary@work.example"),
        (FeatureKind::Email, "z@second.example"),
        (FeatureKind::SshKey, ZAH_SSH),
    ] {
        assert_eq!(
            owner_of(&registry, kind, value),
            Some(("self".to_string(), Source::Forge)),
            "{value}"
        );
    }
    assert_eq!(
        owner_of(&registry, FeatureKind::Email, "unconfirmed@example.net"),
        None,
        "not verified"
    );
    assert!(gitlab.seen().is_empty(), "nothing of GitLab's to ask");
    assert!(
        !format!("{importer:?} {summary:?}").contains(TOKEN),
        "the token is in a `{{:?}}` output"
    );
}

/// The most bytes of an answer the import reads (§ "Forge import", "Bounds
/// and stops": "answers are read up to 4 MiB").
const MAX_ANSWER: usize = 4 * 1024 * 1024;

/// § "Forge import", "Bounds and stops": an answer is read up to 4 MiB; one
/// byte more stops the forge's run as failed (an error naming no email or
/// URL) and is not recorded, so the next run asks again. And an answer is
/// input: a commit author whose login no GitHub account can have (it holds a
/// `/`) is no account, so the email is recorded as having none and nothing
/// is built from the login.
#[tokio::test(flavor = "multi_thread")]
async fn vam_forge_import_bounds_and_checks_the_forges_answers() {
    let now = unix_now();
    let world = World::new().await;
    let engine = world.engine(|_| {});
    let (github, github_url) = stand_in("github", now + 3600).await;
    let (gitlab, gitlab_url) = stand_in("gitlab", now + 3600).await;
    let commit = format!("/repos/acme/widgets/commits/{COMMIT}");
    github.route(&commit, "commit-impossible-login.http");
    let search = "/users?search=erin%40example.org";
    gitlab.route_padded(search, "users-search-erin.http", MAX_ANSWER + 1);
    let unresolved = [
        unknown_author("octo@example.com", "github.com/acme/widgets", 2),
        unknown_author("erin@example.org", "gitlab.com/acme/tools", 1),
    ];
    let importer = ForgeImporter::new(
        Arc::clone(&world.db),
        settings(endpoint(&github_url, None), endpoint(&gitlab_url, None)),
    )
    .expect("importer");

    let registry = engine.registry().await.expect("registry");
    let summary = importer.run(&registry, &unresolved, now).await;
    let github_run = summary.forge(ForgeKind::GitHub).expect("github ran");
    assert_eq!(
        (github_run.stored, github_run.stopped.clone()),
        (0, None),
        "{github_run:?}"
    );
    assert_eq!(github.targets(), vec![commit.clone()]);
    assert_eq!(
        lookups(&world, "github.com").await,
        vec!["email octo@example.com not_found"]
    );
    let gitlab_run = summary.forge(ForgeKind::GitLab).expect("gitlab ran");
    let Some(StopReason::Failed(reason)) = &gitlab_run.stopped else {
        panic!("one byte over the bound is read: {gitlab_run:?}");
    };
    assert!(
        !reason.contains("erin") && !reason.contains(&gitlab_url),
        "{reason}"
    );
    assert_eq!((gitlab_run.requests, gitlab_run.stored), (1, 0));
    assert!(lookups(&world, "gitlab.com").await.is_empty());

    // The next run asks again, answered with exactly 4 MiB.
    gitlab.route_padded(search, "users-search-erin.http", MAX_ANSWER);
    let registry = engine.registry().await.expect("registry");
    let summary = importer.run(&registry, &unresolved, now + 60).await;
    let gitlab_run = summary.forge(ForgeKind::GitLab).expect("gitlab ran");
    assert_eq!(gitlab_run.stopped, None, "{gitlab_run:?}");
    let registry = engine.registry().await.expect("registry");
    assert_eq!(
        owner_of(&registry, FeatureKind::Email, "erin@example.org"),
        Some(("erin".to_string(), Source::Forge))
    );
    assert_eq!(
        owner_of(&registry, FeatureKind::Email, "octo@example.com"),
        None
    );
    assert_eq!(github.targets(), vec![commit], "not asked again yet");
}

/// The variable that makes
/// [`vam_forge_import_reaches_other_api_hosts_through_the_environments_proxy`]
/// the child process it starts.
const PROXY_CHILD: &str = "AH_VAM_FORGE_IMPORT_PROXY_CHILD";

/// The child's API URL for both forges: `0.0.0.0` (the unspecified address,
/// which is not loopback) on port 1, where nothing listens. Through the
/// proxy no request goes to it; a direct one is refused without leaving the
/// host.
const NOT_LOOPBACK: &str = "http://0.0.0.0:1";

/// An API host that is not loopback (`api.github.com` in production) is
/// reached through the environment's proxy (`HTTP_PROXY` for an `http://`
/// URL); only a loopback API (a local proxy, the other tests' stand-in)
/// bypasses it. The stand-in serves as the proxy, and the import runs in a
/// child process whose environment names it: this test binary, re-run as
/// this test, so no test changes its own process's environment.
#[tokio::test(flavor = "multi_thread")]
async fn vam_forge_import_reaches_other_api_hosts_through_the_environments_proxy() {
    if std::env::var_os(PROXY_CHILD).is_some() {
        // The child: Carol's keys, from an API that is not loopback.
        let world = World::new().await;
        let engine = world.engine(|settings| settings.authors = carol_and_colleague());
        let importer = ForgeImporter::new(
            Arc::clone(&world.db),
            settings(endpoint(NOT_LOOPBACK, None), endpoint(NOT_LOOPBACK, None)),
        )
        .expect("importer");
        let registry = engine.registry().await.expect("registry");
        let summary = importer.run(&registry, &[], unix_now()).await;
        let github_run = summary.forge(ForgeKind::GitHub).expect("github ran");
        assert_eq!(
            (github_run.requests, github_run.stopped.clone()),
            (3, None),
            "{github_run:?}"
        );
        return;
    }
    let (proxy, proxy_url) = stand_in("github", unix_now() + 3600).await;
    for (target, fixture) in CAROL_KEYS {
        proxy.route(target, fixture);
    }
    let mut child = tokio::process::Command::new(std::env::current_exe().expect("test binary"));
    child
        .args([
            "vam_forge_import_reaches_other_api_hosts_through_the_environments_proxy",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(PROXY_CHILD, "1")
        .envs([("HTTP_PROXY", &proxy_url), ("http_proxy", &proxy_url)]);
    for name in [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
        "REQUEST_METHOD",
    ] {
        child.env_remove(name);
    }
    let output = child.output().await.expect("run the child");
    assert!(
        output.status.success(),
        "the child failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        proxy.targets(),
        CAROL_KEYS.map(|(target, _)| target),
        "the child's requests went through the proxy"
    );
}
