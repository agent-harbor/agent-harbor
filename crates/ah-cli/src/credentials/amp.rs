// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials add amp` and `ah credentials import amp`
//! (`specs/Remote-LLM-Proxy-Coverage.md` G6, `specs/CLI/credentials.md`).
//!
//! - `add amp` stores an Amp **API key** (`sgamp_…`), read from
//!   `AMP_API_KEY` or, on a terminal, typed without echo. An API key is
//!   static and shareable: it is the recommended fleet credential, sealed for
//!   sync like any static key.
//! - `import amp` reads the login Amp holds for its server (`AMP_URL`, else
//!   `https://ampcode.com/`) from `secrets.json`
//!   ([`ah_credentials::amp_login`]). An API key is stored as `add` stores
//!   it. An OAuth login rotates its refresh token, so it is imported only on
//!   the remote LLM proxy's credential store, which takes it into custody
//!   (the caller's generic custody path) with the WorkOS client id and API
//!   URL the server's `GET /api/auth/oauth-config` names; elsewhere it is
//!   refused with the reason, as OpenCode's ChatGPT login is. An OAuth
//!   login of any server but production (`https://ampcode.com/`) is refused
//!   everywhere before anything is fetched or retired: the proxy serves
//!   `ampcode.com` only, so custody would leave the user without a working
//!   login.
//!
//! Nothing here prints a token.

#![allow(clippy::disallowed_methods)] // CLI prompts on stderr.

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::time::Duration;

use ah_credentials::amp_login::{self, AmpLogin, WorkosClient};
use ah_credentials::held_placeholder::PLACEHOLDER_REFRESH_TOKEN;
use anyhow::{Context as _, Result, bail};
use serde_json::Value;

/// How long the server's OAuth configuration may take.
const OAUTH_CONFIG_TIMEOUT: Duration = Duration::from_secs(15);

/// The server `import` reads the login of: `AMP_URL`, else Amp's default.
pub fn server_from_env() -> String {
    amp_login::server_url(std::env::var(amp_login::AMP_URL_ENV).ok().as_deref())
}

/// The payload `add amp` stores: the API key from `AMP_API_KEY`, else typed
/// on a terminal without echo. Refuses a key of another shape and the remote
/// proxy's placeholder.
pub fn api_key_payload_for_add() -> Result<Value> {
    let key = match std::env::var(amp_login::AMP_API_KEY_ENV)
        .ok()
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
    {
        Some(key) => key,
        None => read_key_on_terminal()?,
    };
    if key == PLACEHOLDER_REFRESH_TOKEN {
        bail!(
            "{} holds the remote LLM proxy's placeholder (`{PLACEHOLDER_REFRESH_TOKEN}`), not an \
             Amp API key: the proxy host holds the real one",
            amp_login::AMP_API_KEY_ENV
        );
    }
    if !amp_login::is_api_key_shape(&key) {
        bail!(
            "an Amp API key starts with `sgamp_` (create one at https://ampcode.com/settings); \
             an Amp OAuth login is imported with `ah credentials import amp` on the remote LLM \
             proxy host"
        );
    }
    AmpLogin::ApiKey { key }
        .stored_payload(&server_from_env(), None)
        .context("an API key needs no OAuth client")
}

/// Read a key typed on the terminal with echo off.
fn read_key_on_terminal() -> Result<String> {
    read_secret_on_terminal(
        "Amp API key (sgamp_…, not shown): ",
        &format!(
            "set {} to the Amp API key (`sgamp_…`), or run the command on a terminal to type it",
            amp_login::AMP_API_KEY_ENV
        ),
    )
}

/// Read one secret typed on the terminal with echo off, after `prompt` on
/// stderr. Refuses with `not_a_terminal` when stdin or stderr is not a
/// terminal, so a script is told how to supply the secret instead of
/// hanging. Shared by `ah credentials add amp` and `ah accounts add`.
pub(crate) fn read_secret_on_terminal(prompt: &str, not_a_terminal: &str) -> Result<String> {
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        bail!("{not_a_terminal}");
    }
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let stdin = std::io::stdin();
    #[cfg(unix)]
    let restore = {
        use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
        let original = tcgetattr(&stdin).ok();
        if let Some(original) = &original {
            let mut quiet = original.clone();
            quiet.local_flags.remove(LocalFlags::ECHO);
            let _ = tcsetattr(&stdin, SetArg::TCSANOW, &quiet);
        }
        original
    };
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line);
    #[cfg(unix)]
    if let Some(original) = restore {
        let _ = nix::sys::termios::tcsetattr(&stdin, nix::sys::termios::SetArg::TCSANOW, &original);
    }
    eprintln!();
    read.context("read the secret from the terminal")?;
    Ok(line.trim().to_string())
}

