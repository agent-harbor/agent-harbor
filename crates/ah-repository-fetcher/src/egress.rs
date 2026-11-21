// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Whose network**: vetting a multi-tenant fetch's remote and pinning its
//! connections to the vetted addresses.
//!
//! Moved unchanged in behaviour from the workspace feed's commit producer
//! (`ah_rest_server::workspace_feed`, module documentation "Whose network"),
//! with the [`HostResolver`] and the outbound allow-list passed in
//! ([`Egress::new`]). A multi-tenant server must not lend its tenants its
//! network position (`specs/Hosted-Tenant-Isolation.md` § "The server's
//! network position"): before a [`RepositoryUrlPolicy::NetworkOnly`]
//! remote's network commands run, its host is resolved once, every address
//! is vetted ([`ah_outbound_address::vet_host`]), and the commands are pinned
//! to the vetted addresses and follow no redirect.

use std::sync::{Arc, OnceLock};

use ah_outbound_address::{HostResolver, OutboundAllowList, SystemResolver, vet_host};

use crate::git::{GitRunner, RepositoryUrlPolicy};

/// The server configuration key that allow-lists non-global hosts and
/// networks for a multi-tenant sweep (`specs/Configuration.md`).
pub const FETCH_ALLOW_KEY: &str = "workspace-feed.fetch-allow";

/// The oldest Git with `http.curloptResolve` (Git 2.34,
/// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpcurloptResolve>),
/// which pins a multi-tenant sweep's connections to the vetted addresses.
/// An older Git ignores the option silently, so it must not run such a sweep.
pub const MIN_PINNING_GIT: (u32, u32) = (2, 34);

/// What a multi-tenant sweep may reach on the network, and how it resolves
/// host names (see the module documentation).
#[derive(Clone)]
pub struct Egress {
    /// The operator's non-global exceptions.
    allow: OutboundAllowList,
    /// How repository hosts are resolved for vetting.
    resolver: Arc<dyn HostResolver>,
    /// Whether the producer's Git can pin connections ([`MIN_PINNING_GIT`]),
    /// asked once per producer and Git program.
    pinning: Arc<OnceLock<Result<(), String>>>,
}

impl Egress {
    /// Vetting against `allow`, resolving through `resolver`.
    pub fn new(allow: OutboundAllowList, resolver: Arc<dyn HostResolver>) -> Self {
        Self {
            allow,
            resolver,
            pinning: Arc::new(OnceLock::new()),
        }
    }

    /// The same egress with another allow-list.
    pub fn with_allow_list(mut self, allow: OutboundAllowList) -> Self {
        self.allow = allow;
        self
    }

    /// The same egress resolving through `resolver`.
    pub fn with_resolver(mut self, resolver: Arc<dyn HostResolver>) -> Self {
        self.resolver = resolver;
        self
    }

    /// The same egress, asking the Git program anew whether it can pin
    /// (after the program changed).
    pub fn with_fresh_pinning_check(mut self) -> Self {
        self.pinning = Arc::new(OnceLock::new());
        self
    }
}

impl Default for Egress {
    /// Nothing allow-listed, the system resolver.
    fn default() -> Self {
        Self::new(OutboundAllowList::none(), Arc::new(SystemResolver))
    }
}

impl std::fmt::Debug for Egress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Egress")
            .field("allow", &self.allow.to_string())
            .finish_non_exhaustive()
    }
}

/// The remote a sweep's network commands name: the URL to pass Git, and the
/// configuration that binds the connection to the vetted addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTarget {
    /// The URL Git fetches.
    pub url: String,
    /// `-c` options for the network commands.
    pub config: Vec<String>,
}

impl RemoteTarget {
    /// The declared URL as is (a single-tenant sweep: no vetting, Git's own
    /// configuration in force).
    pub fn unvetted(url: &str) -> Self {
        Self {
            url: url.to_string(),
            config: Vec::new(),
        }
    }
}

/// Never follow an HTTP redirect, nor `http-alternates` (which Git treats as
/// redirects): the destination of a redirect is chosen by the remote, after
/// the vetting, and libcurl would resolve and connect to it unpinned
/// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpfollowRedirects>).
const NO_REDIRECTS: &str = "http.followRedirects=false";

