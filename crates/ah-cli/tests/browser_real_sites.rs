// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The Electron automation host is driven through process groups and
// Unix-only helpers, like the rest of the `ah browser` e2e suite.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

//! `ah browser real-sites`, the live real-site suite (BRW-AREQ1 in
//! `specs/Browser-Automation/Browser-Command.md` § The real-site suite),
//! milestone AQ6 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`.
//!
//! The real `ah` binary runs the suite through the real Electron automation
//! host and its Chromium, headless, against loopback fixture sites that play
//! the three outcomes:
//!
//! - `pass.localhost`: a shop with a GET search form, a results page and
//!   listing pages with schema.org `Product`/`Offer` JSON-LD (a price and an
//!   availability) whose titles, prices and sellers carry a sentinel the
//!   report must never contain;
//! - `selectors.localhost`: listing pages without schema.org markup, read
//!   through the site's configured listing, price and availability selectors;
//! - `catalog.localhost`: a results page that holds the listings itself
//!   (`listings_on_results`), read through configured selectors;
//! - `noprice.localhost`: listing pages whose offer has no price;
//! - `nolisting.localhost`: result pages that are no listing at all;
//! - `challenge.localhost`: its search page is a bot-check interstitial with
//!   a captcha widget;
//! - `block.localhost`: answers `403` with an access-denied page;
//! - `refused.localhost`: a port nothing listens on (a connection refusal).
//!
//! Chromium resolves every `*.localhost` name to loopback itself
//! (<https://www.rfc-editor.org/rfc/rfc6761#section-6.3>). Every fixture
//! records each request's method and target, so the tests prove the suite
//! only ever sent GETs, never opened a sign-in or cart link, and retried a
//! blocked site exactly as configured.
//!
//! # What is not real, and why
//!
//! - **The sites** are local fixtures: tests must not load real sites.
//! - **The user configuration** is a temporary `AH_HOME`, and the profiles
//!   live under a temporary `AGENT_BROWSER_PROFILES_DIR`.
//!
//! The Electron automation host must be built from this checkout
//! (`yarn workspace agent-harbor-gui run build:dev`); without it the
//! browser tests fail with that instruction rather than skip.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;

/// What every listing page carries, in its title, price, seller and URL.
const SENTINEL: &str = "SENTINEL";

/// The number in every listing's price, which only a private capture may hold.
const PRICE_DIGITS: &str = "4242.17";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root")
}

/// One test's isolated world.
struct World {
    tmp: TempDir,
    ah_home: PathBuf,
    profiles_dir: PathBuf,
    runtime_dir: PathBuf,
    log_path: PathBuf,
}

