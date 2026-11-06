// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah webui` subcommand
//!
//! Thin discover-or-spawn-then-print-URL alias. The unified daemon
//! (`ah daemon serve`) hosts the REST/SSE server; this command only
//! ensures the daemon is running, reads its PID file to discover the
//! REST endpoint, and prints the URL.
//!
//! Legacy flags (`--host`, `--port`, `--open`) are preserved. Since SDS5,
//! `--open` opens a one-time login link (minted over the daemon's control
//! socket) so the WebUI is signed in to the data endpoints; `--login-url`
//! prints such a link, and the hidden `--gui-token` hands the Electron GUI its
//! token (`specs/Sensitive-Data-Sources.md` § "Daemon authentication as
//! implemented"). Host/port
//! are passed to the spawned daemon via `AH_REST_HOST` / `AH_REST_PORT`
//! env vars; if a daemon is already running with a different binding the
//! command exits non-zero so the user can stop the existing daemon.

use std::net::IpAddr;

use anyhow::{Context, Result, bail};
use clap::Args;
use tracing::{info, warn};

use ah_logging::get_standard_log_path_for_component;
use ah_server::client::EnsureDaemonOptions;
use ah_server::pidfile::read_pid_file;

use ah_core::control_plane_wire::{UI_CREDENTIAL_GUI_TOKEN, UI_CREDENTIAL_LOGIN_CODE};

use crate::daemon::{resolve_active_pid_file_path, resolve_control_socket_path};

/// Arguments for the `ah webui` subcommand.
#[derive(Args, Debug, Clone)]
#[command(about = "Start the Agent Harbor WebUI server")]
pub struct WebuiArgs {
    /// Host address to bind to.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: IpAddr,

    /// Port to listen on. If not specified, the daemon allocates one
    /// starting at 3001.
    #[arg(long)]
    pub port: Option<u16>,

    /// Open the WebUI in the default browser after starting, signed in with a
    /// one-time login link (the WebUI needs it to show history).
    #[arg(long)]
    pub open: bool,

    /// Print a one-time login URL instead of the bare URL: open it in a
    /// browser within two minutes to sign the WebUI in. It works once.
    #[arg(long, conflicts_with = "gui_token")]
    pub login_url: bool,

    /// Print `{"url": …, "token": …}` for the Electron GUI, which reads it
    /// from this process's stdout and sends the token to the daemon itself.
    #[arg(long, hide = true, conflicts_with_all = ["open", "login_url"])]
    pub gui_token: bool,
}

impl WebuiArgs {
    pub async fn run(self) -> Result<()> {
        run_thin(self, &mut std::io::stdout()).await
    }
}

/// Test-friendly entry that writes the URL to a caller-provided sink.
pub async fn run_thin<W: std::io::Write>(args: WebuiArgs, mut out: W) -> Result<()> {
    let (mut stream, url) = ensure_daemon_url(args.host, args.port).await?;
    info!("Agent Harbor WebUI: {}", url);

    // SDS5: data endpoints accept only a signed-in UI. The credentials are
    // minted over the control socket, which attests this process
    // (`specs/Sensitive-Data-Sources.md` § "Daemon authentication as
    // implemented").
    if args.gui_token {
        let token = request_ui_credential(&mut stream, UI_CREDENTIAL_GUI_TOKEN)
            .await
            .context("obtaining the GUI token from the daemon")?;
        let line = serde_json::json!({ "url": url, "token": token });
        writeln!(out, "{line}").context("writing the GUI token to stdout")?;
        return Ok(());
    }

    // SETPW-AREQ4: a link for another computer names an address it can open.
    // A daemon bound to every interface advertises `0.0.0.0`, which names no
    // host to anyone else, so the link names this machine instead.
    let link_base = if args.login_url {
        reachable_base_url(
            &url,
            configured_assigned_name().as_deref(),
            &this_host_name(),
        )
    } else {
        url.clone()
    };
    let login_url = if args.open || args.login_url {
        match request_ui_credential(&mut stream, UI_CREDENTIAL_LOGIN_CODE).await {
            Ok(code) => Some(login_url_for(&link_base, &code)),
            Err(err) if !args.login_url => {
                warn!(
                    error = %format!("{err:#}"),
                    "could not obtain a WebUI login code; opening the WebUI signed out"
                );
                None
            }
            Err(err) => return Err(err.context("obtaining a WebUI login code from the daemon")),
        }
    } else {
        None
    };

    if args.login_url {
        // The user asked for the one-time URL itself (for a browser on
        // another display); it is printed, never logged.
        let login_url = login_url.as_deref().unwrap_or(&link_base);
        writeln!(out, "{login_url}").context("writing the login URL to stdout")?;
    } else {
        writeln!(out, "{}", url).context("writing URL to stdout")?;
    }

    if args.open {
        let opened = match login_url.as_deref() {
            Some(login_url) => open_login_url(login_url),
            None => open_browser(&url),
        };
        if let Err(err) = opened {
            warn!("Could not open browser: {}", err);
        }
    }

    Ok(())
}