/// Vet `url`'s host for a multi-tenant sweep and pin the connection to the
/// vetted addresses.
///
/// The host is resolved once, here, through the producer's resolver; the
/// fetch is refused when any address is non-global and not allow-listed
/// ([`crate::outbound_address::vet_host`]). Git then connects to exactly the
/// vetted addresses, so a DNS answer that changes before the connection (DNS
/// rebinding) cannot redirect it:
///
/// * `http`/`https`: the URL keeps its host name (TLS verification and
///   virtual hosting need it), and `http.curloptResolve=<host>:<port>:<addrs>`
///   seeds libcurl's resolver cache with the vetted addresses, which libcurl
///   uses instead of resolving the name
///   (<https://curl.se/libcurl/c/CURLOPT_RESOLVE.html>). The URL passed is
///   the one parsed here (normalized: lower-case, IDNA), so libcurl's host
///   is the pinned one;
/// * `git`: Git's own daemon transport resolves the name itself and has no
///   such option, so the URL's host is replaced by the first vetted address.
///   The daemon then receives the address, not the name, in its `host=`
///   request field (<https://git-scm.com/docs/gitprotocol-pack>), so a
///   daemon that serves virtual hosts by that name (`git daemon
///   --interpolated-path` with `%H`) answers for the address instead: such a
///   forge is reached over HTTP(S), which keeps the name.
///
/// Redirects are refused ([`NO_REDIRECTS`]). An IP literal is vetted as its
/// own address and needs no pin.
pub fn vet_remote(url: &str, egress: &Egress) -> Result<RemoteTarget, String> {
    let mut parsed =
        url::Url::parse(url).map_err(|error| format!("its URL cannot be parsed: {error}"))?;
    let host = parsed.host().map(|host| host.to_owned()).ok_or("its URL names no host")?;
    let git_daemon = parsed.scheme() == "git";
    // Git's daemon port (https://git-scm.com/docs/git-daemon); `url` knows
    // the HTTP defaults.
    let port = parsed
        .port_or_known_default()
        .or(git_daemon.then_some(9418))
        .ok_or("its URL names no port and its scheme has no default port")?;
    let addresses = vet_host(&host, port, &egress.allow, egress.resolver.as_ref())
        .map_err(|why| format!("{why} (`{FETCH_ALLOW_KEY}` in the server configuration)"))?;
    let mut config = vec![NO_REDIRECTS.to_string()];
    if let url::Host::Domain(name) = &host {
        if git_daemon {
            parsed
                .set_ip_host(addresses[0])
                .map_err(|()| "its URL cannot carry the vetted address".to_string())?;
        } else {
            let pinned: Vec<String> = addresses
                .iter()
                .map(|address| match address {
                    std::net::IpAddr::V4(v4) => v4.to_string(),
                    std::net::IpAddr::V6(v6) => format!("[{v6}]"),
                })
                .collect();
            let pinned = pinned.join(",");
            config.push(format!("http.curloptResolve={name}:{port}:{pinned}"));
            // libcurl matches a resolve entry by the exact name, trailing dot
            // included, but some libcurl versions strip a URL host's trailing
            // dot before the lookup. Pinning both spellings to the same
            // vetted addresses leaves neither lookup unpinned, whichever the
            // linked libcurl does.
            if let Some(bare) = name.strip_suffix('.') {
                config.push(format!("http.curloptResolve={bare}:{port}:{pinned}"));
            }
        }
    }
    Ok(RemoteTarget {
        url: parsed.to_string(),
        config,
    })
}

/// Whether `git` is at least [`MIN_PINNING_GIT`], from `git version`
/// ("git version 2.54.0", "git version 2.39.3 (Apple Git-145)",
/// "git version 2.45.1.windows.1").
pub fn check_pinning_git(git: &GitRunner) -> Result<(), String> {
    let version = git
        .text(None, &["version"])
        .map_err(|error| format!("cannot ask Git its version: {error:#}"))?;
    let numbers = version.strip_prefix("git version ").unwrap_or_default();
    let mut parts = numbers.split(['.', ' ']).map(|part| part.parse::<u32>());
    match (parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor))) if (major, minor) >= MIN_PINNING_GIT => Ok(()),
        (Some(Ok(_)), Some(Ok(_))) => Err(format!(
            "{version} cannot pin connections to vetted addresses (http.curloptResolve needs \
             Git {}.{} or later)",
            MIN_PINNING_GIT.0, MIN_PINNING_GIT.1
        )),
        _ => Err(format!("cannot read Git's version from {version:?}")),
    }
}

/// The remote `url`'s network commands name (`label` names the repository
/// in a refusal): vetted and pinned under
/// [`RepositoryUrlPolicy::NetworkOnly`], the URL as given otherwise.
pub fn remote_target(
    git: &GitRunner,
    url: &str,
    label: &str,
    egress: &Egress,
) -> anyhow::Result<RemoteTarget> {
    if git.policy() != RepositoryUrlPolicy::NetworkOnly {
        return Ok(RemoteTarget::unvetted(url));
    }
    let refuse = |why: &str| {
        anyhow::anyhow!(
            "repository {label} is unreachable: this multi-tenant server fetches only from \
             globally routable addresses: {why}"
        )
    };
    egress
        .pinning
        .get_or_init(|| check_pinning_git(git))
        .as_ref()
        .map_err(|why| refuse(why))?;
    vet_remote(url, egress).map_err(|why| refuse(&why))
}

#[cfg(test)]
mod tests {
    //! Moved with the code from `ah_rest_server::workspace_feed` (RSF-M1).
    use super::*;

    struct FixedResolver(Vec<std::net::IpAddr>);