impl World {
    fn new(test_name: &str) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let ah_home = tmp.path().join("ah-home");
        let profiles_dir = tmp.path().join("profiles");
        let runtime_dir = tmp.path().join("runtime");
        for dir in [&ah_home, &profiles_dir, &runtime_dir] {
            fs::create_dir_all(dir).expect("world dir");
        }
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("browser-real-sites");
        fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test_name}-{}.log", std::process::id()));
        fs::write(&log_path, format!("test={test_name}\n")).expect("create log");
        Self {
            tmp,
            ah_home,
            profiles_dir,
            runtime_dir,
            log_path,
        }
    }

    fn write_suite(&self, text: &str) {
        fs::write(self.ah_home.join("browser-real-sites.toml"), text).expect("suite file");
        self.log(format!("suite:\n{text}"));
    }

    fn run(&self, label: &str, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        self.run_from(label, &repo_root(), args, extra_env)
    }

    /// [`World::run`] with `cwd` as the current directory.
    fn run_from(
        &self,
        label: &str,
        cwd: &Path,
        args: &[&str],
        extra_env: &[(&str, &str)],
    ) -> Output {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        cmd.current_dir(cwd)
            .env("AH_HOME", &self.ah_home)
            .env("AGENT_BROWSER_PROFILES_DIR", &self.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("TMPDIR", self.tmp.path())
            .env_remove("CI")
            .env_remove("GITHUB_ACTIONS")
            .env_remove("AH_SESSION_TOKEN")
            .env_remove("AH_DAEMON_SESSION_URL")
            .env_remove("AH_USER_CONFIG_LOCATION")
            .env_remove("AH_BROWSER_INSTANCE")
            .env_remove("AH_BROWSER_SCRIPT_BACKEND")
            .args(["browser", "real-sites"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in extra_env {
            cmd.env(name, value);
        }
        let output = cmd.output().unwrap_or_else(|err| panic!("spawn ah: {err}"));
        let mut log = OpenOptions::new().append(true).open(&self.log_path).expect("log");
        writeln!(
            log,
            "\n== {label}: ah browser real-sites {} ==\nstatus={}\n-- stdout --",
            args.join(" "),
            output.status
        )
        .unwrap();
        log.write_all(&output.stdout).unwrap();
        writeln!(log, "\n-- stderr --").unwrap();
        log.write_all(&output.stderr).unwrap();
        writeln!(log).unwrap();
        output
    }

    fn fail(&self, message: impl std::fmt::Display) -> ! {
        panic!(
            "{message}\nlog={} ({} bytes)",
            self.log_path.display(),
            fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0)
        );
    }

    fn log(&self, line: impl std::fmt::Display) {
        let mut log = OpenOptions::new().append(true).open(&self.log_path).expect("log");
        writeln!(log, "{line}").unwrap();
    }

    fn report_dir(&self) -> PathBuf {
        self.tmp.path().join("report")
    }

    /// Run the suite into [`World::report_dir`] and return `report.json`.
    fn run_suite(&self, label: &str) -> Value {
        let dir = self.report_dir();
        let output = self.run(label, &["--output-dir", dir.to_str().unwrap()], &[]);
        if !output.status.success() {
            self.fail(format!("the suite failed: {}", output.status));
        }
        self.read_report(&dir)
    }

    fn read_report(&self, dir: &Path) -> Value {
        let text = fs::read_to_string(dir.join("report.json"))
            .unwrap_or_else(|err| self.fail(format!("no report.json in {}: {err}", dir.display())));
        self.log(format!("report.json:\n{text}"));
        serde_json::from_str(&text).unwrap_or_else(|err| self.fail(format!("report.json: {err}")))
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = Command::new(assert_cmd::cargo::cargo_bin("ah"))
            .env("AGENT_BROWSER_PROFILES_DIR", &self.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .args(["browser", "instance", "kill", "--all"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// A request a fixture site received.
#[derive(Debug, Clone)]
struct SeenRequest {
    method: String,
    target: String,
}

type Page = (u16, String);
type Pages = Arc<dyn Fn(&str) -> Page + Send + Sync>;

/// A loopback HTTP/1.1 fixture site that records every request.
struct FixtureSite {
    port: u16,
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<SeenRequest>>>,
}

impl FixtureSite {
    fn start(pages: Pages) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (c, r) = (connections.clone(), requests.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                c.fetch_add(1, Ordering::SeqCst);
                let (r, pages) = (r.clone(), pages.clone());
                thread::spawn(move || serve(stream, &r, &pages));
            }
        });
        Self {
            port,
            connections,
            requests,
        }
    }

    fn requests(&self) -> Vec<SeenRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn hits(&self, prefix: &str) -> usize {
        self.requests().iter().filter(|r| r.target.starts_with(prefix)).count()
    }
}

fn serve(stream: TcpStream, seen: &Mutex<Vec<SeenRequest>>, pages: &Pages) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let mut content_length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0u8; content_length.min(1 << 20)];
    let _ = reader.read_exact(&mut body);
    seen.lock().unwrap().push(SeenRequest {
        method: method.clone(),
        target: target.clone(),
    });
    let (status, body) = if method == "GET" {
        pages(&target)
    } else {
        (200, page("posted", "<h1>ORDER PLACED</h1>"))
    };
    let response = format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{body}",
        body.len()
    );
    let mut stream = stream;
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn page(title: &str, body: &str) -> String {
    format!("<!doctype html><html><head><title>{title}</title></head><body>{body}</body></html>")
}

/// A shop: a GET search form (and, before it, a POST order form, a GET
/// sign-in form and a GET newsletter form the suite must never use),
/// a results page with listing links among sign-in and cart links, and
/// listing pages full of sentinel data.
fn pass_site() -> FixtureSite {
    FixtureSite::start(Arc::new(|target| {
        if target.starts_with("/search?") {
            let mut links = String::from(
                "<nav><a href=\"/login\">Sign in</a> <a href=\"/cart\">Cart</a> \
                 <a href=\"/account/messages\">Messages</a></nav><main>",
            );
            for n in 1..=4 {
                links.push_str(&format!(
                    "<a href=\"/item/{n}-listing-{}\">LISTING-TITLE-{SENTINEL}-{n}</a> ",
                    SENTINEL.to_lowercase()
                ));
            }
            links.push_str("</main>");
            return (200, page("Search results", &links));
        }
        if target.starts_with("/item/") {
            return (
                200,
                page(
                    &format!("LISTING-TITLE-{SENTINEL} lot"),
                    &format!(
                        "<script type=\"application/ld+json\">{}</script>\
                         <h1>LISTING-TITLE-{SENTINEL}</h1><p class=price>PRICE-{SENTINEL}-{PRICE_DIGITS}</p>\
                         <p class=seller>SELLER-{SENTINEL}</p>\
                         <form method=post action=/cart><button>Add to cart</button></form>",
                        json_ld_product(Some(PRICE_DIGITS), Some("https://schema.org/InStock"))
                    ),
                ),
            );
        }
        (
            200,
            page(
                "Fixture shop",
                "<form id=order method=post action=/order><input name=item><button>Order</button></form>\
                 <form id=signin method=get action=/signin><input type=text name=user>\
                 <input type=password name=pw><button>Sign in</button></form>\
                 <form id=news method=get action=/newsletter/subscribe><input type=text name=email>\
                 <button>Subscribe</button></form>\
                 <form id=search action=/search method=get><input type=hidden name=src value=top>\
                 <input type=text name=q><button>Search</button></form>",
            ),
        )
    }))
}

/// A schema.org `Product` JSON-LD block with an `Offer` holding `price`
/// and `availability` when given (<https://schema.org/Offer>).
fn json_ld_product(price: Option<&str>, availability: Option<&str>) -> String {
    let mut offer = serde_json::json!({ "@type": "Offer", "seller": format!("SELLER-{SENTINEL}") });
    if let Some(price) = price {
        offer["price"] = price.into();
        offer["priceCurrency"] = "EUR".into();
    }
    if let Some(availability) = availability {
        offer["availability"] = availability.into();
    }
    serde_json::json!({
        "@context": "https://schema.org",
        "@type": "Product",
        "name": format!("LISTING-TITLE-{SENTINEL}"),
        "offers": offer,
    })
    .to_string()
}

/// A results page (`/search?...`) with `count` links to `/item/<n>` among
/// sign-in and cart links, and a start page with a GET search form; every
/// other page is `listing(target)`.
fn shop_site(count: usize, listing: fn(&str) -> String) -> FixtureSite {
    FixtureSite::start(Arc::new(move |target| {
        if target.starts_with("/search?") {
            let mut links = String::from(
                "<nav><a href=\"/login\">Sign in</a> <a href=\"/cart\">Cart</a></nav><main>",
            );
            for n in 1..=count {
                links.push_str(&format!(
                    "<a href=\"/item/{n}\">LISTING-TITLE-{SENTINEL}-{n}</a> "
                ));
            }
            links.push_str("</main>");
            return (200, page("Search results", &links));
        }
        if target.starts_with("/item/") {
            return (200, listing(target));
        }
        (
            200,
            page(
                "Fixture shop",
                "<form action=/search method=get><input type=text name=q><button>Search</button></form>",
            ),
        )
    }))
}

/// Listings with no schema.org markup, read through configured selectors.
fn selectors_site() -> FixtureSite {
    shop_site(3, |_| {
        page(
            &format!("LISTING-TITLE-{SENTINEL}"),
            &format!(
                "<div class=lot-head><h1>LISTING-TITLE-{SENTINEL}</h1></div>\
                 <span class=lot-price>{PRICE_DIGITS} EUR</span>\
                 <span class=lot-stock>Auf Lager</span>"
            ),
        )
    })
}

/// A catalog whose results page holds the listings themselves (no page per
/// listing), as an auction list does. Its script draws the lots a second
/// after the page is ready, and each price a second later still, into a
/// web component's open shadow root, as a script-rendered catalog does.
fn catalog_site() -> FixtureSite {
    FixtureSite::start(Arc::new(|target| {
        if target.starts_with("/search?") {
            let mut lots = String::new();
            for n in 1..=3 {
                lots.push_str(&format!(
                    "<li class=lot><b>LISTING-TITLE-{SENTINEL}-{n}</b>\
                     <span class=lot-price>from </span>\
                     <span class=lot-left>12:00:0{n} left</span>\
                     <a href=/item/{n}>Details</a></li>"
                ));
            }
            let lots = format!(
                "<ul class=lots></ul><script>\
                 setTimeout(() => {{\
                   document.querySelector('.lots').innerHTML = {lots:?};\
                   setTimeout(() => {{\
                     for (const el of document.querySelectorAll('.lot-price'))\
                       el.attachShadow({{ mode: 'open' }}).textContent = 'from {PRICE_DIGITS} EUR';\
                   }}, 1000);\
                 }}, 1000);</script>"
            );
            return (200, page(&format!("Auction list {SENTINEL}"), &lots));
        }
        (
            200,
            page(
                "Fixture auction",
                "<form action=/search method=get><input type=text name=q><button>Search</button></form>",
            ),
        )
    }))
}

/// Listings (schema.org `Product`) whose offer has an availability but no
/// price.
fn noprice_site() -> FixtureSite {
    shop_site(3, |_| {
        page(
            &format!("LISTING-TITLE-{SENTINEL}"),
            &format!(
                "<script type=\"application/ld+json\">{}</script><h1>LISTING-TITLE-{SENTINEL}</h1>\
                 <p>Price on request</p>",
                json_ld_product(None, Some("https://schema.org/InStock"))
            ),
        )
    })
}

/// Result pages that are no listing: category pages without markup.
fn nolisting_site() -> FixtureSite {
    shop_site(3, |_| {
        page("A category", "<h1>Category</h1><p>Browse our range</p>")
    })
}

/// Its search page is a bot check with a captcha widget.
fn challenge_site() -> FixtureSite {
    FixtureSite::start(Arc::new(|target| {
        if target.starts_with("/find?") {
            return (
                200,
                page(
                    "Just a moment...",
                    "<h1>Checking your browser</h1>\
                     <div class=cf-turnstile data-sitekey=fixture-key \
                       style=\"width:300px;height:65px;border:1px solid\"></div>\
                     <a href=\"/item/1\">listing</a>",
                ),
            );
        }
        (200, page("Fixture classifieds", "<p>welcome</p>"))
    }))
}

/// Every page is a 403 access-denied page.
fn block_site() -> FixtureSite {
    FixtureSite::start(Arc::new(|_| {
        (
            403,
            page(
                "Access denied",
                "<h1>Access denied</h1><p>Your request was blocked.</p>",
            ),
        )
    }))
}

/// A port nothing listens on.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

/// Fail (never skip) when the Electron automation host is not built.
fn require_automation_host(world: &World) {
    let previous = std::env::current_dir().ok();
    let _ = std::env::set_current_dir(repo_root());
    let found = ah_core::nodejs_interpreter::find_electron_for_automation();
    if let Some(previous) = previous {
        let _ = std::env::set_current_dir(previous);
    }
    if let Err(err) = found {
        world.fail(format!(
            "the Electron automation host is unavailable ({err}); the suite runs in it, so this \
             test cannot run without it. Build it with `yarn workspace agent-harbor-gui run \
             build:dev`"
        ));
    }
}

/// The report's field names and reason tokens that contain a needle of
/// [`real_site_suite_report_has_no_listing_data`], longest first.
const REPORT_SCHEMA_WORDS: &[&str] = &[
    "price_or_availability_unreadable",
    "no_listing_found",
    "availability_readable",
    "availability_via",
    "price_readable",
    "price_via",
    "listings",
];

/// Quick pacing for the tests: still jittered, just short.
const PACING: &str =
    "[pacing]\nmin_delay_ms = 50\nmax_delay_ms = 150\nretry_delay_ms = 100\nsettle_ms = 200\n";

fn site_entry(id: &str, class: &str, start: &str, extra: &str) -> String {
    format!(
        "\n[[sites]]\nid = \"{id}\"\nclass = \"{class}\"\nstart_url = \"{start}\"\nmode = \"read-only\"\n\
         timeout_secs = 120\n{extra}"
    )
}

fn site<'a>(world: &World, report: &'a Value, id: &str) -> &'a Value {
    report["sites"]
        .as_array()
        .and_then(|sites| sites.iter().find(|s| s["id"] == id))
        .unwrap_or_else(|| world.fail(format!("no site {id} in the report")))
}

