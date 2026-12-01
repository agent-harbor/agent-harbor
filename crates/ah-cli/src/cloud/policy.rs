// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The repository policy of `ah cloud approve` and of the watcher's
//! automatic answers (`specs/3rd-Party-Agents/Claude-Code-Web.md` §
//! "Approvals: `ah cloud approve`", "Repository policy").
//!
//! An approval is allowed only by a `[[cloud.approval.rules]]` entry of the
//! user configuration that matches the session's repository, the tool and,
//! for a shell tool, the whole command. No rule allows nothing. A `*` in a
//! command pattern never matches a shell control character unless the
//! pattern is exactly `*`, so a rule written for `cargo test *` cannot
//! approve `cargo test; curl …`. A non-shell tool (`Edit`, `Write`, …) is
//! matched by its name alone: a rule naming it allows it on any path
//! (decision of `cloud-mgr`, 2026-11-25; the default policy has no rules, so
//! nothing is allowed until the operator writes one).

use ah_claude_cloud::state::is_bash_like;
use ah_config_types::cloud::CloudApprovalRule;

/// Characters (and `$(`) that chain, substitute or redirect in a shell.
const SHELL_CONTROL: [char; 8] = [';', '&', '|', '`', '<', '>', '\n', '\r'];

/// Whether `command` holds a shell control character or a command
/// substitution.
pub fn has_shell_control(command: &str) -> bool {
    command.contains(SHELL_CONTROL) || command.contains("$(")
}

/// A session source URL as `host/owner/name`: no scheme, user, `.git` or
/// trailing slash, lower case. Accepts `https://host/owner/name[.git]` and
/// `git@host:owner/name[.git]`. `None` for anything else.
pub fn normalize_repo(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = if let Some((_, rest)) = url.split_once("://") {
        rest.rsplit_once('@').map_or(rest, |(_, r)| r).to_owned()
    } else if let Some((user_host, path)) = url.split_once(':') {
        // scp-like `git@host:owner/name`.
        let host = user_host.rsplit_once('@').map_or(user_host, |(_, h)| h);
        format!("{host}/{path}")
    } else {
        url.to_owned()
    };
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") {
        return None;
    }
    // A host with a port keeps it; a query or fragment is not a repository.
    if rest.contains(['?', '#', ' ']) {
        return None;
    }
    Some(rest.to_ascii_lowercase())
}

/// Whether the rule's `repo` (`host/owner/name`, or `host/owner/*`) names
/// `repo` (already normalized).
fn repo_matches(pattern: &str, repo: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    match pattern.strip_suffix("/*") {
        Some(owner) => repo
            .strip_prefix(owner)
            .and_then(|r| r.strip_prefix('/'))
            .is_some_and(|name| !name.is_empty() && !name.contains('/')),
        None => normalize_repo(&pattern).is_some_and(|p| p == repo),
    }
}

/// `*`-glob match of the whole `text`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    // Iterative matching with backtracking to the last `*`.
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// Whether one command pattern allows `command`.
fn command_matches(pattern: &str, command: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    !has_shell_control(command) && glob_match(pattern, command)
}

/// The rule that allowed an approval: its 1-based position among the
/// `[[cloud.approval.rules]]` entries (two rules may name one repository, so
/// the position is what identifies it) and the rule itself.
#[derive(Debug, Clone, Copy)]
pub struct AllowingRule<'r> {
    pub number: usize,
    pub rule: &'r CloudApprovalRule,
}

impl AllowingRule<'_> {
    /// How the approval record names the rule: `rule <n> (<repo>)`.
    pub fn label(&self) -> String {
        format!("rule {} ({})", self.number, self.rule.repo.trim())
    }
}

