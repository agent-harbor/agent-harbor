// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test support: a fixture checkout page on a loopback server, and a headless
//! Chromium to open it in. The shop is synthetic (no real site, company or
//! price); its host names are `*.localhost`, which Chromium resolves to
//! loopback itself (<https://www.rfc-editor.org/rfc/rfc6761#section-6.3>) and
//! which are secure origins even over plain http
//! (<https://w3c.github.io/webappsec-secure-contexts/#is-origin-trustworthy>).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The host name the fixture shop is reached by.
pub const SHOP_HOST: &str = "checkout.example.localhost";
/// A second name for the same server, standing in for another site.
pub const OTHER_HOST: &str = "elsewhere.example.localhost";

/// One request the fixture shop received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    /// `GET` or `POST`.
    pub method: String,
    /// The path and query.
    pub target: String,
    /// The `Host` header.
    pub host: String,
    /// The body of a POST (form-urlencoded).
    pub body: String,
}

/// The synthetic shop.
pub struct FixtureShop {
    port: u16,
    received: Arc<Mutex<Vec<Received>>>,
    stop: Arc<AtomicBool>,
}

fn options(range: std::ops::RangeInclusive<u32>, pad: bool) -> String {
    range
        .map(|n| {
            if pad {
                format!("<option value=\"{n:02}\">{n:02}</option>")
            } else {
                format!("<option value=\"{n}\">{n}</option>")
            }
        })
        .collect()
}

fn checkout_page(post_to: &str) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Checkout</title></head><body>
<h1>Checkout</h1>
<nav><a id="to-catalog" href="/catalog">Catalog</a></nav>
<form id="search" method="get" action="/catalog"><input type="search" name="q" id="q" placeholder="Search" autocomplete="off"></form>
<form id="order" method="post" action="{post_to}">
  <label for="coupon">Coupon code</label><input id="coupon" name="coupon" type="text">
  <label for="notes">Note to the seller</label><textarea id="notes" name="notes"></textarea>
  <label for="email">Email</label><input id="email" name="email" type="email" autocomplete="email">
  <fieldset><legend>Card</legend>
    <label for="cc">Card number</label><input id="cc" name="card" autocomplete="cc-number" inputmode="numeric">
    <label for="exp-m">Expiry month</label><select id="exp-m" name="exp_month" autocomplete="cc-exp-month"><option value="">--</option>{months}</select>
    <label for="exp-y">Expiry year</label><select id="exp-y" name="exp_year" autocomplete="cc-exp-year"><option value="">--</option>{years}</select>
    <label for="cvc">Security code</label><input id="cvc" name="cvc" autocomplete="cc-csc">
    <label for="holder">Name on card</label><input id="holder" name="holder" autocomplete="cc-name">
  </fieldset>
  <fieldset><legend>Bank transfer</legend><label for="iban">IBAN</label><input id="iban" name="iban"></fieldset>
  <fieldset><legend>Billing</legend>
    <label for="given">Given name</label><input id="given" name="given" autocomplete="given-name">
    <label for="street">Street</label><input id="street" name="street" autocomplete="street-address">
    <label for="postal">Postal code</label><input id="postal" name="postal" autocomplete="postal-code">
    <label for="country">Country</label><select id="country" name="country" autocomplete="country"><option value="">--</option><option value="XX">Exampleland</option></select>
  </fieldset>
  <input type="checkbox" id="terms" name="terms"><label for="terms">I accept the terms</label>
  <button id="pay-now" type="submit">Pay now</button>
</form></body></html>"#,
        months = options(1..=12, true),
        years = options(2026..=2040, false),
    )
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
}

fn serve(mut stream: TcpStream, port: u16, received: &Mutex<Vec<Received>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let (method, target) = (
        parts.next().unwrap_or("").to_string(),
        parts.next().unwrap_or("/").to_string(),
    );
    let (mut host, mut length) = (String::new(), 0usize);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "host" => host = value.trim().to_string(),
                "content-length" => length = value.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    let mut body = vec![0u8; length];
    let _ = reader.read_exact(&mut body);
    let body = String::from_utf8_lossy(&body).to_string();
    received.lock().unwrap().push(Received {
        method: method.clone(),
        target: target.clone(),
        host: host.clone(),
        body,
    });
    let path = target.split('?').next().unwrap_or("/");
    match (method.as_str(), path) {
        ("GET", "/" | "/checkout") => respond(&mut stream, "200 OK", &checkout_page("/pay")),
        ("GET", "/checkout-evil") => respond(
            &mut stream,
            "200 OK",
            &checkout_page(&format!("http://{OTHER_HOST}:{port}/pay")),
        ),
        ("GET", "/catalog") => respond(
            &mut stream,
            "200 OK",
            "<!doctype html><title>Catalog</title><h1>Catalog</h1><p>Rack server, example model</p>",
        ),
        ("GET", "/confirmed") | ("POST", "/pay") => respond(
            &mut stream,
            "200 OK",
            "<!doctype html><title>Confirmed</title><h1>Order confirmed</h1>",
        ),
        _ => respond(
            &mut stream,
            "404 Not Found",
            "<!doctype html><title>Not found</title>",
        ),
    }
}