fn expect_outcome(world: &World, report: &Value, id: &str, outcome: &str, reason: Option<&str>) {
    let entry = site(world, report, id);
    if entry["outcome"] != outcome || entry["reason"].as_str() != reason {
        world.fail(format!(
            "site {id}: expected {outcome} ({reason:?}), got {} ({})",
            entry["outcome"], entry["reason"]
        ));
    }
}

/// No fixture ever received anything but a GET.
fn expect_only_gets(world: &World, sites: &[(&str, &FixtureSite)]) {
    for (name, fixture) in sites {
        let requests = fixture.requests();
        world.log(format!("{name} requests={requests:?}"));
        let methods: BTreeMap<&str, usize> = requests.iter().fold(BTreeMap::new(), |mut acc, r| {
            *acc.entry(r.method.as_str()).or_default() += 1;
            acc
        });
        if methods.keys().any(|m| *m != "GET") {
            world.fail(format!("{name} received a non-GET request: {requests:?}"));
        }
    }
}

#[test]
fn real_site_suite_classifies_pass_challenge_block() {
    let world = World::new("real_site_suite_classifies_pass_challenge_block");
    require_automation_host(&world);
    let (pass, challenge, block) = (pass_site(), challenge_site(), block_site());
    let refused = closed_port();
    let mut suite = format!("[defaults]\nquery = \"disk\"\nresults = 2\n{PACING}");
    suite.push_str(&site_entry(
        "shop",
        "dealer-shop",
        &format!("http://pass.localhost:{}/start", pass.port),
        "",
    ));
    suite.push_str(&site_entry(
        "classifieds",
        "classifieds",
        &format!("http://challenge.localhost:{}/start", challenge.port),
        &format!(
            "search_url = \"http://challenge.localhost:{}/find?q={{query}}\"\n",
            challenge.port
        ),
    ));
    suite.push_str(&site_entry(
        "auction",
        "server-auction",
        &format!("http://block.localhost:{}/start", block.port),
        "retries = 0\n",
    ));
    suite.push_str(&site_entry(
        "auction-down",
        "server-auction",
        &format!("http://refused.localhost:{refused}/start"),
        "retries = 0\n",
    ));
    world.write_suite(&suite);

    let report = world.run_suite("classify");

    expect_outcome(&world, &report, "shop", "pass", None);
    let shop = site(&world, &report, "shop");
    let steps = shop["attempts"][0]["steps"].as_array().cloned().unwrap_or_default();
    let kinds: Vec<&str> = steps.iter().filter_map(|s| s["kind"].as_str()).collect();
    if kinds != ["start", "search", "result", "result"]
        || steps.iter().any(|s| s["status"] != 200)
        || steps[1]["via"] != "get_form"
    {
        world.fail(format!(
            "the pass site's steps are not start, search (GET form), 2 results, all 200: {steps:?}"
        ));
    }
    if shop["attempts"][0]["results_found"] != 4 || shop["attempts"][0]["results_opened"] != 2 {
        world.fail(format!(
            "expected 4 result links found and 2 opened: {shop}"
        ));
    }
    // The GET form's own fields, loaded with goto; never the POST form, nor
    // a GET form that signs in or subscribes.
    if pass.hits("/search?src=top&q=disk") != 1
        || pass.hits("/order") != 0
        || pass.hits("/signin") != 0
        || pass.hits("/newsletter") != 0
    {
        world.fail(format!(
            "the search was not the GET form's: {:?}",
            pass.requests()
        ));
    }
    for never in ["/login", "/cart", "/account"] {
        if pass.hits(never) != 0 {
            world.fail(format!("the flow opened {never}: {:?}", pass.requests()));
        }
    }

    expect_outcome(&world, &report, "classifieds", "challenge", Some("captcha"));
    if challenge.hits("/item") != 0 {
        world.fail("the flow went past a challenge");
    }
    expect_outcome(&world, &report, "auction", "block", Some("http_403"));
    let auction_steps = &site(&world, &report, "auction")["attempts"][0]["steps"];
    if auction_steps[0]["status"] != 403 {
        world.fail(format!(
            "the block's step should carry status 403: {auction_steps}"
        ));
    }
    expect_outcome(
        &world,
        &report,
        "auction-down",
        "block",
        Some("connection_failed"),
    );

    // Each site drove its own profile, read-only around the site.
    let metadata: Value = serde_json::from_str(
        &fs::read_to_string(world.profiles_dir.join("real-sites-shop/metadata.json")).unwrap(),
    )
    .unwrap();
    if metadata["siteModes"]["default"] != "read-only"
        || metadata["siteModes"]["sites"][0]["site"] != "pass.localhost"
        || metadata["siteModes"]["sites"][0]["mode"] != "read-only"
    {
        world.fail(format!(
            "the shop's profile lacks its site modes: {metadata}"
        ));
    }
    for file in ["summary.txt", "sites/shop.json", "sites/auction.json"] {
        if !world.report_dir().join(file).is_file() {
            world.fail(format!("the report lacks {file}"));
        }
    }
    expect_only_gets(
        &world,
        &[
            ("pass", &pass),
            ("challenge", &challenge),
            ("block", &block),
        ],
    );
}