/// Read Amp's `secrets.json`: the first of `files` that exists. The parse
/// error is dropped: it can quote the file.
pub fn read_secrets(files: &[PathBuf]) -> Result<(PathBuf, Value)> {
    for file in files {
        let bytes = match std::fs::read(file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("read {}", file.display())),
        };
        let value = serde_json::from_slice::<Value>(&bytes)
            .map_err(|_| anyhow::anyhow!("{} is not valid JSON", file.display()))?;
        return Ok((file.clone(), value));
    }
    bail!(
        "no Amp login found: none of these exist: {}\nHint: sign in with `amp login` first, or \
         store an API key with `AMP_API_KEY=sgamp_… ah credentials add amp`.",
        files
            .iter()
            .map(|file| file.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// The login `import amp` stores for `server`, read from `secrets` (found
/// in `source`): an API key's payload, or (on the proxy store only) an OAuth
/// login's, with the client `client` returns for the server.
pub async fn import_payload_from<F, Fut>(
    source: &std::path::Path,
    secrets: &Value,
    server: &str,
    proxy_store: bool,
    client: F,
) -> Result<Value>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<WorkosClient>>,
{
    let login = amp_login::login_of_secrets(secrets, server)
        .map_err(|reason| anyhow::anyhow!("{}: {reason}", source.display()))?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "{} holds no Amp login for {server} (set AMP_URL to import another server's)",
                source.display()
            )
        })?;
    match &login {
        AmpLogin::ApiKey { .. } => {
            login.stored_payload(server, None).context("an API key needs no OAuth client")
        }
        AmpLogin::Workos { refresh, .. } if refresh == PLACEHOLDER_REFRESH_TOKEN => bail!(
            "the Amp login in {} is a remote LLM proxy placeholder, not a credential: the proxy \
             host holds the real login",
            source.display()
        ),
        // The proxy intercepts and serves `ampcode.com` only
        // (`amp_login::is_production_server`): another server's login taken
        // into custody would retire Amp's working copy for a held login no
        // session can use. Refused before anything is fetched, stored or
        // retired.
        AmpLogin::Workos { .. } if !amp_login::is_production_server(server) => bail!(
            "the Amp OAuth login in {} is for {server}, not Amp's production server ({}): the \
             remote LLM proxy serves only that server (it intercepts its host alone), so taking \
             this login into custody would retire Amp's working copy for a login no session \
             could use. Keep using it with Amp directly; nothing was changed",
            source.display(),
            amp_login::DEFAULT_SERVER_URL,
        ),
        AmpLogin::Workos { .. } if !proxy_store => bail!(
            "the Amp OAuth login in {} rotates its refresh token, so it is imported only on the \
             remote LLM proxy host, which takes it into custody and retires Amp's copy; a second \
             copy next to Amp's own would be revoked when either refreshes. For the fleet, \
             store an API key instead: AMP_API_KEY=sgamp_… ah credentials add amp",
            source.display()
        ),
        AmpLogin::Workos { .. } => {
            let client = client(server.to_string()).await?;
            login
                .stored_payload(server, Some(&client))
                .context("an OAuth login has its client")
        }
    }
}

/// `import amp`'s payload: [`import_payload_from`] over the `secrets.json`
/// of this host and the server's real `oauth-config`.
pub async fn import_payload(proxy_store: bool) -> Result<Value> {
    let files = amp_login::native_secret_files(dirs::home_dir().as_deref());
    let (source, secrets) = read_secrets(&files)?;
    let server = server_from_env();
    import_payload_from(&source, &secrets, &server, proxy_store, fetch_oauth_config).await
}

