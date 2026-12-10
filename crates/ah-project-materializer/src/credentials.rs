// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scoped repository credentials for confined fetches
//! (`specs/Workspace-Repositories.md` §"Trust model").
//!
//! A confined `resolve` or `materialize` sees neither the user's home (no
//! `~/.ssh`, `~/.git-credentials`, SSH agent socket or Git configuration)
//! nor the host's credential stores. What it may fetch with is released to it
//! one repository at a time: the caller names the credential references the
//! admitted execution contract releases ([`CredentialRelease`]), the preparer
//! scopes each one to the URLs of the repositories that need it — the
//! authorized plan's for `materialize`, the caller's [`ResolveScope`] for
//! `resolve` — and a [`CredentialBroker`] answers Git's credential requests
//! for exactly those URLs.
//!
//! The broker listens on a Unix socket in a private directory (mode `0700`)
//! that the sandbox reaches read-only: `connect(2)` works on a socket of a
//! read-only mount, but binding, replacing or unlinking it does not. It
//! speaks the protocol of Git's own `git-credential-cache--daemon`, so the
//! confined Git uses the stock client, configured through the environment
//! (`credential.helper = cache --socket <path>`, `credential.useHttpPath =
//! true`; <https://git-scm.com/docs/git-credential-cache>): the client sends
//! `action=get`, `timeout=…` and the credential description
//! (<https://git-scm.com/docs/git-credential#IOFMT>), shuts down its write
//! half and prints whatever the daemon answers. A request for any other URL,
//! or for a reference the contract did not release, is answered with nothing
//! (Git then fails, as it would without a credential) and logged. A secret
//! never touches the sandbox's filesystem, argv or environment: it crosses the
//! socket only in answer to a matching request.

#[cfg(any(unix, test))]
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::protocol::Plan;

/// A repository credential: an HTTP(S) user name and its secret (password or
/// token). `Debug` never prints the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct RepositoryCredential {
    /// The user name Git authenticates as.
    pub username: String,
    /// The secret. Kept out of `Debug` and logs.
    pub secret: String,
}

impl fmt::Debug for RepositoryCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RepositoryCredential")
            .field("username", &self.username)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Where the secrets behind credential references come from (a server's
/// credential store, a test's table). Only references a
/// [`CredentialRelease`] releases are ever asked for.
pub trait CredentialSource: Send + Sync + fmt::Debug {
    /// The credential behind `reference`, if the source holds it.
    fn credential(&self, reference: &str) -> Option<RepositoryCredential>;
}

/// The credential references the admitted contract releases for one
/// preparation, and the source of their secrets.
#[derive(Clone)]
pub struct CredentialRelease {
    source: Arc<dyn CredentialSource>,
    released: BTreeSet<String>,
}

impl fmt::Debug for CredentialRelease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialRelease")
            .field("released", &self.released)
            .finish_non_exhaustive()
    }
}

impl CredentialRelease {
    /// Release `references` (the contract's credentials released to
    /// materialization) from `source`.
    pub fn new(
        source: Arc<dyn CredentialSource>,
        references: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            source,
            released: references.into_iter().collect(),
        }
    }

    /// The source of the secrets.
    pub fn source(&self) -> Arc<dyn CredentialSource> {
        Arc::clone(&self.source)
    }

    /// The released references.
    pub fn released(&self) -> &BTreeSet<String> {
        &self.released
    }

    /// Whether `reference` is released.
    pub fn releases(&self, reference: &str) -> bool {
        self.released.contains(reference)
    }

    /// The grants for `materialize`: each repository of the authorized plan
    /// whose credential reference is released, scoped to its URL.
    pub fn grants_for_plan(&self, plan: &Plan) -> Vec<CredentialGrant> {
        plan.repositories
            .iter()
            .filter_map(|repo| {
                let reference = repo.credential.as_ref()?;
                self.releases(reference).then(|| CredentialGrant {
                    reference: reference.clone(),
                    url: repo.url.clone(),
                })
            })
            .collect()
    }

    /// The grants for `resolve`: the scope's repositories whose reference is
    /// released.
    pub fn grants_for_scope(&self, scope: &ResolveScope) -> Vec<CredentialGrant> {
        scope
            .repositories
            .iter()
            .filter(|grant| self.releases(&grant.reference))
            .cloned()
            .collect()
    }
}