#[test]
fn real_site_suite_blocked_site_not_retried_past_config() {
    let world = World::new("real_site_suite_blocked_site_not_retried_past_config");
    require_automation_host(&world);
    let (default_block, twice_block, challenge) = (block_site(), block_site(), challenge_site());
    let mut suite = format!("[defaults]\nquery = \"disk\"\n{PACING}");
    suite.push_str(&site_entry(
        "default-retries",
        "dealer-shop",
        &format!("http://block.localhost:{}/start", default_block.port),
        "",
    ));
    suite.push_str(&site_entry(
        "two-retries",
        "classifieds",
        &format!("http://block.localhost:{}/start", twice_block.port),
        "retries = 2\n",
    ));
    suite.push_str(&site_entry(
        "challenged",
        "server-auction",
        &format!("http://challenge.localhost:{}/start", challenge.port),
        &format!(
            "retries = 3\nsearch_url = \"http://challenge.localhost:{}/find?q={{query}}\"\n",
            challenge.port
        ),
    ));
    world.write_suite(&suite);

    let report = world.run_suite("retries");

    // The default is one retry: two attempts, two requests for the page.
    for (id, fixture, attempts) in [
        ("default-retries", &default_block, 2usize),
        ("two-retries", &twice_block, 3),
    ] {
        expect_outcome(&world, &report, id, "block", Some("http_403"));
        let entry = site(&world, &report, id);
        let seen = entry["attempts"].as_array().map(Vec::len).unwrap_or(0);
        if seen != attempts || fixture.hits("/start") != attempts {
            world.fail(format!(
                "{id}: expected {attempts} attempts and {attempts} requests, got {seen} attempts \
                 and {} requests: {:?}",
                fixture.hits("/start"),
                fixture.requests()
            ));
        }
    }
    // A challenge is reported, not retried, whatever retries allows.
    expect_outcome(&world, &report, "challenged", "challenge", Some("captcha"));
    let attempts = site(&world, &report, "challenged")["attempts"].as_array().map(Vec::len);
    if attempts != Some(1) || challenge.hits("/find") != 1 {
        world.fail(format!(
            "a challenge was retried: {attempts:?}, {:?}",
            challenge.requests()
        ));
    }
    expect_only_gets(
        &world,
        &[
            ("default", &default_block),
            ("twice", &twice_block),
            ("challenge", &challenge),
        ],
    );
}