/// A UI credential of `kind` for a command-line client (SDS6:
/// `ah audit data-sources`, `ah chat-history passphrase`), minted over the
/// control socket of the daemon this starts or finds, and the daemon's base URL
/// (ending with `/`). The secret must never be logged.
///
/// The control-socket stream is returned too: a
/// `UI_CREDENTIAL_CONNECTION_GUI_TOKEN` lives only while that connection is
/// open, so the caller keeps the stream for as long as it uses the secret.
pub(crate) async fn cli_ui_credential(
    kind: u8,
) -> Result<(String, String, ah_ipc::BoxedIpcStream)> {
    let (mut stream, url) = ensure_daemon_url(IpAddr::from([127, 0, 0, 1]), None).await?;
    let secret = request_ui_credential(&mut stream, kind)
        .await
        .context("obtaining a UI credential from the daemon")?;
    Ok((url, secret, stream))
}

/// Ensure the daemon runs (spawning it when it does not), and return its
/// control-socket stream and its REST base URL, ending with `/`. `host` and
/// `port` are what a spawned daemon binds; a running daemon on another port is
/// an error when `port` is given.
async fn ensure_daemon_url(
    host: IpAddr,
    port: Option<u16>,
) -> Result<(ah_ipc::BoxedIpcStream, String)> {
    // SC2 (B): the default PID file is now `server.pid`; if a pre-SC2
    // daemon left its `daemon.pid` behind we still want to discover it
    // for the duration of the migration window.
    let pid_file_path = resolve_active_pid_file_path();
    let control_sock_path = resolve_control_socket_path(None);

    let exe = std::env::current_exe().context("locating current executable")?;
    let log_file = get_standard_log_path_for_component("daemon");
    if let Some(parent) = log_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    // SC2 (B): the spawned process is now `ah server start --no-access-point-loop`
    // (the unified server WITHOUT the access-point ACP loop, which is
    // exactly what the legacy `ah daemon serve` payload covered).
    // `ah daemon serve` itself is a deprecation alias for the same
    // path — see Commit C — but we prefer the canonical name in the
    // spawn argv so logs and process listings make it obvious which
    // command is responsible.
    let spawn_args: Vec<std::ffi::OsString> = vec![
        exe.clone().into(),
        "--log-file".into(),
        log_file.into(),
        "server".into(),
        "start".into(),
        "--no-access-point-loop".into(),
    ];

    let mut spawn_env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
        std::env::vars_os().collect();
    // `--host`/`--port` flow to the daemon via env so the existing argv
    // does not need bespoke flag-pumping. The daemon honors both env
    // vars; ServeArgs::run reads them after parsing clap.
    spawn_env.push(("AH_REST_HOST".into(), host.to_string().into()));
    if let Some(port) = port {
        spawn_env.push(("AH_REST_PORT".into(), port.to_string().into()));
    }
    let payload_version = crate::daemon::payload_version_for_executable(&exe);
    spawn_env.retain(|(key, _)| key != std::ffi::OsStr::new("AH_DAEMON_PAYLOAD_VERSION"));
    spawn_env.push((
        std::ffi::OsString::from("AH_DAEMON_PAYLOAD_VERSION"),
        std::ffi::OsString::from(&payload_version),
    ));

    let opts = EnsureDaemonOptions {
        pid_file_path: pid_file_path.clone(),
        control_sock_path: control_sock_path.clone(),
        spawn_args,
        spawn_env,
        expected_version: Some(payload_version),
        version_match: ah_server::client::PayloadVersionMatch::AllowAny,
        // Generous: a cold daemon start under load runs migrations + binds its
        // sockets and can take tens of seconds while still making progress;
        // giving up early would fail to reach a healthy daemon in the field.
        overall_timeout: ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
    };

    let stream = ah_server::ensure_daemon_running(opts)
        .await
        .context("ensuring unified daemon is running")?;

    // Re-resolve after `ensure_daemon_running` returns, since the
    // spawned `ah server start` writes to `server.pid` first; the
    // legacy `daemon.pid` shim is written immediately after, but our
    // initial `resolve_active_pid_file_path` may have picked the
    // legacy path if a stale `daemon.pid` was on disk at startup.
    let pid_file_path = resolve_active_pid_file_path();

    let pid = read_pid_file(&pid_file_path)
        .with_context(|| format!("reading PID file {}", pid_file_path.display()))?;

    let rest = pid.rest.ok_or_else(|| {
        anyhow::anyhow!(
            "daemon at {} did not advertise a REST endpoint; \
             ensure the daemon was started without --no-rest",
            pid_file_path.display()
        )
    })?;

    if let Some(requested) = port {
        if requested != rest.port {
            bail!(
                "daemon already running on port {} but --port {} was requested; \
                 stop the existing daemon to change the bound port",
                rest.port,
                requested
            );
        }
    }
    if host.to_string() != rest.host {
        warn!(
            requested = %host,
            actual = %rest.host,
            "daemon REST is bound to a different host than --host requested"
        );
    }

    let url = crate::daemon::local_rest_base_url_from_pid_endpoint(&pid_file_path, &rest)?;
    Ok((stream, format!("{url}/")))
}

