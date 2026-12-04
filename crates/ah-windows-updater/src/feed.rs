// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The update feed: which URLs may serve updates, and the URLs derived from
//! the feed.
//!
//! specs/Packaging.md, "Windows Updates", **Source**: the feed is fixed when
//! the app is built — `https://downloads.agent-harbor.com/windows` for a
//! release tag, `https://downloads.agent-harbor.com/_staging/<run id>/windows`
//! for every other build — and plain `http://` is accepted only for
//! `127.0.0.1` and `localhost`, which the end-to-end test's local server
//! needs (bpp-windows-updater-question.md §3.8, "Network").
//!
//! This file is also compiled into `build.rs` (`#[path]`), so the build
//! refuses a bad `AH_WINDOWS_UPDATE_FEED` with the same rule the helper applies
//! again at run time. It therefore uses nothing but `std`.

/// The production feed, which only a release tag's build carries.
pub const PRODUCTION_FEED: &str = "https://downloads.agent-harbor.com/windows";

/// The feed of a local build: the staging prefix of no run.
pub const DEFAULT_FEED: &str = "https://downloads.agent-harbor.com/_staging/local/windows";

const DOWNLOADS_HOST: &str = "downloads.agent-harbor.com";

/// A parsed absolute `http`/`https` URL. Only what the helper needs: no
/// user information, no fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    /// `true` for `https`.
    pub secure: bool,
    /// The host, as written (compared ASCII case-insensitively).
    pub host: String,
    /// The port, explicit or the scheme's default.
    pub port: u16,
    /// The path and query, starting with `/`.
    pub path: String,
}

impl Url {
    /// The URL as text, with the port only when it is not the default.
    pub fn render(&self) -> String {
        let scheme = if self.secure { "https" } else { "http" };
        let default_port = if self.secure { 443 } else { 80 };
        if self.port == default_port {
            format!("{scheme}://{}{}", self.host, self.path)
        } else {
            format!("{scheme}://{}:{}{}", self.host, self.port, self.path)
        }
    }

    /// Whether `other` has the same scheme, host and port: the only place a
    /// redirect may lead.
    pub fn same_origin(&self, other: &Url) -> bool {
        self.secure == other.secure
            && self.port == other.port
            && self.host.eq_ignore_ascii_case(&other.host)
    }

    /// Whether the host is the loopback the end-to-end test serves from.
    pub fn is_loopback(&self) -> bool {
        self.host == "127.0.0.1" || self.host.eq_ignore_ascii_case("localhost")
    }
}

/// Parses an absolute `http://` or `https://` URL.
pub fn parse_url(text: &str) -> Result<Url, String> {
    let (secure, rest) = if let Some(r) = text.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = text.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("{text} is not an http or https URL"));
    };
    if text.chars().any(|c| c.is_control() || c == ' ') {
        return Err(format!("{text} contains a space or a control character"));
    }
    // A fragment is never sent; drop it.
    let rest = rest.split('#').next().unwrap_or("");
    let split = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(split);
    if authority.contains('@') {
        return Err(format!("{text} carries user information"));
    }
    // No IPv6 literal is ever a feed host, so the last ':' starts the port.
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h,
            parse_port(p).ok_or_else(|| format!("{text} has an invalid port"))?,
        ),
        None => (authority, if secure { 443 } else { 80 }),
    };
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        return Err(format!("{text} has an invalid host"));
    }
    let path = if path.is_empty() {
        "/".to_string()
    } else if path.starts_with('?') {
        format!("/{path}")
    } else {
        path.to_string()
    };
    Ok(Url {
        secure,
        host: host.to_string(),
        port,
        path,
    })
}

fn parse_port(p: &str) -> Option<u16> {
    if p.is_empty() || p.len() > 5 || !p.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    match p.parse::<u32>() {
        Ok(n) if (1..=65535).contains(&n) => Some(n as u16),
        _ => None,
    }
}

fn is_run_id(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_path_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '-'))
}