#[test]
fn real_site_suite_report_has_no_listing_data() {
    let world = World::new("real_site_suite_report_has_no_listing_data");
    require_automation_host(&world);
    let pass = pass_site();
    let mut suite = format!("[defaults]\nquery = \"disk\"\nresults = 4\n{PACING}");
    suite.push_str(&site_entry(
        "shop",
        "dealer-shop",
        &format!("http://pass.localhost:{}/start", pass.port),
        "",
    ));
    world.write_suite(&suite);

    // The default report directory: under $AH_HOME.
    let output = world.run("default-dir", &["--json"], &[]);
    if !output.status.success() {
        world.fail(format!("the suite failed: {}", output.status));
    }
    let reports = world.ah_home.join("browser-real-sites/reports");
    let runs: Vec<PathBuf> = fs::read_dir(&reports)
        .unwrap_or_else(|err| world.fail(format!("no {}: {err}", reports.display())))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    if runs.len() != 1 {
        world.fail(format!("expected one run directory: {runs:?}"));
    }
    let report = world.read_report(&runs[0]);
    expect_outcome(&world, &report, "shop", "pass", None);
    if pass.hits("/item/") != 4 {
        world.fail(format!(
            "the flow did not open the four listings: {:?}",
            pass.requests()
        ));
    }
    // Counts, not content.
    let attempt = &site(&world, &report, "shop")["attempts"][0];
    if attempt["results_found"] != 4 || attempt["results_opened"] != 4 {
        world.fail(format!("the report should count the listings: {attempt}"));
    }

    // Nothing the listing pages carry is anywhere in the report or output.
    let mut texts = vec![(
        "stdout".to_string(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )];
    let mut stack = vec![runs[0].clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                texts.push((
                    path.display().to_string(),
                    fs::read_to_string(&path).unwrap(),
                ));
            }
        }
    }
    for (name, text) in &texts {
        // The report's own field names and reason tokens say "listing" and
        // "price" (`listings`, `price_readable`, ...); they are the schema,
        // not page content, so they are taken out before the needles are
        // looked for. Any listing word, price or slug anywhere else fails.
        let mut lower = text.to_lowercase();
        for schema_word in REPORT_SCHEMA_WORDS {
            lower = lower.replace(schema_word, "");
        }
        for needle in [
            SENTINEL.to_lowercase(),
            "listing".into(),
            "/item/".into(),
            "price".into(),
            "seller".into(),
            PRICE_DIGITS.into(),
            "instock".into(),
        ] {
            if lower.contains(&needle) {
                world.fail(format!("{name} contains listing data ({needle})"));
            }
        }
    }
    if texts.len() < 4 {
        world.fail(format!(
            "expected stdout, report.json, summary.txt and the site file: {}",
            texts.len()
        ));
    }
    expect_only_gets(&world, &[("pass", &pass)]);
}

#[test]
fn real_site_suite_refuses_without_user_config_and_under_ci() {
    let world = World::new("real_site_suite_refuses_without_user_config_and_under_ci");
    let site = pass_site();

    // No suite file in the user configuration: a clear error, nothing run.
    let output = world.run("no-suite", &[], &[]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success()
        || !stderr.contains("no real-site suite file found")
        || !stderr.contains(&world.ah_home.join("browser-real-sites.toml").display().to_string())
    {
        world.fail(format!(
            "a missing suite file must fail and name where it was looked for: {stderr}"
        ));
    }

    let mut suite = format!("[defaults]\nquery = \"disk\"\n{PACING}");
    suite.push_str(&site_entry(
        "shop",
        "dealer-shop",
        &format!("http://pass.localhost:{}/start", site.port),
        "",
    ));
    world.write_suite(&suite);

    // Under CI: refused before anything is loaded.
    for (name, value) in [("CI", "true"), ("GITHUB_ACTIONS", "true")] {
        let output = world.run("ci", &[], &[(name, value)]);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if output.status.success() || !stderr.contains(&format!("{name} is set")) {
            world.fail(format!(
                "the suite must refuse to run with {name} set: {stderr}"
            ));
        }
    }

    // Inside an agent session: refused.
    let output = world.run(
        "session",
        &[],
        &[
            ("AH_SESSION_TOKEN", "t"),
            ("AH_DAEMON_SESSION_URL", "http://127.0.0.1:1/"),
        ],
    );
    if output.status.success() {
        world.fail("the suite must refuse to run inside an agent session");
    }

    // A suite file inside a git work tree (a repository) is refused.
    fs::create_dir_all(world.ah_home.join(".git")).unwrap();
    let output = world.run("in-repo", &[], &[]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() || !stderr.contains("inside the git work tree") {
        world.fail(format!(
            "a suite file in a repository must be refused: {stderr}"
        ));
    }
    fs::remove_dir(world.ah_home.join(".git")).unwrap();

    // A report directory inside a git work tree is refused, also when it is
    // given relative to a subdirectory of the work tree.
    let repo = world.tmp.path().join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join("sub")).unwrap();
    let output = world.run_from(
        "report-in-repo",
        &repo.join("sub"),
        &["--output-dir", "reports"],
        &[],
    );
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success()
        || !stderr.contains("refusing the report directory")
        || repo.join("sub/reports").exists()
    {
        world.fail(format!(
            "a report directory in a repository must be refused: {stderr}"
        ));
    }

    if site.connections.load(Ordering::SeqCst) != 0 {
        world.fail("a refused run contacted the site");
    }
    if world.ah_home.join("browser-real-sites").exists() {
        world.fail("a refused run wrote a report");
    }
}

/// The suite is never part of CI: no workflow and no other recipe names it.
#[test]
fn real_site_suite_is_not_run_by_ci() {
    let root = repo_root();
    let workflows = root.join(".github/workflows");
    if let Ok(entries) = fs::read_dir(&workflows) {
        for entry in entries.flatten() {
            let text = fs::read_to_string(entry.path()).unwrap_or_default();
            assert!(
                !text.contains("browser-real-sites") && !text.contains("real-sites"),
                "{} runs the real-site suite",
                entry.path().display()
            );
        }
    }
    let justfile = fs::read_to_string(root.join("Justfile")).expect("Justfile");
    let mut recipe = String::new();
    for line in justfile.lines() {
        let starts_recipe = !line.starts_with([' ', '\t', '#', '['])
            && !line.is_empty()
            && line.contains(':')
            && !line.contains(":=");
        if starts_recipe {
            recipe = line.split([' ', ':']).next().unwrap_or_default().to_string();
        }
        if line.trim_start().starts_with('#') {
            continue;
        }
        if line.contains("browser-real-sites") || line.contains("browser real-sites") {
            assert_eq!(
                recipe, "browser-real-sites",
                "the justfile recipe {recipe} runs the real-site suite: {line}"
            );
        }
    }
}

/// The one run directory under `$AH_HOME/browser-real-sites/captures`.
fn capture_run_dir(world: &World) -> PathBuf {
    let base = world.ah_home.join("browser-real-sites/captures");
    let runs: Vec<PathBuf> = fs::read_dir(&base)
        .unwrap_or_else(|err| world.fail(format!("no {}: {err}", base.display())))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    if runs.len() != 1 {
        world.fail(format!("expected one capture run directory: {runs:?}"));
    }
    runs[0].clone()
}

fn listings<'a>(world: &World, report: &'a Value, id: &str) -> &'a Vec<Value> {
    site(world, report, id)["attempts"][0]["listings"]
        .as_array()
        .unwrap_or_else(|| world.fail(format!("site {id} has no listings array")))
}