    impl HostResolver for FixedResolver {
        fn resolve(&self, _host: &str, _port: u16) -> std::io::Result<Vec<std::net::IpAddr>> {
            Ok(self.0.clone())
        }
    }

    fn egress(answer: &[&str], allow: &[&str]) -> Egress {
        Egress::new(
            OutboundAllowList::parse(allow).expect("allow-list"),
            Arc::new(FixedResolver(
                answer.iter().map(|a| a.parse().expect("address")).collect(),
            )),
        )
    }

    /// A vetted remote pins every resolved address for the URL's host and
    /// port (IPv6 bracketed, as libcurl's resolve entries take it), keeps
    /// the host name for HTTP, replaces it with the vetted address for
    /// `git://`, needs no pin for an IP literal, normalizes the host it pins
    /// and refuses redirects in every case; a non-global answer is refused.
    #[test]
    #[serial_test::parallel(env)]
    fn vetted_remotes_pin_their_addresses_and_refuse_redirects() {
        let public = egress(&["140.82.112.3", "2606:50c0:8000::153"], &[]);
        let remote = vet_remote("https://GitHub.com/org/app.git", &public).expect("vetted");
        assert_eq!(remote.url, "https://github.com/org/app.git");
        assert_eq!(
            remote.config,
            [
                NO_REDIRECTS.to_string(),
                "http.curloptResolve=github.com:443:140.82.112.3,[2606:50c0:8000::153]".to_string()
            ]
        );
        let remote = vet_remote("http://example.org:8080/app.git", &public).expect("vetted");
        assert_eq!(
            remote.config[1],
            "http.curloptResolve=example.org:8080:140.82.112.3,[2606:50c0:8000::153]"
        );
        // A trailing-dot host is pinned under both spellings.
        let remote = vet_remote("https://example.org./app.git", &public).expect("vetted");
        assert_eq!(remote.url, "https://example.org./app.git");
        assert_eq!(
            remote.config[1..],
            [
                "http.curloptResolve=example.org.:443:140.82.112.3,[2606:50c0:8000::153]"
                    .to_string(),
                "http.curloptResolve=example.org:443:140.82.112.3,[2606:50c0:8000::153]"
                    .to_string()
            ]
        );

        let remote = vet_remote("git://example.org/app.git", &public).expect("vetted");
        assert_eq!(remote.url, "git://140.82.112.3/app.git");
        assert_eq!(remote.config, [NO_REDIRECTS.to_string()]);

        let remote = vet_remote("https://140.82.112.3/app.git", &public).expect("vetted");
        assert_eq!(remote.url, "https://140.82.112.3/app.git");
        assert_eq!(remote.config, [NO_REDIRECTS.to_string()]);

        let internal = egress(&["140.82.112.3", "10.0.0.5"], &[]);
        let error = vet_remote("https://mixed.example/app.git", &internal).unwrap_err();
        assert!(
            error.contains("10.0.0.5 (private") && error.contains(FETCH_ALLOW_KEY),
            "{error}"
        );
        for literal in [
            "http://169.254.169.254/latest/meta-data",
            "http://[::ffff:127.0.0.1]/app.git",
            "http://[fd00::1]/app.git",
            "http://0x7f.1/app.git",
            "http://2130706433/app.git",
            "http://127.1/app.git",
            "http://0177.0.0.1/app.git",
            "http://127.0.0.1./app.git",
            "http://forge.example@127.0.0.1/app.git",
            "http://forge.example%40x@127.0.0.1/app.git",
            "git://[::1]/app.git",
            "http://[64:ff9b::7f00:1]/app.git",
        ] {
            assert!(
                vet_remote(literal, &public).is_err(),
                "{literal} was admitted"
            );
        }
    }

    /// The pinning check reads Git's version, Apple's and Windows' spellings
    /// included, and refuses a Git older than 2.34.
    #[test]
    #[serial_test::parallel(env)]
    fn pinning_needs_git_2_34() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = |version: &str| {
            let path = dir.path().join(format!("git-{}", version.replace(' ', "_")));
            let script = format!("#!/bin/sh\necho 'git version {version}'\n");
            #[cfg(unix)]
            ah_test_process_tree::write_executable(&path, script).expect("fake git");
            #[cfg(not(unix))]
            std::fs::write(&path, script).expect("fake git");
            GitRunner::inherited(path)
        };
        if cfg!(unix) {
            for ok in [
                "2.34.0",
                "2.54.0",
                "2.39.3 (Apple Git-145)",
                "2.45.1.windows.1",
                "3.0.0",
            ] {
                assert!(check_pinning_git(&fake(ok)).is_ok(), "{ok}");
            }
            let error = check_pinning_git(&fake("2.33.8")).unwrap_err();
            assert!(error.contains("2.34"), "{error}");
            assert!(check_pinning_git(&fake("unknown")).is_err());
        }
        assert!(
            check_pinning_git(&GitRunner::inherited("git")).is_ok(),
            "the host's Git"
        );
    }
}