/// One credential reference, usable for one repository URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialGrant {
    /// The reference (never a secret).
    pub reference: String,
    /// The repository URL it may be used for.
    pub url: String,
}

/// The repositories a `resolve` may fetch with credentials, and their
/// references. `resolve` reads the membership itself, so these come from the
/// caller — on a server, the admitted contract's closure, which admission
/// planned from the recorded snapshot — never from the materializer: a
/// materializer naming the URL a credential is for could send it anywhere.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolveScope {
    /// `(reference, URL)` pairs; a reference must also be released.
    pub repositories: Vec<CredentialGrant>,
}

/// A URL reduced to what Git's credential protocol describes: scheme, host
/// (with port) and path, without user info, a trailing slash or a `.git`
/// suffix difference.
// Only the Unix broker (and the tests) use the credential protocol helpers;
// ungated, `-D warnings` failed the Windows build on them.
#[cfg(any(unix, test))]
fn credential_key(protocol: &str, host: &str, path: &str) -> String {
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    format!(
        "{}://{}/{}",
        protocol.to_ascii_lowercase(),
        host.to_ascii_lowercase(),
        path
    )
}

/// The [`credential_key`] of a repository URL, or `None` for a URL Git does
/// not ask credentials for in this form (a local path, `file://`, SSH).
#[cfg(any(unix, test))]
fn url_key(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?;
    let host = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    Some(credential_key(parsed.scheme(), &host, parsed.path()))
}

/// The credential-cache request the broker answers: its fields.
#[cfg(any(unix, test))]
fn parse_request(text: &str) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            // Array keys (`capability[]`, `wwwauth[]`) carry nothing the
            // broker needs; the last scalar value wins, as in Git.
            if !key.ends_with("[]") {
                fields.insert(key.to_string(), value.to_string());
            }
        }
    }
    fields
}

/// What the broker answers for a request: the credential lines, or nothing.
#[cfg(any(unix, test))]
fn answer(
    request: &BTreeMap<String, String>,
    grants: &BTreeMap<String, String>,
    source: &dyn CredentialSource,
) -> Result<String, String> {
    let action = request.get("action").map(String::as_str).unwrap_or("");
    if action != "get" {
        // `store` and `erase` after an attempt: nothing is cached here.
        return Ok(String::new());
    }
    let protocol = request.get("protocol").cloned().unwrap_or_default();
    let host = request.get("host").cloned().unwrap_or_default();
    let path = request.get("path").cloned().unwrap_or_default();
    let key = credential_key(&protocol, &host, &path);
    let Some(reference) = grants.get(&key) else {
        return Err(format!(
            "no released credential for {key}: it is not a granted repository URL"
        ));
    };
    let Some(credential) = source.credential(reference) else {
        return Err(format!(
            "the credential source holds nothing for the released reference {reference}"
        ));
    };
    // A value with a newline would inject protocol lines.
    if credential.username.contains(['\n', '\0']) || credential.secret.contains(['\n', '\0']) {
        return Err(format!(
            "the credential behind {reference} is not a single-line value"
        ));
    }
    Ok(format!(
        "username={}\npassword={}\n",
        credential.username, credential.secret
    ))
}

/// A running credential broker for one invocation. Dropping it stops the
/// broker and removes its socket directory.
#[cfg(unix)]
pub struct CredentialBroker {
    dir: tempfile::TempDir,
    socket: PathBuf,
    task: tokio::task::JoinHandle<()>,
    refused: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(unix)]
impl fmt::Debug for CredentialBroker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialBroker")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

