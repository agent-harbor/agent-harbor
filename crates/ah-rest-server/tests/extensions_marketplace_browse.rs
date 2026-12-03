// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! D10 verification: the Marketplace catalog BROWSE endpoint
//! (`GET /api/v1/marketplace/extensions`).
//!
//! Publishes a couple of signed Extensions into a hermetic on-disk registry (mirror
//! of the EX6 `marketplace` integration-test setup), spins up the mock REST
//! server, and asserts the browse endpoint enumerates the published Extensions with
//! their versions, publisher id, and — crucially — the declared-capability audit
//! surface (MCP hosts, credential scopes, plugins) a reviewer inspects before
//! install. Also covers the `q` search filter and the empty-registry case.

use std::path::Path;
use std::time::Duration;

use ah_extensions::{PublisherIdentity, Registry, load_extension};
use ah_rest_api_contract::MarketplaceBrowseResponse;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::Client;
use tokio::task::JoinHandle;

#[path = "../../ah-extensions/tests/support/active_proxy_fixture.rs"]
mod active_proxy_fixture;

/// Persistent output for the three existing async browse cases. The log owns no
/// environment/cwd mutation and remains available after temporary fixtures leave.
struct BrowseLog {
    file: std::fs::File,
    path: std::path::PathBuf,
}
impl BrowseLog {
    fn new(name: &str) -> Self {
        let root = std::env::var_os("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target")
            })
            .join("test-logs/extras-http");
        std::fs::create_dir_all(&root).unwrap();
        let (file, path) = tempfile::Builder::new()
            .prefix(name)
            .suffix(".log")
            .tempfile_in(root)
            .unwrap()
            .keep()
            .unwrap();
        Self { file, path }
    }
    fn record(&mut self, value: &impl std::fmt::Debug) {
        use std::io::Write;
        writeln!(self.file, "{value:#?}").unwrap();
    }
}
impl Drop for BrowseLog {
    fn drop(&mut self) {
        use std::io::Write;
        let _ = self.file.flush();
        if std::thread::panicking() {
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0)
            );
        }
    }
}