/// Checks that `feed` is one of the feeds an Agent Harbor build may carry:
/// the production feed, a staging feed, or a loopback `http` feed with an
/// explicit port. No trailing slash, no query.
pub fn validate_feed(feed: &str) -> Result<(), String> {
    let refuse = |why: &str| Err(format!("the update feed {feed} is not allowed: {why}"));
    if feed == PRODUCTION_FEED {
        return Ok(());
    }
    if let Some(rest) = feed.strip_prefix("https://downloads.agent-harbor.com/_staging/") {
        return match rest.strip_suffix("/windows") {
            Some(id) if is_run_id(id) => Ok(()),
            _ => refuse(
                "a staging feed is https://downloads.agent-harbor.com/_staging/<run id>/windows, the run id of letters, digits, _ and -",
            ),
        };
    }
    if let Some(rest) = feed.strip_prefix("http://") {
        let (authority, path) = match rest.find('/') {
            Some(i) => rest.split_at(i),
            None => return refuse("a loopback feed needs a path"),
        };
        let Some((host, port)) = authority.split_once(':') else {
            return refuse("a loopback feed needs an explicit port");
        };
        if host != "127.0.0.1" && host != "localhost" {
            return refuse("plain http is accepted only for 127.0.0.1 and localhost");
        }
        if parse_port(port).is_none() {
            return refuse("the port must be a number from 1 to 65535");
        }
        let segments: Vec<&str> = path[1..].split('/').collect();
        if !segments.iter().all(|s| is_path_segment(s)) {
            return refuse(
                "the path must be /-separated names of letters, digits, '.', '_', '~' and '-', with no trailing slash",
            );
        }
        return Ok(());
    }
    if feed.starts_with("https://") {
        let host_ok = parse_url(feed)
            .map(|u| u.host.eq_ignore_ascii_case(DOWNLOADS_HOST))
            .unwrap_or(false);
        if host_ok {
            return refuse(
                "on downloads.agent-harbor.com the feed is /windows or /_staging/<run id>/windows",
            );
        }
        return refuse("updates come only from downloads.agent-harbor.com");
    }
    refuse("it must be an https URL (http only for 127.0.0.1 and localhost)")
}

/// `<feed>/latest/SHA256SUMS`, the file the Windows install script reads.
pub fn sums_url(feed: &str) -> String {
    format!("{feed}/latest/SHA256SUMS")
}

/// `<feed>/v<version>/<file name>`, where the versioned MSI lives.
pub fn msi_url(feed: &str, version: &str, file_name: &str) -> String {
    format!("{feed}/v{version}/{file_name}")
}