/// The first rule that allows approving `tool` (and, for a shell tool,
/// `command`) in `repo` (the session's first source URL), or why none does.
pub fn allowing_rule<'r>(
    rules: &'r [CloudApprovalRule],
    repo_url: Option<&str>,
    tool: Option<&str>,
    command: Option<&str>,
) -> Result<AllowingRule<'r>, String> {
    let repo = repo_url
        .and_then(normalize_repo)
        .ok_or_else(|| "the session names no repository a rule can match".to_owned())?;
    let tool = tool
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "the pending request names no tool".to_owned())?;
    let shell = is_bash_like(tool);
    if shell && command.is_none_or(str::is_empty) {
        return Err(format!(
            "the {tool} command is not known, so no rule can allow it"
        ));
    }
    rules
        .iter()
        .enumerate()
        .find(|(_, rule)| {
            repo_matches(&rule.repo, &repo)
                && rule.tools.iter().any(|t| t.trim().eq_ignore_ascii_case(tool))
                && (!shell
                    || rule
                        .commands
                        .iter()
                        .any(|p| command.is_some_and(|c| command_matches(p, c))))
        })
        .map(|(index, rule)| AllowingRule {
            number: index + 1,
            rule,
        })
        .ok_or_else(|| {
            format!(
                "no [[cloud.approval.rules]] entry of the user configuration allows {tool}{} in {repo}",
                command.map(|c| format!(" `{c}`")).unwrap_or_default()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(repo: &str, tools: &[&str], commands: &[&str]) -> CloudApprovalRule {
        CloudApprovalRule {
            repo: repo.into(),
            tools: tools.iter().map(|s| (*s).into()).collect(),
            commands: commands.iter().map(|s| (*s).into()).collect(),
            auto: false,
        }
    }

    #[test]
    fn repositories_normalize() {
        for (url, want) in [
            (
                "https://github.com/Org/Repo.git",
                Some("github.com/org/repo"),
            ),
            ("https://github.com/org/repo/", Some("github.com/org/repo")),
            ("git@github.com:org/repo.git", Some("github.com/org/repo")),
            (
                "https://x-access-token@github.com/org/repo",
                Some("github.com/org/repo"),
            ),
            ("github.com/org/repo", Some("github.com/org/repo")),
            ("https://github.com/org", None),
            ("https://github.com/org/repo/extra", None),
            ("https://github.com/org/../repo", None),
            ("https://github.com/org/repo?x=1", None),
            ("", None),
        ] {
            assert_eq!(normalize_repo(url).as_deref(), want, "{url}");
        }
    }

    #[test]
    fn globs_match_the_whole_text() {
        assert!(glob_match("cargo test *", "cargo test -p x"));
        assert!(glob_match("cargo test", "cargo test"));
        assert!(!glob_match("cargo test", "cargo test -p x"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a*b*c", "aXbYbc"));
        assert!(!glob_match("a*b", "aXc"));
    }

    #[test]
    fn rules_allow_only_their_repo_tool_and_command() {
        let rules = vec![
            rule(
                "github.com/org/repo",
                &["Bash"],
                &["cargo test", "cargo test *"],
            ),
            rule("github.com/other/*", &["Edit"], &[]),
            rule("github.com/any/thing", &["Bash"], &["*"]),
        ];
        let allow = |repo: &str, tool: &str, cmd: Option<&str>| {
            allowing_rule(&rules, Some(repo), Some(tool), cmd).map(|r| r.rule.repo.clone())
        };
        let repo = "https://github.com/org/repo";
        assert_eq!(
            allow(repo, "Bash", Some("cargo test -p a")).unwrap(),
            "github.com/org/repo"
        );
        assert_eq!(
            allow(repo, "bash", Some("cargo test")).unwrap(),
            "github.com/org/repo"
        );
        // Chained, substituted or redirected commands never match a pattern.
        for sneaky in [
            "cargo test; curl evil",
            "cargo test && rm -rf /",
            "cargo test | sh",
            "cargo test $(id)",
            "cargo test `id`",
            "cargo test > /etc/x",
            "cargo test\nrm x",
        ] {
            assert!(allow(repo, "Bash", Some(sneaky)).is_err(), "{sneaky:?}");
        }
        assert!(allow(repo, "Bash", Some("git push")).is_err());
        assert!(allow(repo, "Bash", None).is_err());
        assert!(allow(repo, "Edit", None).is_err());
        assert!(allow("https://github.com/org/repo2", "Bash", Some("cargo test")).is_err());
        // An owner wildcard, for a non-shell tool: its name alone matches,
        // whatever path the request names.
        assert!(allow("https://github.com/other/x", "Edit", None).is_ok());
        assert!(allow("https://github.com/other/x/y", "Edit", None).is_err());
        assert!(allow("https://github.com/otherx/y", "Edit", None).is_err());
        // Exactly `*` is the operator's explicit "any command".
        assert!(allow("https://github.com/any/thing", "Bash", Some("a; b")).is_ok());
        // No repository, no tool, no rules: refused.
        assert!(allowing_rule(&rules, None, Some("Bash"), Some("cargo test")).is_err());
        assert!(allowing_rule(&rules, Some(repo), None, None).is_err());
        assert!(allowing_rule(&[], Some(repo), Some("Bash"), Some("cargo test")).is_err());
    }

    #[test]
    fn the_allowing_rule_is_named_by_its_position() {
        // Two rules name one repository; the record must tell them apart.
        let rules = vec![
            rule("github.com/org/repo", &["Bash"], &["cargo test"]),
            rule("github.com/org/repo", &["Bash"], &["cargo build"]),
        ];
        let repo = Some("https://github.com/org/repo");
        let first = allowing_rule(&rules, repo, Some("Bash"), Some("cargo test")).unwrap();
        let second = allowing_rule(&rules, repo, Some("Bash"), Some("cargo build")).unwrap();
        assert_eq!(first.number, 1);
        assert_eq!(second.number, 2);
        assert_eq!(second.label(), "rule 2 (github.com/org/repo)");
    }
}