#[cfg(unix)]
impl CredentialBroker {
    /// Start a broker answering for `grants` from `source`. Its socket lives
    /// in a fresh `0700` directory below `/tmp` (short enough for a socket
    /// path, and carried into the sandbox's private `/tmp`).
    pub fn start(
        source: Arc<dyn CredentialSource>,
        grants: &[CredentialGrant],
    ) -> std::io::Result<Self> {
        let mut table = BTreeMap::new();
        for grant in grants {
            match url_key(&grant.url) {
                Some(key) => {
                    table.insert(key, grant.reference.clone());
                }
                None => tracing::debug!(
                    url = %grant.url,
                    "no HTTP credential for a non-HTTP repository URL"
                ),
            }
        }
        let dir = tempfile::Builder::new().prefix("ah-cred-").tempdir_in("/tmp")?;
        let socket = dir.path().join("socket");
        let listener = tokio::net::UnixListener::bind(&socket)?;
        let refused = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&refused);
        let task = tokio::spawn(async move {
            let table = Arc::new(table);
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let table = Arc::clone(&table);
                let source = Arc::clone(&source);
                let counter = Arc::clone(&counter);
                tokio::spawn(async move {
                    serve(stream, &table, source.as_ref(), &counter).await;
                });
            }
        });
        Ok(Self {
            dir,
            socket,
            task,
            refused,
        })
    }

    /// The socket path.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The directory holding the socket (bound into the sandbox).
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// How many credential requests were refused so far.
    pub fn refused(&self) -> usize {
        self.refused.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The Git configuration, as `GIT_CONFIG_COUNT`/`KEY_n`/`VALUE_n`
    /// environment entries (<https://git-scm.com/docs/git-config#ENVIRONMENT>),
    /// that sends a confined Git's credential requests here.
    pub fn git_environment(&self) -> Vec<(String, String)> {
        git_config_environment(&[
            (
                "credential.helper",
                format!("cache --socket {}", self.socket.display()),
            ),
            ("credential.useHttpPath", "true".to_string()),
        ])
    }
}