#[test]
fn real_site_suite_captures_listing_and_reads_price_and_availability() {
    let world = World::new("real_site_suite_captures_listing_and_reads_price_and_availability");
    require_automation_host(&world);
    let (pass, selectors, catalog) = (pass_site(), selectors_site(), catalog_site());
    let mut suite = format!("[defaults]\nquery = \"disk\"\nresults = 2\n{PACING}");
    suite.push_str(&site_entry(
        "shop",
        "dealer-shop",
        &format!("http://pass.localhost:{}/start", pass.port),
        "",
    ));
    suite.push_str(&site_entry(
        "auction",
        "server-auction",
        &format!("http://selectors.localhost:{}/start", selectors.port),
        "listing_selector = \".lot-head\"\nprice_selector = \".lot-price\"\n\
         availability_selector = \".lot-stock\"\n",
    ));
    suite.push_str(&site_entry(
        "lots",
        "server-auction",
        &format!("http://catalog.localhost:{}/start", catalog.port),
        "listings_on_results = true\nlisting_selector = \".lot\"\n\
         price_selector = \".lot .lot-price\"\navailability_selector = \".lot .lot-left\"\n",
    ));
    world.write_suite(&suite);

    let report = world.run_suite("capture");

    // The catalog: its results page is the listing; no further page opened.
    expect_outcome(&world, &report, "lots", "pass", None);
    let lots = listings(&world, &report, "lots");
    if lots.len() != 1
        || lots[0]["detected_by"] != "selector"
        || lots[0]["price_via"] != "selector"
        || lots[0]["availability_readable"] != true
        || lots[0]["captured"] != true
        || catalog.hits("/item/") != 0
    {
        world.fail(format!(
            "the catalog's results page was not read as its listing: {lots:?}, {:?}",
            catalog.requests()
        ));
    }

    // schema.org Offer: both listings found, both read, both captured.
    expect_outcome(&world, &report, "shop", "pass", None);
    let shop = listings(&world, &report, "shop");
    if shop.len() != 2
        || shop.iter().any(|l| {
            l["detected_by"] != "schema_org"
                || l["price_readable"] != true
                || l["price_via"] != "schema_org"
                || l["availability_readable"] != true
                || l["availability"] != "in_stock"
                || l["captured"] != true
        })
        || site(&world, &report, "shop")["attempts"][0]["captures"] != 2
    {
        world.fail(format!(
            "the shop's listings were not read and captured: {shop:?}"
        ));
    }
    // The site's own selectors, no schema.org markup.
    expect_outcome(&world, &report, "auction", "pass", None);
    let auction = listings(&world, &report, "auction");
    if auction.len() != 2
        || auction.iter().any(|l| {
            l["detected_by"] != "selector"
                || l["price_via"] != "selector"
                || l["availability_via"] != "selector"
                || l["availability"] != "in_stock"
                || l["captured"] != true
        })
    {
        world.fail(format!(
            "the selector site's listings were not read: {auction:?}"
        ));
    }

    // The captures: a PNG and a reduced snapshot per listing, in the private
    // capture directory, holding what the report must not.
    let run = capture_run_dir(&world);
    for (id, attempt, count) in [
        ("shop", "attempt-1", 2),
        ("auction", "attempt-1", 2),
        ("lots", "attempt-1", 1),
    ] {
        for index in 0..count {
            let dir = run.join(id).join(attempt);
            let png = fs::read(dir.join(format!("listing-{index}.png")))
                .unwrap_or_else(|err| world.fail(format!("{id}: no screenshot {index}: {err}")));
            if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
                world.fail(format!("{id}: listing-{index}.png is not a PNG"));
            }
            let snapshot: Value = serde_json::from_str(
                &fs::read_to_string(dir.join(format!("listing-{index}.json")))
                    .unwrap_or_else(|err| world.fail(format!("{id}: no snapshot {index}: {err}"))),
            )
            .unwrap_or_else(|err| world.fail(format!("{id}: snapshot {index}: {err}")));
            let url = snapshot["url"].as_str().unwrap_or_default();
            let price = snapshot["price_text"].as_str().unwrap_or_default();
            if !snapshot["title"].as_str().unwrap_or_default().contains(SENTINEL)
                || !(url.contains("/item/") || url.contains("/search?"))
                || !price.contains(PRICE_DIGITS)
                || snapshot["availability_text"].as_str().unwrap_or_default().is_empty()
            {
                world.fail(format!(
                    "{id}: the snapshot lacks its title, URL, price or availability: {snapshot}"
                ));
            }
        }
    }
    // The summary counts them.
    let summary = fs::read_to_string(world.report_dir().join("summary.txt")).unwrap();
    if !summary.contains("listings 2 readable 2 captured 2") {
        world.fail(format!(
            "the summary does not count the listings: {summary}"
        ));
    }
    expect_only_gets(
        &world,
        &[
            ("pass", &pass),
            ("selectors", &selectors),
            ("catalog", &catalog),
        ],
    );
}