async fn spawn_mock_server() -> (String, JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind addr"),
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let addr = bound.local_addr();
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(resp) = client.get(&healthz).send().await {
            if resp.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("mock server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A privileged Extension fixture: declares an MCP host + a credential with a
/// capability scope + a plugin, so the browse audit surface has content.
fn write_privileged_extra(dir: &Path, name: &str, version: &str) {
    std::fs::create_dir_all(dir.join("skills")).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"{version}\"\ndescription = \"design bridge\"\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n\n\
             [[mcp_servers]]\nname = \"figma\"\ntype = \"http\"\nurl = \"https://mcp.figma.com\"\n\n\
             [[credentials]]\nname = \"figma-key\"\nkind = \"api_key\"\nscopes = [\"figma:read\"]\ninject_as = {{ env = \"FIGMA_API_KEY\" }}\n\n\
             [[plugins]]\nname = \"figma-plugin\"\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join(format!("skills/{name}.md")), "# skill\n").unwrap();
    active_proxy_fixture::append_parts(dir).expect("mixed Active Proxy catalog fixture");
}

/// A plain (non-privileged) Extension fixture — no MCP/credential/plugin surface.
fn write_plain_extra(dir: &Path, name: &str, version: &str) {
    std::fs::create_dir_all(dir.join("skills")).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"{version}\"\ndescription = \"a plain review helper\"\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join(format!("skills/{name}.md")), "# skill\n").unwrap();
}

/// Publish two versions of a privileged Extension plus a plain one into `market`.
fn populate_registry(market: &Path) {
    let registry = Registry::new(market);
    let publisher = PublisherIdentity::generate("metacraft");
    for version in ["1.0.0", "1.2.0"] {
        let src = market.parent().unwrap().join(format!("figma-{version}"));
        write_privileged_extra(&src, "figma-wireframing", version);
        registry.publish(&load_extension(&src).unwrap(), &src, &publisher).unwrap();
    }
    let plain = market.parent().unwrap().join("plain-src");
    write_plain_extra(&plain, "spec-review", "1.0.0");
    registry.publish(&load_extension(&plain).unwrap(), &plain, &publisher).unwrap();
}

/// The browse endpoint enumerates a registry's published Extensions with versions,
/// publisher id, and the latest version's declared-capability audit surface.
#[tokio::test]
async fn browse_marketplace_lists_published_extras_with_capability_surface() {
    let mut log = BrowseLog::new("active-proxy-marketplace-surface-");
    let tmp = tempfile::tempdir().unwrap();
    let market = tmp.path().join("market");
    populate_registry(&market);

    let (base_url, _handle) = spawn_mock_server().await;
    let client = Client::new();
    let url = format!(
        "{}/api/v1/marketplace/extensions?registry={}",
        base_url,
        urlencode(&market.to_string_lossy())
    );
    let resp = client.get(&url).send().await.expect("browse request");
    assert!(resp.status().is_success(), "status: {}", resp.status());
    let body: MarketplaceBrowseResponse = resp.json().await.expect("browse json");
    log.record(&body);

    // Two published Extensions, sorted by name (publishers.toml is not an Extension).
    assert_eq!(body.extensions.len(), 2, "catalog: {:?}", body.extensions);
    assert_eq!(body.extensions[0].name, "figma-wireframing");
    assert_eq!(body.extensions[1].name, "spec-review");

    let figma = &body.extensions[0];
    assert_eq!(
        figma.versions,
        vec!["1.0.0".to_string(), "1.2.0".to_string()]
    );
    assert_eq!(figma.latest_version, "1.2.0");
    assert_eq!(figma.publisher_id, "metacraft");
    assert!(figma.privileged, "figma declares MCP + credential + plugin");
    // The audit surface: MCP host, credential scope, plugin.
    assert_eq!(figma.mcp_servers.len(), 1);
    assert_eq!(
        figma.mcp_servers[0].url.as_deref(),
        Some("https://mcp.figma.com")
    );
    assert_eq!(figma.credentials.len(), 1);
    assert_eq!(figma.credentials[0].scopes, vec!["figma:read".to_string()]);
    assert_eq!(
        figma.credentials[0].inject_as.as_deref(),
        Some("env:FIGMA_API_KEY")
    );
    assert_eq!(figma.plugins, vec!["figma-plugin".to_string()]);
    assert_eq!(figma.ui_plugins, ["ui-panel"]);
    assert!(figma.affects_sessions);
    assert_eq!(
        figma.active_proxy_plugins[0].manifest,
        active_proxy_fixture::manifest()
    );
    let verified = Registry::new(&market).verify("figma-wireframing", "1.2.0").unwrap();
    assert_eq!(
        figma.active_proxy_plugins,
        verified.info().active_proxy_plugins
    );
    assert_eq!(
        figma.active_proxy_plugins[0].state,
        ah_extensions::active_proxy::ActiveProxyAvailability::GrantBlockedRuntimeUnavailable
    );

    // The plain Extension exposes no privileged capabilities.
    assert!(!body.extensions[1].privileged);
    assert!(body.extensions[1].mcp_servers.is_empty());
    assert!(body.extensions[1].credentials.is_empty());
}

/// The `q` search term filters the catalog by name/description (case-insensitive).
#[tokio::test]
async fn browse_marketplace_filters_by_search_term() {
    let mut log = BrowseLog::new("active-proxy-marketplace-search-");
    let tmp = tempfile::tempdir().unwrap();
    let market = tmp.path().join("market");
    populate_registry(&market);

    let (base_url, _handle) = spawn_mock_server().await;
    let client = Client::new();
    let url = format!(
        "{}/api/v1/marketplace/extensions?registry={}&q=FIGMA",
        base_url,
        urlencode(&market.to_string_lossy())
    );
    let resp = client.get(&url).send().await.expect("browse request");
    assert!(resp.status().is_success());
    let body: MarketplaceBrowseResponse = resp.json().await.expect("browse json");
    log.record(&body);

    assert_eq!(
        body.extensions.len(),
        1,
        "only figma matches: {:?}",
        body.extensions
    );
    assert_eq!(body.extensions[0].name, "figma-wireframing");
}

/// Browsing an empty/nonexistent registry succeeds with an empty catalog.
#[tokio::test]
async fn browse_marketplace_empty_registry_is_empty() {
    let mut log = BrowseLog::new("active-proxy-marketplace-empty-");
    let tmp = tempfile::tempdir().unwrap();
    let empty = tmp.path().join("no-such-market");

    let (base_url, _handle) = spawn_mock_server().await;
    let client = Client::new();
    let url = format!(
        "{}/api/v1/marketplace/extensions?registry={}",
        base_url,
        urlencode(&empty.to_string_lossy())
    );
    let resp = client.get(&url).send().await.expect("browse request");
    assert!(resp.status().is_success());
    let body: MarketplaceBrowseResponse = resp.json().await.expect("browse json");
    log.record(&body);
    assert!(body.extensions.is_empty());
}

/// Minimal percent-encoding for the registry path query value (spaces / a few
/// reserved chars a tempdir path might carry). Avoids pulling in a URL crate.
fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char);
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}