/// Where a redirect from `from` to `location` leads, if it may be followed:
/// a relative location stays on the same origin; an absolute one must have
/// the same scheme, host and port (bpp-windows-updater-question.md §3.8:
/// "Redirects are followed only to the same host").
pub fn resolve_redirect(from: &Url, location: &str) -> Result<Url, String> {
    let location = location.trim();
    if location.is_empty() {
        return Err("a redirect carries no Location".to_string());
    }
    let target = if location.starts_with("http://") || location.starts_with("https://") {
        parse_url(location)?
    } else if location.starts_with("//") {
        return Err(format!("the redirect to {location} leaves {}", from.host));
    } else if location.starts_with('/') {
        parse_url(&format!(
            "{}{location}",
            Url {
                path: String::new(),
                ..from.clone()
            }
            .render()
        ))?
    } else {
        return Err(format!(
            "the redirect to {location} is not an absolute path"
        ));
    };
    if !from.same_origin(&target) {
        return Err(format!(
            "the redirect to {} leaves {}",
            target.render(),
            from.render()
        ));
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_staging_and_loopback_feeds_are_accepted() {
        for ok in [
            PRODUCTION_FEED,
            DEFAULT_FEED,
            "https://downloads.agent-harbor.com/_staging/12345678/windows",
            "https://downloads.agent-harbor.com/_staging/run_1-a/windows",
            "http://127.0.0.1:8080/windows",
            "http://localhost:1/a/b.c/windows",
        ] {
            assert_eq!(validate_feed(ok), Ok(()), "{ok}");
        }
    }

    #[test]
    fn every_other_feed_is_refused() {
        for bad in [
            "",
            "https://downloads.agent-harbor.com/windows/",
            "https://downloads.agent-harbor.com/Windows",
            "https://downloads.agent-harbor.com/linux",
            "https://downloads.agent-harbor.com/_staging//windows",
            "https://downloads.agent-harbor.com/_staging/a/b/windows",
            "https://downloads.agent-harbor.com/_staging/a.b/windows",
            "https://downloads.agent-harbor.com/_staging/x/windows/",
            "https://downloads.agent-harbor.com.evil.example/windows",
            "https://evil.example/windows",
            "http://downloads.agent-harbor.com/windows",
            "http://127.0.0.1/windows",
            "http://127.0.0.1:0/windows",
            "http://127.0.0.1:65536/windows",
            "http://127.0.0.1:80",
            "http://127.0.0.1:80/",
            "http://127.0.0.1:80/windows/",
            "http://127.0.0.1:80/a/../windows",
            "http://127.0.0.1:80/a?b",
            "http://user@127.0.0.1:80/windows",
            "http://10.0.0.1:80/windows",
            "ftp://downloads.agent-harbor.com/windows",
        ] {
            assert!(validate_feed(bad).is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn the_refusal_names_the_feed() {
        let e = validate_feed("https://evil.example/windows").unwrap_err();
        assert_eq!(
            e,
            "the update feed https://evil.example/windows is not allowed: updates come only from downloads.agent-harbor.com"
        );
    }

    #[test]
    fn derived_urls() {
        assert_eq!(
            sums_url(PRODUCTION_FEED),
            "https://downloads.agent-harbor.com/windows/latest/SHA256SUMS"
        );
        assert_eq!(
            msi_url(PRODUCTION_FEED, "0.7.1", "AgentHarbor-0.7.1-x64.msi"),
            "https://downloads.agent-harbor.com/windows/v0.7.1/AgentHarbor-0.7.1-x64.msi"
        );
    }

    #[test]
    fn urls_parse_with_default_and_explicit_ports() {
        let u = parse_url("https://downloads.agent-harbor.com/windows/latest/SHA256SUMS").unwrap();
        assert!(u.secure);
        assert_eq!(u.port, 443);
        assert_eq!(u.path, "/windows/latest/SHA256SUMS");
        let u = parse_url("http://127.0.0.1:8080/w?x=1#frag").unwrap();
        assert!(!u.secure);
        assert_eq!(u.port, 8080);
        assert_eq!(u.path, "/w?x=1");
        assert!(u.is_loopback());
        assert_eq!(u.render(), "http://127.0.0.1:8080/w?x=1");
        assert!(parse_url("https://a b/").is_err());
        assert!(parse_url("https://u:p@host/").is_err());
        assert!(parse_url("https:///x").is_err());
    }

    #[test]
    fn redirects_stay_on_the_same_origin() {
        let from =
            parse_url("https://downloads.agent-harbor.com/windows/latest/SHA256SUMS").unwrap();
        assert_eq!(
            resolve_redirect(&from, "/windows/v1/SHA256SUMS").unwrap().render(),
            "https://downloads.agent-harbor.com/windows/v1/SHA256SUMS"
        );
        assert_eq!(
            resolve_redirect(&from, "https://DOWNLOADS.agent-harbor.com/x").unwrap().path,
            "/x"
        );
        for bad in [
            "https://evil.example/x",
            "http://downloads.agent-harbor.com/x",
            "https://downloads.agent-harbor.com:8443/x",
            "//evil.example/x",
            "relative/path",
            "",
        ] {
            assert!(resolve_redirect(&from, bad).is_err(), "{bad} was followed");
        }
    }
}