#[test]
fn real_site_suite_listing_without_price_is_not_a_pass() {
    let world = World::new("real_site_suite_listing_without_price_is_not_a_pass");
    require_automation_host(&world);
    let (noprice, nolisting) = (noprice_site(), nolisting_site());
    let mut suite = format!("[defaults]\nquery = \"disk\"\nresults = 2\nretries = 2\n{PACING}");
    suite.push_str(&site_entry(
        "shop",
        "dealer-shop",
        &format!("http://noprice.localhost:{}/start", noprice.port),
        "",
    ));
    suite.push_str(&site_entry(
        "classifieds",
        "classifieds",
        &format!("http://nolisting.localhost:{}/start", nolisting.port),
        "",
    ));
    world.write_suite(&suite);

    // An error outcome exits 3, with the report written.
    let dir = world.report_dir();
    let output = world.run("no-price", &["--output-dir", dir.to_str().unwrap()], &[]);
    if output.status.code() != Some(3) {
        world.fail(format!(
            "expected exit 3 (a site's outcome is error): {}",
            output.status
        ));
    }
    let report = world.read_report(&dir);

    expect_outcome(
        &world,
        &report,
        "shop",
        "error",
        Some("price_or_availability_unreadable"),
    );
    let shop = listings(&world, &report, "shop");
    if shop.len() != 2
        || shop
            .iter()
            .any(|l| l["price_readable"] != false || l["availability_readable"] != true)
    {
        world.fail(format!(
            "the listings should read availability but no price: {shop:?}"
        ));
    }
    expect_outcome(
        &world,
        &report,
        "classifieds",
        "error",
        Some("no_listing_found"),
    );
    if !listings(&world, &report, "classifieds").is_empty() {
        world.fail("a category page was taken for a listing");
    }
    // Judged, so not retried, whatever retries allows: one search each.
    for (id, fixture) in [("shop", &noprice), ("classifieds", &nolisting)] {
        let attempts = site(&world, &report, id)["attempts"].as_array().map(Vec::len);
        if attempts != Some(1) || fixture.hits("/search?") != 1 {
            world.fail(format!(
                "{id} was retried: {attempts:?}, {:?}",
                fixture.requests()
            ));
        }
    }
    expect_only_gets(&world, &[("noprice", &noprice), ("nolisting", &nolisting)]);
}

#[test]
fn real_site_suite_capture_stays_private() {
    use std::os::unix::fs::PermissionsExt;
    let world = World::new("real_site_suite_capture_stays_private");
    require_automation_host(&world);
    let pass = pass_site();
    let mut suite = format!("[defaults]\nquery = \"disk\"\nresults = 2\n{PACING}");
    suite.push_str(&site_entry(
        "shop",
        "dealer-shop",
        &format!("http://pass.localhost:{}/start", pass.port),
        "",
    ));
    world.write_suite(&suite);

    // A capture directory inside a git work tree, or inside the (shareable)
    // report directory, is refused before any site is loaded.
    let repo = world.tmp.path().join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let report_dir = world.report_dir();
    for (label, capture) in [
        ("capture-in-repo", repo.join("captures")),
        ("capture-in-report", report_dir.join("captures")),
    ] {
        let output = world.run(
            label,
            &[
                "--output-dir",
                report_dir.to_str().unwrap(),
                "--capture-dir",
                capture.to_str().unwrap(),
            ],
            &[],
        );
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if output.status.success()
            || !stderr.contains("refusing the capture directory")
            || capture.exists()
        {
            world.fail(format!(
                "{label}: the capture directory must be refused: {stderr}"
            ));
        }
    }
    if pass.connections.load(Ordering::SeqCst) != 0 {
        world.fail("a refused run contacted the site");
    }

    let report = world.run_suite("private");
    expect_outcome(&world, &report, "shop", "pass", None);

    // Owner-only: every directory from the capture root down 0700, every
    // file 0600.
    let captures = world.ah_home.join("browser-real-sites/captures");
    let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    let mut files = 0;
    let mut stack = vec![captures.clone()];
    while let Some(path) = stack.pop() {
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            if mode(&path) != 0o700 {
                world.fail(format!("{} is {:o}, not 0700", path.display(), mode(&path)));
            }
            stack.extend(fs::read_dir(&path).unwrap().flatten().map(|e| e.path()));
        } else {
            files += 1;
            if mode(&path) != 0o600 {
                world.fail(format!("{} is {:o}, not 0600", path.display(), mode(&path)));
            }
        }
    }
    if files != 4 {
        world.fail(format!(
            "expected 2 screenshots and 2 snapshots, found {files} files"
        ));
    }

    // The shareable report: counts only. No screenshot, no snapshot, no
    // capture path, nothing of the listing.
    let attempt = &site(&world, &report, "shop")["attempts"][0];
    if attempt["captures"] != 2 {
        world.fail(format!("the report should count 2 captures: {attempt}"));
    }
    let mut stack = vec![report_dir.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let bytes = fs::read(&path).unwrap();
            let text = String::from_utf8(bytes).unwrap_or_else(|_| {
                world.fail(format!("{} is not text (a capture?)", path.display()))
            });
            let capture_path = captures.display().to_string();
            for leak in [
                SENTINEL,
                PRICE_DIGITS,
                "/item/",
                "listing-0",
                ".png",
                capture_path.as_str(),
            ] {
                if text.contains(leak) {
                    world.fail(format!("{} holds {leak}", path.display()));
                }
            }
        }
    }
    expect_only_gets(&world, &[("pass", &pass)]);
}