/// `base_url` (`http://<ip>:<port>/`) with its host made one another computer
/// can open: an unspecified address (`0.0.0.0`, `[::]`) becomes `assigned_name`
/// (`webui.assigned-name`, the hub's home name) when set, else `host_name`.
/// Any other address is kept: a loopback-bound daemon is reachable only here.
pub fn reachable_base_url(base_url: &str, assigned_name: Option<&str>, host_name: &str) -> String {
    let Ok(mut url) = url::Url::parse(base_url) else {
        return base_url.to_string();
    };
    let unspecified = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => ip.is_unspecified(),
        _ => false,
    };
    let name = assigned_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(host_name);
    if !unspecified || name.is_empty() || url.set_host(Some(name)).is_err() {
        return base_url.to_string();
    }
    url.to_string()
}

/// `webui.assigned-name` from the user configuration, when it is set.
fn configured_assigned_name() -> Option<String> {
    let config = crate::config::load_config(None, None, None).ok()?;
    config
        .resolved_json
        .pointer("/webui/assigned-name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// This machine's host name, as the network knows it.
fn this_host_name() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

/// The one-time login URL for `base_url` (which ends with `/`).
pub fn login_url_for(base_url: &str, code: &str) -> String {
    let path = ah_rest_server::data_auth::UI_LOGIN_PATH.trim_start_matches('/');
    format!("{base_url}{path}?code={code}")
}

async fn request_ui_credential(stream: &mut ah_ipc::BoxedIpcStream, kind: u8) -> Result<String> {
    ah_server::rpc::client::request_ui_credential_on_stream(stream, kind)
        .await
        .map_err(|reason| anyhow::anyhow!("the daemon refused: {reason}"))
}

/// Open the one-time login URL without putting it on a command line.
///
/// A browser launcher's argv is readable by every local user
/// (`/proc/<pid>/cmdline`), and the login code is a bearer secret until it is
/// redeemed. So the URL goes into an owner-only HTML file that redirects to
/// it, and the browser is given the file's path. The file is removed by the
/// next run once the code has expired.
fn open_login_url(login_url: &str) -> Result<()> {
    let dir = login_redirect_dir();
    let path = write_login_redirect(&dir, login_url, std::time::SystemTime::now())?;
    open_browser(&path.to_string_lossy())
}

fn login_redirect_dir() -> std::path::PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(std::env::temp_dir)
        .join("agent-harbor-webui-login")
}

/// Write the redirect file for `login_url` into `dir` (created owner-only),
/// first removing redirect files whose code has expired. Returns its path.
pub fn write_login_redirect(
    dir: &std::path::Path,
    login_url: &str,
    now: std::time::SystemTime,
) -> Result<std::path::PathBuf> {
    use std::io::Write as _;
    create_private_dir(dir)?;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let stale = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > ah_rest_server::data_auth::LOGIN_CODE_TTL);
            if stale {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let name = format!("login-{}.html", uuid::Uuid::new_v4().simple());
    let path = dir.join(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&path).with_context(|| format!("creating {}", path.display()))?;
    // The URL is ASCII from `login_url_for` (a loopback base and a base64url
    // code); escaping the quote keeps the attribute well-formed regardless.
    let attribute = login_url.replace('&', "&amp;").replace('"', "&quot;");
    write!(
        file,
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\">\
         <meta http-equiv=\"refresh\" content=\"0;url={attribute}\">\
         <title>Agent Harbor</title><p>Signing in to Agent Harbor…</p>"
    )
    .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

fn create_private_dir(dir: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err).with_context(|| format!("creating {}", dir.display())),
        }
        let meta = std::fs::symlink_metadata(dir)
            .with_context(|| format!("inspecting {}", dir.display()))?;
        // SAFETY: geteuid cannot fail.
        let own_uid = unsafe { libc::geteuid() };
        if !meta.is_dir() || meta.uid() != own_uid {
            bail!(
                "{} is not a directory owned by this user; refusing to write a login link there",
                dir.display()
            );
        }
        if meta.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("restricting {}", dir.display()))?;
        }
    }
    #[cfg(not(unix))]
    {
        // The per-user temp directory is private to the user on Windows.
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    Ok(())
}