#[cfg(unix)]
impl Drop for CredentialBroker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_<n>` / `GIT_CONFIG_VALUE_<n>` entries
/// for `pairs`.
pub fn git_config_environment(pairs: &[(&str, String)]) -> Vec<(String, String)> {
    let mut env = Vec::new();
    push_git_config(&mut env, 0, pairs);
    env
}

/// Add `pairs` to the Git configuration `env` already passes (the entries
/// [`git_config_environment`] makes), numbered after the existing ones. Git
/// reads one `GIT_CONFIG_COUNT`, so a second, separately numbered set would
/// hide the first (<https://git-scm.com/docs/git-config#ENVIRONMENT>).
///
/// `env` is applied in order, so its last `GIT_CONFIG_COUNT` is the one Git
/// would see: the numbering continues from it, and every count before it is
/// dropped, so exactly one remains.
///
/// # Errors
///
/// When that count is not a number (or the new one would overflow). It is
/// refused rather than guessed at: numbering from zero would overwrite the
/// entries already there, the broker's credential helper among them.
pub fn append_git_config(
    env: &mut Vec<(String, String)>,
    pairs: &[(&str, String)],
) -> Result<(), String> {
    let start = match env.iter().rev().find(|(key, _)| key == GIT_CONFIG_COUNT) {
        Some((_, count)) => count
            .parse::<usize>()
            .ok()
            .filter(|start| start.checked_add(pairs.len()).is_some())
            .ok_or_else(|| format!("{GIT_CONFIG_COUNT} is not a usable count: {count:?}"))?,
        None => 0,
    };
    env.retain(|(key, _)| key != GIT_CONFIG_COUNT);
    push_git_config(env, start, pairs);
    Ok(())
}

/// The variable that says how many `GIT_CONFIG_KEY_<n>` entries Git reads.
const GIT_CONFIG_COUNT: &str = "GIT_CONFIG_COUNT";

/// Push `pairs` as entries `start..`, and the count that covers them.
fn push_git_config(env: &mut Vec<(String, String)>, start: usize, pairs: &[(&str, String)]) {
    for (offset, (key, value)) in pairs.iter().enumerate() {
        env.push((
            format!("GIT_CONFIG_KEY_{}", start + offset),
            (*key).to_string(),
        ));
        env.push((
            format!("GIT_CONFIG_VALUE_{}", start + offset),
            value.clone(),
        ));
    }
    env.push((
        GIT_CONFIG_COUNT.to_string(),
        (start + pairs.len()).to_string(),
    ));
}

#[cfg(unix)]
async fn serve(
    mut stream: tokio::net::UnixStream,
    table: &BTreeMap<String, String>,
    source: &dyn CredentialSource,
    refused: &std::sync::atomic::AtomicUsize,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // The client shuts down its write half after the request; a bounded read
    // keeps a misbehaving client from holding the broker.
    let mut buffer = Vec::new();
    let read = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        (&mut stream).take(64 * 1024).read_to_end(&mut buffer),
    )
    .await;
    if !matches!(read, Ok(Ok(_))) {
        return;
    }
    let request = parse_request(&String::from_utf8_lossy(&buffer));
    let reply = match answer(&request, table, source) {
        Ok(reply) => reply,
        Err(reason) => {
            refused.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tracing::warn!(%reason, "credential request refused for a confined materializer");
            String::new()
        }
    };
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a process started with `env` sees: a later entry for a variable
    /// replaces an earlier one, as `Command::env` applies them.
    fn effective(env: &[(String, String)]) -> BTreeMap<String, String> {
        env.iter().cloned().collect()
    }

    /// The egress guard's entries follow the broker's: Git sees both sets,
    /// under one count.
    #[test]
    fn appended_git_config_follows_the_existing_entries() {
        let mut env = git_config_environment(&[
            ("credential.helper", "!broker".to_string()),
            ("credential.useHttpPath", "true".to_string()),
        ]);
        env.push(("PATH".to_string(), "/usr/bin".to_string()));
        append_git_config(
            &mut env,
            &[("http.proxy", "socks5h://127.0.0.1:9".to_string())],
        )
        .expect("append");
        let seen = effective(&env);
        assert_eq!(seen["GIT_CONFIG_COUNT"], "3");
        assert_eq!(seen["GIT_CONFIG_KEY_0"], "credential.helper");
        assert_eq!(seen["GIT_CONFIG_VALUE_0"], "!broker");
        assert_eq!(seen["GIT_CONFIG_KEY_1"], "credential.useHttpPath");
        assert_eq!(seen["GIT_CONFIG_KEY_2"], "http.proxy");
        assert_eq!(seen["GIT_CONFIG_VALUE_2"], "socks5h://127.0.0.1:9");
        assert_eq!(seen["PATH"], "/usr/bin");
        assert_eq!(
            env.iter().filter(|(key, _)| key == "GIT_CONFIG_COUNT").count(),
            1
        );
    }

    /// Of several counts the last is the one Git sees, so the numbering
    /// continues from it and only one count is left.
    #[test]
    fn appended_git_config_continues_the_last_count() {
        let mut env: Vec<(String, String)> = [
            ("GIT_CONFIG_COUNT", "5"),
            ("GIT_CONFIG_KEY_0", "user.name"),
            ("GIT_CONFIG_VALUE_0", "probe"),
            ("GIT_CONFIG_COUNT", "1"),
        ]
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .into();
        append_git_config(&mut env, &[("http.proxy", "p".to_string())]).expect("append");
        let seen = effective(&env);
        assert_eq!(seen["GIT_CONFIG_COUNT"], "2");
        assert_eq!(seen["GIT_CONFIG_KEY_0"], "user.name");
        assert_eq!(seen["GIT_CONFIG_KEY_1"], "http.proxy");
        assert_eq!(
            env.iter().filter(|(key, _)| key == "GIT_CONFIG_COUNT").count(),
            1
        );
    }

    /// A count that is not a number is refused, and nothing is changed:
    /// numbering from zero would overwrite the entries already there.
    #[test]
    fn a_git_config_count_that_is_not_a_number_is_refused() {
        for count in ["two", "", "-1", &usize::MAX.to_string()] {
            let mut env = vec![
                ("GIT_CONFIG_COUNT".to_string(), count.to_string()),
                (
                    "GIT_CONFIG_KEY_0".to_string(),
                    "credential.helper".to_string(),
                ),
            ];
            let before = env.clone();
            assert!(
                append_git_config(&mut env, &[("http.proxy", "p".to_string())]).is_err(),
                "{count:?}"
            );
            assert_eq!(env, before, "{count:?}");
        }
    }

    #[derive(Debug)]
    struct Table(BTreeMap<String, RepositoryCredential>);

    impl CredentialSource for Table {
        fn credential(&self, reference: &str) -> Option<RepositoryCredential> {
            self.0.get(reference).cloned()
        }
    }

    fn table() -> BTreeMap<String, String> {
        BTreeMap::from([(
            url_key("https://git.example.invalid/acme/app.git").expect("an HTTP URL"),
            "acme".to_string(),
        )])
    }

    fn source() -> Table {
        Table(BTreeMap::from([(
            "acme".to_string(),
            RepositoryCredential {
                username: "bot".to_string(),
                secret: "s3cret".to_string(),
            },
        )]))
    }

    fn get(host: &str, path: &str) -> BTreeMap<String, String> {
        parse_request(&format!(
            "action=get\ntimeout=900\ncapability[]=authtype\nprotocol=https\nhost={host}\npath={path}\n"
        ))
    }

    #[test]
    fn a_granted_url_gets_its_credential() {
        let reply = answer(
            &get("git.example.invalid", "acme/app.git"),
            &table(),
            &source(),
        );
        assert_eq!(reply.as_deref(), Ok("username=bot\npassword=s3cret\n"));
        // The `.git` suffix and slashes do not matter; the host's case does not.
        let reply = answer(
            &get("GIT.example.invalid", "/acme/app/"),
            &table(),
            &source(),
        );
        assert!(reply.is_ok(), "{reply:?}");
    }

    #[test]
    fn any_other_url_or_action_gets_nothing() {
        assert!(
            answer(
                &get("git.example.invalid", "acme/lib.git"),
                &table(),
                &source()
            )
            .is_err()
        );
        assert!(answer(&get("evil.invalid", "acme/app.git"), &table(), &source()).is_err());
        // Without useHttpPath Git sends no path: no repository matches.
        assert!(answer(&get("git.example.invalid", ""), &table(), &source()).is_err());
        let store = parse_request("action=store\nprotocol=https\nhost=git.example.invalid\n");
        assert_eq!(answer(&store, &table(), &source()), Ok(String::new()));
    }

    #[test]
    fn a_multi_line_secret_is_refused() {
        let source = Table(BTreeMap::from([(
            "acme".to_string(),
            RepositoryCredential {
                username: "bot".to_string(),
                secret: "x\nusername=other".to_string(),
            },
        )]));
        assert!(
            answer(
                &get("git.example.invalid", "acme/app.git"),
                &table(),
                &source
            )
            .is_err()
        );
    }

    #[test]
    fn debug_never_prints_the_secret() {
        let text = format!("{:?}", source().credential("acme"));
        assert!(!text.contains("s3cret"), "{text}");
    }

    #[test]
    fn only_http_urls_have_credential_keys() {
        assert!(url_key("file:///srv/git/app.git").is_none());
        assert!(url_key("/srv/git/app.git").is_none());
        assert!(url_key("ssh://git@host/app.git").is_none());
        assert_eq!(
            url_key("http://user:pw@127.0.0.1:8080/x/app.git").as_deref(),
            Some("http://127.0.0.1:8080/x/app")
        );
    }
}