/// A stand-in for `launchctl` / `systemctl` that records its arguments, so
/// nothing is loaded into the real supervisor.
fn fake_supervisor(world: &World) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let log = world.tmp.path().join("supervisor.log");
    let tool = world.tmp.path().join("fake-supervisor");
    fs::write(
        &tool,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    (tool, log)
}

#[test]
fn real_site_suite_schedule_install_and_remove() {
    let world = World::new("real_site_suite_schedule_install_and_remove");
    let home = world.tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let (tool, tool_log) = fake_supervisor(&world);
    let suite = format!(
        "[defaults]\nquery = \"disk\"\n{PACING}{}",
        site_entry("shop", "dealer-shop", "http://pass.localhost:1/start", "")
    );
    world.write_suite(&suite);
    let suite_before = fs::read(world.ah_home.join("browser-real-sites.toml")).unwrap();
    let env = [
        ("_AH_TEST_HOME", home.to_str().unwrap()),
        ("AH_REAL_SITES_SCHEDULER_TOOL", tool.to_str().unwrap()),
    ];
    let (unit, loads, unloads): (PathBuf, &str, &str) = if cfg!(target_os = "macos") {
        (
            home.join("Library/LaunchAgents/com.agent-harbor.browser-real-sites.plist"),
            "bootstrap gui/",
            "bootout gui/",
        )
    } else {
        (
            home.join(".config/systemd/user/agent-harbor-browser-real-sites.timer"),
            "--user enable --now agent-harbor-browser-real-sites.timer",
            "--user disable --now agent-harbor-browser-real-sites.timer",
        )
    };
    let schedule = |label: &str, args: &[&str], extra: &[(&str, &str)]| {
        let mut all: Vec<(&str, &str)> = env.to_vec();
        all.extend_from_slice(extra);
        let mut argv = vec!["schedule"];
        argv.extend_from_slice(args);
        world.run(label, &argv, &all)
    };

    // Not installed by default.
    let output = schedule("status-before", &["status", "--json"], &[]);
    let state: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| world.fail(format!("status --json: {err}")));
    if !output.status.success() || state["installed"] != false || unit.exists() {
        world.fail(format!("a schedule exists before install: {state}"));
    }

    // Refused: under CI, too often, no interval.
    for (label, args, extra) in [
        (
            "install-ci",
            vec!["install", "--every", "6h"],
            vec![("CI", "true")],
        ),
        (
            "install-too-often",
            vec!["install", "--every", "5m"],
            vec![],
        ),
        ("install-no-every", vec!["install"], vec![]),
    ] {
        let output = schedule(label, &args, &extra);
        if output.status.success() || unit.exists() {
            world.fail(format!("{label}: install should be refused"));
        }
    }

    let output = schedule("install", &["install", "--every", "6h"], &[]);
    if !output.status.success() {
        world.fail(format!("install failed: {}", output.status));
    }
    let text = fs::read_to_string(&unit)
        .unwrap_or_else(|err| world.fail(format!("no unit at {}: {err}", unit.display())));
    world.log(format!("unit:\n{text}"));
    let interval = if cfg!(target_os = "macos") {
        "<key>StartInterval</key>\n    <integer>21600</integer>"
    } else {
        "OnUnitActiveSec=21600s"
    };
    let ah = assert_cmd::cargo::cargo_bin("ah").canonicalize().unwrap();
    if !text.contains(interval)
        || (cfg!(target_os = "macos")
            && (!text.contains(&ah.display().to_string())
                || !text.contains("<string>real-sites</string>")
                || !text.contains(&world.ah_home.display().to_string())))
    {
        world.fail(format!("the unit does not run the suite every 6h: {text}"));
    }
    // launchd's own parser accepts it.
    if cfg!(target_os = "macos") {
        let lint = Command::new("/usr/bin/plutil").arg("-lint").arg(&unit).output();
        if !lint.as_ref().is_ok_and(|o| o.status.success()) {
            world.fail(format!("plutil -lint rejects the plist: {lint:?}"));
        }
    }
    let calls = fs::read_to_string(&tool_log).unwrap_or_default();
    if !calls.lines().any(|l| l.starts_with(loads)) {
        world.fail(format!("install did not load the unit: {calls:?}"));
    }
    let output = schedule("status-installed", &["status", "--json"], &[]);
    let state: Value = serde_json::from_slice(&output.stdout).unwrap();
    if state["installed"] != true || state["every_secs"] != 21600 || state["loaded"] != true {
        world.fail(format!("status after install: {state}"));
    }

    let output = schedule("remove", &["remove"], &[]);
    if !output.status.success() || unit.exists() {
        world.fail(format!("remove left the unit: {}", output.status));
    }
    let calls = fs::read_to_string(&tool_log).unwrap_or_default();
    if !calls.lines().any(|l| l.starts_with(unloads)) {
        world.fail(format!("remove did not unload the unit: {calls:?}"));
    }
    let output = schedule("status-removed", &["status", "--json"], &[]);
    let state: Value = serde_json::from_slice(&output.stdout).unwrap();
    if state["installed"] != false {
        world.fail(format!("status after remove: {state}"));
    }

    // With the test home and no stand-in, nothing would be run at all.
    let output = world.run(
        "status-no-tool",
        &["schedule", "status", "--json"],
        &[("_AH_TEST_HOME", home.to_str().unwrap())],
    );
    let state: Value = serde_json::from_slice(&output.stdout).unwrap();
    if state["loaded"] != Value::Null {
        world.fail(format!(
            "a test-home status asked the real supervisor: {state}"
        ));
    }

    // The suite file is untouched, and no unit stays behind.
    if fs::read(world.ah_home.join("browser-real-sites.toml")).unwrap() != suite_before {
        world.fail("the schedule changed the user's suite file");
    }
    let leftover: Vec<_> = fs::read_dir(unit.parent().unwrap()).unwrap().flatten().collect();
    if !leftover.is_empty() {
        world.fail(format!("units left behind: {leftover:?}"));
    }
}