fn open_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd").args(["/C", "start", url]).spawn()?;
    }
    Ok(())
}

/// Open a web address that came from a server (`ah session traffic --open`,
/// the traffic view's `o` key) in the default browser.
///
/// Only an absolute `http`/`https` URL is opened, so a launcher is never
/// handed something it would read as a file. On Windows the launcher runs
/// through `cmd /C start`, which parses `& | ^ < > "` as shell syntax, so a URL
/// that holds one is refused rather than run.
pub(crate) fn open_web_url(url: &str) -> Result<()> {
    let parsed = url::Url::parse(url).with_context(|| format!("not a URL: {url}"))?;
    anyhow::ensure!(
        matches!(parsed.scheme(), "http" | "https"),
        "refusing to open a non-web URL: {url}"
    );
    if cfg!(target_os = "windows") {
        anyhow::ensure!(
            !parsed.as_str().contains(['&', '|', '^', '<', '>', '"']),
            "refusing to open a URL the Windows shell would parse: {url}"
        );
    }
    open_browser(parsed.as_str())
}

#[cfg(test)]
mod tests {
    #[test]
    fn login_url_names_a_reachable_host() {
        use super::reachable_base_url;
        assert_eq!(
            reachable_base_url(
                "http://0.0.0.0:39030/",
                Some("hub.home.arpa"),
                "nixos-ci-bare-001"
            ),
            "http://hub.home.arpa:39030/"
        );
        assert_eq!(
            reachable_base_url("http://0.0.0.0:39030/", None, "nixos-ci-bare-001"),
            "http://nixos-ci-bare-001:39030/"
        );
        assert_eq!(
            reachable_base_url("http://[::]:39030/", Some("  "), "hub"),
            "http://hub:39030/"
        );
        assert_eq!(
            reachable_base_url("http://127.0.0.1:39030/", Some("hub.home.arpa"), "hub"),
            "http://127.0.0.1:39030/",
            "a loopback daemon is reachable only here, and says so"
        );
        let link = super::login_url_for(
            &reachable_base_url("http://0.0.0.0:39030/", None, "hub"),
            "code",
        );
        assert_eq!(link, "http://hub:39030/api/v1/auth/ui-login?code=code");
        assert!(!link.contains("0.0.0.0"));
    }

    use super::*;

    /// A server-supplied address is opened only when it is a web URL: a file
    /// path or a script URL is refused before any launcher runs.
    #[test]
    fn open_web_url_refuses_what_is_not_a_web_address() {
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "/tmp/x.html",
            "not a url",
        ] {
            assert!(open_web_url(url).is_err(), "{url} was accepted");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_login_url_names_the_exchange_route() {
        assert_eq!(
            login_url_for("http://127.0.0.1:3001/", "invented-code"),
            "http://127.0.0.1:3001/api/v1/auth/ui-login?code=invented-code"
        );
    }

    /// SDS5: the login link reaches the browser through an owner-only file
    /// (never a command line), and expired links from earlier runs are swept.
    #[test]
    #[serial_test::parallel(env)]
    fn the_login_redirect_file_is_owner_only_and_expired_ones_are_swept() {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("login");
        let url = login_url_for("http://127.0.0.1:3001/", "invented-code");
        let now = std::time::SystemTime::now();
        let first = write_login_redirect(&dir, &url, now).expect("write");
        let html = std::fs::read_to_string(&first).expect("read");
        assert!(
            html.contains(&format!("content=\"0;url={url}\"")),
            "redirects to the link"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |path: &std::path::Path| {
                std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
            };
            assert_eq!(mode(&first), 0o600);
            assert_eq!(mode(&dir), 0o700);
        }

        let later =
            now + ah_rest_server::data_auth::LOGIN_CODE_TTL + std::time::Duration::from_secs(5);
        let second = write_login_redirect(&dir, &url, later).expect("write again");
        assert!(!first.exists(), "an expired redirect file is removed");
        assert!(second.exists());
    }
}