impl FixtureShop {
    /// Start the shop on a free loopback port.
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the fixture shop");
        let port = listener.local_addr().expect("address").port();
        let received = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        {
            let (received, stop) = (Arc::clone(&received), Arc::clone(&stop));
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let received = Arc::clone(&received);
                    std::thread::spawn(move || serve(stream, port, &received));
                }
            });
        }
        Self {
            port,
            received,
            stop,
        }
    }

    /// The URL of `path` on the shop, by its own host name.
    pub fn url(&self, path: &str) -> String {
        format!("http://{SHOP_HOST}:{}{path}", self.port)
    }

    /// Every request received so far.
    pub fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    /// The POSTs received.
    pub fn posts(&self) -> Vec<Received> {
        self.received().into_iter().filter(|r| r.method == "POST").collect()
    }
}

impl Drop for FixtureShop {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so its thread ends.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// How long a test waits for a just-started Chromium to answer over its pipe.
///
/// Longer than the server's own wait because of where tests run: the test
/// runner gives every run a fresh `XDG_CACHE_HOME`, so the first Chromium of a
/// run builds the fontconfig cache there before it answers anything. On a
/// loaded host that took 15 to 30 s (measured on home-pc, 2026-11-17, where a
/// 30 s wait failed the first test of a run with "did not answer in time");
/// every later Chromium of the run starts in about a second.
pub const TEST_ATTACH_WAIT: Duration = Duration::from_secs(120);

/// How long a test waits for the start page to load once Chromium answers.
pub const START_PAGE_WAIT: Duration = Duration::from_secs(30);

/// Wait until the page `driver` drives is at an address containing
/// `address_part` and `shop` has received a request, so a test drives the
/// fixture page and not a page that never loaded.
///
/// The error says what was seen, so a page that never loaded is reported as
/// that rather than as a missing element or an insecure origin later on. A
/// Chromium that connects to the shop and then sends nothing is the signature
/// of a browser blocked on the desktop keyring (a locked login keyring holds
/// up its cookie store, and every request waits for the cookie store), which
/// `--password-store=basic` in [`crate::browser::surface_browser_args`]
/// prevents.
pub async fn wait_for_start_page(
    driver: &mut crate::cdp::CdpPageDriver,
    address_part: &str,
    shop: &FixtureShop,
    within: Duration,
) -> Result<(), String> {
    use crate::driver::PageDriver;
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let url = driver.url().await;
        let received = shop.received().len();
        if received > 0 && url.as_ref().is_ok_and(|u| u.contains(address_part)) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            let at = match url {
                Ok(url) => format!("is at {url}"),
                Err(error) => format!("cannot be read ({error})"),
            };
            let hint = if received == 0 {
                "; the fixture shop received no request at all, so Chromium never asked \
                 for the page (a browser that connects and then sends nothing is what a \
                 locked desktop keyring does to one without --password-store=basic)"
            } else {
                ""
            };
            return Err(format!(
                "the start page did not load: after {} s the page {at}, not an address \
                 containing {address_part}, and the fixture shop received {received} \
                 request(s){hint}",
                within.as_secs()
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A headless Chromium hosting a surface, started the way the server starts
/// one (driven over its debugging pipe, [`crate::browser::SurfaceBrowser`]),
/// killed on drop.
pub struct Browser {
    surface: crate::browser::SurfaceBrowser,
    profile: tempfile::TempDir,
}

/// The Chromium binary: `AH_TEST_CHROMIUM`, or the first of the usual names
/// found on `PATH`.
pub fn chromium_binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("AH_TEST_CHROMIUM") {
        return Ok(PathBuf::from(path));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for name in [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
    ] {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err("no Chromium found: set AH_TEST_CHROMIUM to a chromium or chrome binary".to_string())
}

impl Browser {
    /// Launch Chromium on `start_url`, with `extra` arguments. Must be called
    /// inside a Tokio runtime.
    pub fn launch(start_url: &str, extra: &[&str]) -> Result<Self, String> {
        let profile = tempfile::tempdir().map_err(|e| e.to_string())?;
        let mut extra_args: Vec<String> = [
            "--headless=new",
            "--disable-gpu",
            "--no-sandbox",
            "--disable-extensions",
            "--disable-background-networking",
            "--no-proxy-server",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        extra_args.extend(extra.iter().map(|s| s.to_string()));
        let surface =
            crate::browser::SurfaceBrowser::launch(&crate::browser::SurfaceBrowserLaunch {
                executable: chromium_binary()?,
                user_data_dir: profile.path().to_path_buf(),
                start_url: start_url.to_string(),
                window_class: None,
                extra_args,
                env: Vec::new(),
            })
            .map_err(|e| format!("cannot start Chromium: {e}"))?;
        Ok(Self { surface, profile })
    }

    /// A driver attached to the browser's page (each call attaches a new
    /// session over the same pipe), waiting up to [`TEST_ATTACH_WAIT`].
    pub async fn driver(&self) -> Result<crate::cdp::CdpPageDriver, String> {
        self.surface.driver(TEST_ATTACH_WAIT).await.map_err(|e| e.to_string())
    }

    /// The browser itself: its process and its pipe.
    pub fn surface(&self) -> &crate::browser::SurfaceBrowser {
        &self.surface
    }

    /// The browser's user-data directory.
    pub fn profile(&self) -> &std::path::Path {
        self.profile.path()
    }
}