/// `GET {server}/api/auth/oauth-config`: the WorkOS client of the server's
/// logins. Trusts the public web PKI and the extra CA Amp itself honours
/// (`NODE_EXTRA_CA_CERTS`), else `SSL_CERT_FILE`.
pub async fn fetch_oauth_config(server: String) -> Result<WorkosClient> {
    // The answer names where the proxy host sends the refresh token: it is
    // read over TLS only (and then held to the server's own host,
    // `WorkosClient::from_oauth_config`).
    if reqwest::Url::parse(&server).map(|url| url.scheme() != "https").unwrap_or(true) {
        bail!(
            "{server} is not an https URL: an Amp OAuth login is imported only from a server \
             reached over TLS (AMP_URL)"
        );
    }
    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(OAUTH_CONFIG_TIMEOUT);
    if let Some(path) = ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE"]
        .iter()
        .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()))
    {
        let pem = std::fs::read(&path)
            .with_context(|| format!("read the CA file {}", PathBuf::from(&path).display()))?;
        for certificate in reqwest::Certificate::from_pem_bundle(&pem)
            .context("the extra CA file is not valid PEM")?
        {
            builder = builder.add_root_certificate(certificate);
        }
    }
    let url = format!(
        "{}{}",
        server.trim_end_matches('/'),
        amp_login::OAUTH_CONFIG_PATH
    );
    let response = builder
        .build()
        .context("build the HTTP client")?
        .get(&url)
        .header("accept", "application/json")
        .send()
        .await
        .with_context(|| format!("fetch {url}"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("{url} answered {status}: the server has no OAuth login to import");
    }
    let config: Value =
        response.json().await.with_context(|| format!("{url} did not answer JSON"))?;
    WorkosClient::from_oauth_config(&config, &server)
        .map_err(|reason| anyhow::anyhow!("{url}: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn client() -> WorkosClient {
        WorkosClient {
            client_id: "client_fake01".into(),
            api_url: "https://authapi.ampcode.com".into(),
        }
    }

    fn secrets() -> Value {
        json!({
            "apiKey@https://ampcode.com/": "fake-access-jwt",
            "oauth-refresh-token@https://ampcode.com/": "fake-refresh",
            "apiKey@https://amp.example.test/": "sgamp_user_fakekey0001",
        })
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_api_key_is_imported_anywhere() {
        let path = std::path::Path::new("/fake/secrets.json");
        let payload = import_payload_from(
            path,
            &secrets(),
            "https://amp.example.test/",
            false,
            |_| async { panic!("an API key needs no client") },
        )
        .await
        .expect("api key");
        assert_eq!(payload["auth_mode"], "api-key");
        assert_eq!(payload["api_key"], "sgamp_user_fakekey0001");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_oauth_login_is_imported_only_on_the_proxy_store() {
        let path = std::path::Path::new("/fake/secrets.json");
        let error =
            import_payload_from(path, &secrets(), "https://ampcode.com/", false, |_| async {
                Ok(client())
            })
            .await
            .expect_err("refused elsewhere");
        let message = format!("{error:#}");
        assert!(message.contains("proxy host"), "{message}");
        assert!(!message.contains("fake-"), "{message}");

        let payload =
            import_payload_from(path, &secrets(), "https://ampcode.com/", true, |server| {
                assert_eq!(server, "https://ampcode.com/");
                async { Ok(client()) }
            })
            .await
            .expect("held");
        assert_eq!(payload["auth_mode"], "workos");
        assert_eq!(payload["client_id"], "client_fake01");
        assert!(
            ah_credentials::custody::refresh_token_sha256(
                ah_credentials::AgentSoftware::Amp,
                &payload
            )
            .is_some()
        );

        let placeholder = json!({
            "apiKey@https://ampcode.com/": "x",
            "oauth-refresh-token@https://ampcode.com/": PLACEHOLDER_REFRESH_TOKEN,
        });
        assert!(
            import_payload_from(
                path,
                &placeholder,
                "https://ampcode.com/",
                true,
                |_| async { Ok(client()) }
            )
            .await
            .is_err()
        );
        assert!(
            import_payload_from(path, &json!({}), "https://ampcode.com/", true, |_| async {
                Ok(client())
            })
            .await
            .is_err()
        );
    }

    /// Regression (G6 review): a self-hosted server's OAuth login is refused
    /// on the proxy's store too, before its client is fetched (so before
    /// custody retires anything): the proxy never serves it, so the user
    /// would lose a working login.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_oauth_login_of_another_server_is_refused_before_custody() {
        let path = std::path::Path::new("/fake/secrets.json");
        let secrets = json!({
            "apiKey@https://amp.example.test/": "fake-access-jwt",
            "oauth-refresh-token@https://amp.example.test/": "fake-refresh",
        });
        for proxy_store in [true, false] {
            let error = import_payload_from(
                path,
                &secrets,
                "https://amp.example.test/",
                proxy_store,
                |_| async { panic!("no client is fetched for a login the proxy cannot serve") },
            )
            .await
            .expect_err("refused");
            let message = format!("{error:#}");
            assert!(
                message.contains("https://amp.example.test/")
                    && message.contains("production server")
                    && message.contains("nothing was changed"),
                "{message}"
            );
            assert!(!message.contains("fake-"), "{message}");
        }
    }

    /// The `oauth-config` answer names where the refresh token is sent, so
    /// it is never read over plain HTTP.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_oauth_config_is_fetched_over_tls_only() {
        let error = fetch_oauth_config("http://127.0.0.1:9/".into())
            .await
            .expect_err("plain http is refused");
        assert!(
            format!("{error:#}").contains("not an https URL"),
            "{error:#}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn secrets_are_read_from_the_first_file_that_exists() {
        let temp = tempfile::tempdir().expect("tempdir");
        let missing = temp.path().join("missing/secrets.json");
        let file = temp.path().join("secrets.json");
        assert!(read_secrets(std::slice::from_ref(&missing)).is_err());
        std::fs::write(&file, "fake-secret not json").expect("write");
        let error = read_secrets(&[missing.clone(), file.clone()]).expect_err("invalid");
        assert!(!format!("{error:#}").contains("fake-secret"));
        std::fs::write(&file, secrets().to_string()).expect("write");
        let (source, value) = read_secrets(&[missing, file.clone()]).expect("read");
        assert_eq!(source, file);
        assert_eq!(value, secrets());
    }
}
