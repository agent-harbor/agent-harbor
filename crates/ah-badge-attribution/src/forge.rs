// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recognizing forge CLI pull/merge-request commands and reading the request
//! they acted on (`specs/Public-Telemetry-Badges.md` § "Command Trace & Ref
//! Observation").
//!
//! Two CLIs are understood:
//!
//! - GitHub's `gh` (<https://cli.github.com/manual/gh_pr>): `gh pr create`
//!   prints the new request's URL (`https://github.com/OWNER/REPO/pull/N`);
//!   `gh pr merge [<number> | <url> | <branch>]` reports
//!   `Merged pull request [OWNER/REPO]#N`; `gh pr edit` and `gh pr ready`
//!   update one. `-R/--repo [HOST/]OWNER/REPO` names the repository.
//! - GitLab's `glab` (<https://gitlab.com/gitlab-org/cli/-/tree/main/docs/source/mr>),
//!   also accepted under the name `gitlab-cli`: `glab mr create` prints
//!   `https://HOST/GROUP/PROJECT/-/merge_requests/N`; `glab mr merge` and
//!   `glab mr update` act on `!N`.
//!
//! Only the command line and the command's own output are read — never the
//! forge's API — so a request counts only when a process of the session ran
//! the command (the "Agent Harbor-exclusive" invariant).
//!
//! The request's base (target) branch is read from the command line when the
//! command names one ([`ForgeCommand::base_branch`]): it decides which
//! branch the finalization's merge check reads
//! (`specs/Public-Telemetry-Badges.md` § "Merges observed in Git", "Target
//! branch").

use crate::identity::canonicalize_remote;
use ah_rest_api_contract::{BadgeForgeKind, BadgePullRequestState, is_plain_ref_name};
use regex::Regex;
use std::sync::OnceLock;

/// A recognized forge CLI pull/merge-request command, from its argv alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeCommand {
    /// The forge the CLI talks to.
    pub forge_kind: BadgeForgeKind,
    /// What the command does to the request.
    pub state: BadgePullRequestState,
    /// The request number given on the command line (`123`, `#123`, `!123`
    /// or a request URL), if any.
    pub selector_number: Option<u64>,
    /// The canonical repository given on the command line (`-R`/`--repo`, or
    /// a request URL), if any.
    pub selector_repo: Option<String>,
    /// Whether the command acts on the current branch's request: no
    /// selector was given at all. Then the checkout's `HEAD` is the request's
    /// head commit.
    pub targets_current_branch: bool,
    /// The base (target) branch the command line names for the request, when
    /// it names one (see [`base_branch_flag`]) and the name is a
    /// [plain ref name](is_plain_ref_name); `None` otherwise, an unsafe name
    /// included. The forge's choice when no base is given (the repository's
    /// default branch, or a per-branch setting of the CLI) is not known here.
    pub base_branch: Option<String>,
}

/// A request reference read from a command's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeReference {
    /// The canonical repository, when the output names it.
    pub canonical_repo: Option<String>,
    /// The request number.
    pub number: u64,
}

/// Flags of `gh pr merge|edit|ready` and `glab mr merge|update` that take a
/// separate value, so that value is never mistaken for the request selector.
const VALUE_FLAGS: &[&str] = &[
    "-R",
    "--repo",
    "-b",
    "--body",
    "-F",
    "--body-file",
    "-t",
    "--title",
    "--subject",
    "-A",
    "--author-email",
    "--match-head-commit",
    "-B",
    "--base",
    "-m",
    "--milestone",
    "-a",
    "--assignee",
    "-l",
    "--label",
    "-r",
    "--reviewer",
    "-p",
    "--project",
    "--add-assignee",
    "--remove-assignee",
    "--add-label",
    "--remove-label",
    "--add-reviewer",
    "--remove-reviewer",
    "--add-project",
    "--remove-project",
    "-d",
    "--description",
    "--sha",
    "--squash-message",
    "--message",
    "--target-branch",
    "--source-branch",
    "-s",
    "--unassign",
    "--unlabel",
];

/// Whether `flag` is a boolean switch for this verb although
/// [`VALUE_FLAGS`] lists it, because another verb gives the same letter a
/// value: `gh pr merge -d|-m|-r|-s` are `--delete-branch`, `--merge`,
/// `--rebase` and `--squash` (<https://cli.github.com/manual/gh_pr_merge>),
/// `gh pr create -d` is `--draft` (<https://cli.github.com/manual/gh_pr_create>),
/// and `glab mr merge -d|-r|-s` are `--remove-source-branch`, `--rebase` and
/// `--squash` (<https://gitlab.com/gitlab-org/cli/-/blob/main/docs/source/mr/merge.md>).
/// Treating one as taking a value would swallow the request selector after it
/// (`gh pr merge -s 42`), and the request would then be taken for the current
/// branch's.
fn is_boolean_shorthand(forge_kind: BadgeForgeKind, verb: &str, flag: &str) -> bool {
    match (forge_kind, verb) {
        (BadgeForgeKind::Github, "merge") => matches!(flag, "-d" | "-m" | "-r" | "-s"),
        (BadgeForgeKind::Github, "create") => flag == "-d",
        (BadgeForgeKind::Gitlab, "merge" | "accept") => matches!(flag, "-d" | "-r" | "-s"),
        _ => false,
    }
}

/// Whether `flag` names the request's base (target) branch for this verb:
///
/// - `gh pr create` and `gh pr edit`: `-B` / `--base`
///   (<https://cli.github.com/manual/gh_pr_create>,
///   <https://cli.github.com/manual/gh_pr_edit>);
/// - `glab mr create` (and its alias `new`): `-b` / `--target-branch`
///   (<https://gitlab.com/gitlab-org/cli/-/blob/main/docs/source/mr/create.md>);
/// - `glab mr update`: `--target-branch`
///   (<https://gitlab.com/gitlab-org/cli/-/blob/main/docs/source/mr/update.md>).
///
/// The letters are per CLI and verb: `gh`'s `-b` is `--body`, and no merge
/// command takes a base.
fn base_branch_flag(forge_kind: BadgeForgeKind, verb: &str, flag: &str) -> bool {
    match (forge_kind, verb) {
        (BadgeForgeKind::Github, "create" | "edit") => matches!(flag, "-B" | "--base"),
        (BadgeForgeKind::Gitlab, "create" | "new") => matches!(flag, "-b" | "--target-branch"),
        (BadgeForgeKind::Gitlab, "update") => flag == "--target-branch",
        _ => false,
    }
}

/// The file name of an argv[0] or executable path, without a `.exe` suffix.
fn program_name(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let lower = name.to_ascii_lowercase();
    lower.strip_suffix(".exe").map(str::to_string).unwrap_or(lower)
}

/// Recognize a forge CLI pull/merge-request command from its `argv`
/// (`args[0]` is the program). Returns `None` for any other command,
/// including read-only ones (`gh pr view`, `gh pr list`, `glab mr list`).
pub fn classify(args: &[String]) -> Option<ForgeCommand> {
    let program = program_name(args.first()?);
    let (forge_kind, noun) = match program.as_str() {
        "gh" => (BadgeForgeKind::Github, "pr"),
        "glab" | "gitlab-cli" => (BadgeForgeKind::Gitlab, "mr"),
        _ => return None,
    };
    // The noun and verb are the first two positional words.
    let mut words = Vec::new();
    let mut repo_flag: Option<String> = None;
    let mut positionals = Vec::new();
    let mut pending_value_flag: Option<String> = None;
    // Every flag the command line gives a value, in order: a flag may come
    // before the verb, so which one names the base is decided afterwards.
    let mut flag_values: Vec<(String, String)> = Vec::new();
    for arg in &args[1..] {
        if let Some(flag) = pending_value_flag.take() {
            if matches!(flag.as_str(), "-R" | "--repo") {
                repo_flag = Some(arg.clone());
            }
            flag_values.push((flag, arg.clone()));
            continue;
        }
        if let Some((flag, value)) = arg.split_once('=').filter(|(f, _)| f.starts_with('-')) {
            if matches!(flag, "-R" | "--repo") {
                repo_flag = Some(value.to_string());
            }
            flag_values.push((flag.to_string(), value.to_string()));
            continue;
        }
        // A short flag with its value attached (`-Brelease`), which both CLIs
        // accept (they parse flags with spf13/pflag,
        // <https://github.com/spf13/pflag#command-line-flag-syntax>). Only a
        // base flag reads it; for any other flag it is ignored as before.
        if let Some(rest) = arg.strip_prefix('-').filter(|rest| !rest.starts_with('-')) {
            if let Some(letter) = rest.chars().next().filter(|_| rest.len() > 1) {
                let value = &rest[letter.len_utf8()..];
                flag_values.push((format!("-{letter}"), value.to_string()));
            }
        }
        if arg.starts_with('-') && arg.len() > 1 {
            let verb = words.get(1).copied().unwrap_or_default();
            if VALUE_FLAGS.contains(&arg.as_str()) && !is_boolean_shorthand(forge_kind, verb, arg) {
                pending_value_flag = Some(arg.clone());
            }
            continue;
        }
        if words.len() < 2 {
            words.push(arg.as_str());
        } else {
            positionals.push(arg.as_str());
        }
    }
    if words.first() != Some(&noun) {
        return None;
    }
    let state = match (forge_kind, *words.get(1)?) {
        (_, "create") | (BadgeForgeKind::Gitlab, "new") => BadgePullRequestState::Opened,
        (_, "merge") | (BadgeForgeKind::Gitlab, "accept") => BadgePullRequestState::Merged,
        (BadgeForgeKind::Github, "edit" | "ready" | "reopen")
        | (BadgeForgeKind::Gitlab, "update" | "reopen") => BadgePullRequestState::Updated,
        _ => return None,
    };
    let mut selector_number = None;
    let mut selector_repo =
        repo_flag.as_deref().and_then(|value| repo_flag_identity(forge_kind, value));
    let selector = positionals.first().copied();
    if state != BadgePullRequestState::Opened {
        if let Some(selector) = selector {
            if let Some(reference) = parse_url_reference(forge_kind, selector) {
                selector_number = Some(reference.number);
                if reference.canonical_repo.is_some() {
                    selector_repo = reference.canonical_repo;
                }
            } else {
                selector_number =
                    selector.trim_start_matches(['#', '!']).parse::<u64>().ok().filter(|n| *n > 0);
            }
        }
    }
    // The last base flag wins, as it does for the CLIs' own flag parsing.
    let verb = words.get(1).copied().unwrap_or_default();
    let base_branch = flag_values
        .iter()
        .rev()
        .find(|(flag, _)| base_branch_flag(forge_kind, verb, flag))
        .map(|(_, value)| value.clone())
        .filter(|value| is_plain_ref_name(value));
    Some(ForgeCommand {
        forge_kind,
        state,
        selector_number,
        selector_repo,
        targets_current_branch: state == BadgePullRequestState::Opened || selector.is_none(),
        base_branch,
    })
}

/// The canonical repository named by a `-R/--repo` value: a URL, or
/// `[HOST/]OWNER/REPO` (GitLab: `[HOST/]GROUP/…/PROJECT`). Without a host the
/// CLI's default host is assumed (`github.com` / `gitlab.com`).
fn repo_flag_identity(forge_kind: BadgeForgeKind, value: &str) -> Option<String> {
    if value.contains("://") {
        return canonicalize_remote(value);
    }
    let segments: Vec<&str> = value.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 2 {
        return None;
    }
    let has_host = segments.len() >= 3 && segments[0].contains('.');
    let url = if has_host {
        format!("https://{value}")
    } else {
        let host = match forge_kind {
            BadgeForgeKind::Gitlab => "gitlab.com",
            _ => "github.com",
        };
        format!("https://{host}/{value}")
    };
    canonicalize_remote(&url)
}

// The request patterns. Each is a literal the tests compile; one that failed
// to compile would yield `None` and so could only under-attribute.
fn github_url() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(https?://[^\s/]+/[^\s/]+/[^\s/]+)/pull/(\d+)").ok())
        .as_ref()
}

fn gitlab_url() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(https?://[^\s]+?)/-/merge_requests/(\d+)").ok())
        .as_ref()
}

fn github_short() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)pull request (?:([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+))?#(\d+)").ok()
    })
    .as_ref()
}

fn gitlab_short() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:^|[\s(])!(\d+)\b").ok()).as_ref()
}

/// A request URL's repository and number (`…/OWNER/REPO/pull/N`,
/// `…/GROUP/PROJECT/-/merge_requests/N`).
fn parse_url_reference(forge_kind: BadgeForgeKind, text: &str) -> Option<ForgeReference> {
    let pattern = match forge_kind {
        BadgeForgeKind::Gitlab => gitlab_url(),
        _ => github_url(),
    }?;
    let captures = pattern.captures(text)?;
    let number = captures.get(2)?.as_str().parse::<u64>().ok().filter(|n| *n > 0)?;
    Some(ForgeReference {
        canonical_repo: canonicalize_remote(captures.get(1)?.as_str()),
        number,
    })
}

/// Read the request a forge CLI command reports in its output: a request URL
/// first, else the CLI's short form (`pull request OWNER/REPO#N`,
/// `pull request #N`, `!N`).
pub fn parse_output_reference(forge_kind: BadgeForgeKind, output: &str) -> Option<ForgeReference> {
    if let Some(reference) = parse_url_reference(forge_kind, output) {
        return Some(reference);
    }
    match forge_kind {
        BadgeForgeKind::Gitlab => {
            let captures = gitlab_short()?.captures(output)?;
            let number = captures.get(1)?.as_str().parse::<u64>().ok().filter(|n| *n > 0)?;
            Some(ForgeReference {
                canonical_repo: None,
                number,
            })
        }
        _ => {
            let captures = github_short()?.captures(output)?;
            let number = captures.get(2)?.as_str().parse::<u64>().ok().filter(|n| *n > 0)?;
            Some(ForgeReference {
                canonical_repo: captures.get(1).and_then(|repo| {
                    canonicalize_remote(&format!("https://github.com/{}", repo.as_str()))
                }),
                number,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn the_patterns_compile() {
        for pattern in [github_url(), gitlab_url(), github_short(), gitlab_short()] {
            let pattern = pattern.expect("pattern compiles");
            assert!(!pattern.is_match(""), "{pattern}");
        }
    }

    #[test]
    fn gh_pr_create_is_an_opened_request_on_the_current_branch() {
        let command =
            classify(&argv("/usr/bin/gh pr create --title fix --body done")).expect("gh pr create");
        assert_eq!(command.forge_kind, BadgeForgeKind::Github);
        assert_eq!(command.state, BadgePullRequestState::Opened);
        assert!(command.targets_current_branch);
        assert_eq!(command.selector_number, None);
        let reference = parse_output_reference(
            BadgeForgeKind::Github,
            "Creating pull request for feature into main in org/repo\n\nhttps://github.com/Org/Repo/pull/42\n",
        )
        .expect("URL in output");
        assert_eq!(reference.number, 42);
        assert_eq!(
            reference.canonical_repo.as_deref(),
            Some("github.com/org/repo")
        );
    }

    #[test]
    fn gh_pr_merge_reads_number_url_and_repo_flag() {
        let by_number = classify(&argv("gh pr merge 17 --squash -R octo/widgets")).expect("merge");
        assert_eq!(by_number.state, BadgePullRequestState::Merged);
        assert_eq!(by_number.selector_number, Some(17));
        assert_eq!(
            by_number.selector_repo.as_deref(),
            Some("github.com/octo/widgets")
        );
        assert!(!by_number.targets_current_branch);

        let by_url = classify(&argv(
            "gh pr merge https://github.example.com/a/b/pull/9 --merge",
        ))
        .expect("merge url");
        assert_eq!(by_url.selector_number, Some(9));
        assert_eq!(
            by_url.selector_repo.as_deref(),
            Some("github.example.com/a/b")
        );

        let current = classify(&argv("gh pr merge --squash --subject 12")).expect("merge current");
        assert_eq!(
            current.selector_number, None,
            "a flag value is not a selector"
        );
        assert!(current.targets_current_branch);

        let with_host = classify(&argv("gh pr edit 3 --repo=ghe.corp/team/app")).expect("edit");
        assert_eq!(with_host.state, BadgePullRequestState::Updated);
        assert_eq!(
            with_host.selector_repo.as_deref(),
            Some("ghe.corp/team/app")
        );
        assert_eq!(with_host.selector_number, Some(3));
    }

    #[test]
    fn merge_switches_never_swallow_the_request_selector() {
        for line in [
            "gh pr merge -s 42",
            "gh pr merge -d -m 42",
            "gh pr merge -r 42",
            "glab mr merge -s -d 42",
            "glab mr accept -r !42",
        ] {
            let command = classify(&argv(line)).expect(line);
            assert_eq!(command.state, BadgePullRequestState::Merged, "{line}");
            assert_eq!(command.selector_number, Some(42), "{line}");
            assert!(!command.targets_current_branch, "{line}");
        }
        // Where the letter does take a value, it still does.
        let edit = classify(&argv("gh pr edit -m v2 7")).expect("edit");
        assert_eq!(edit.selector_number, Some(7));
        let message = classify(&argv("glab mr merge -m 42")).expect("merge -m");
        assert_eq!(
            message.selector_number, None,
            "glab's -m is --message: 42 is its value"
        );
        assert!(message.targets_current_branch);
    }

    /// The base branch is read from `gh pr create|edit -B/--base` and `glab
    /// mr create -b/--target-branch` / `mr update --target-branch`, in every
    /// spelling the CLIs accept, the last one winning; it is absent when the
    /// command names none, for a command that takes no base, and for a name
    /// that is not a plain ref name.
    #[test]
    fn base_branch_is_read_from_the_command_line() {
        let base = |line: &str| classify(&argv(line)).expect(line).base_branch;
        for line in [
            "gh pr create --base release --title x",
            "gh pr create --base=release",
            "gh pr create -B release",
            "gh pr create -Brelease",
            "gh -R octo/widgets pr create -B main --base release",
            "gh pr edit 42 --base release",
            "glab mr create --target-branch release --fill",
            "glab mr create -b release",
            "glab mr new --target-branch=release",
            "glab mr update 4 --target-branch release",
        ] {
            assert_eq!(base(line).as_deref(), Some("release"), "{line}");
        }
        assert_eq!(
            base("gh pr create --base release/1.2").as_deref(),
            Some("release/1.2")
        );
        for line in [
            // No base named: the forge's default applies, unknown here.
            "gh pr create --title fix --body done",
            "glab mr create --fill --yes",
            // gh's -b is --body, not a base.
            "gh pr create -b release",
            // glab mr update has no -b.
            "glab mr update 4 -b release",
            // A merge takes no base.
            "gh pr merge 42 --squash",
            // Unsafe names are never recorded.
            "gh pr create --base=-x",
            "gh pr create --base=--upload-pack=evil",
            "gh pr create --base a..b",
            "gh pr create --base main^",
            "gh pr create --base @{u}",
            "gh pr create --base=",
        ] {
            assert_eq!(base(line), None, "{line}");
        }
        // The base flag's value is still never taken for the selector.
        let edit = classify(&argv("gh pr edit -B release 7")).expect("edit");
        assert_eq!(edit.selector_number, Some(7));
        assert_eq!(edit.base_branch.as_deref(), Some("release"));
    }

    #[test]
    fn gh_merge_output_short_reference() {
        let reference = parse_output_reference(
            BadgeForgeKind::Github,
            "✓ Squashed and merged pull request octo/widgets#17 (Fix the thing)\n",
        )
        .expect("short form");
        assert_eq!(reference.number, 17);
        assert_eq!(
            reference.canonical_repo.as_deref(),
            Some("github.com/octo/widgets")
        );
        let bare = parse_output_reference(BadgeForgeKind::Github, "✓ Merged pull request #5 (x)")
            .expect("bare");
        assert_eq!(bare.number, 5);
        assert_eq!(bare.canonical_repo, None);
    }

    #[test]
    fn glab_mr_commands_and_references() {
        let create = classify(&argv("glab mr create --fill --yes")).expect("glab mr create");
        assert_eq!(create.forge_kind, BadgeForgeKind::Gitlab);
        assert_eq!(create.state, BadgePullRequestState::Opened);
        let reference = parse_output_reference(
            BadgeForgeKind::Gitlab,
            "!12 Add feature (feature)\n https://gitlab.com/group/sub/project/-/merge_requests/12\n",
        )
        .expect("MR URL");
        assert_eq!(reference.number, 12);
        assert_eq!(
            reference.canonical_repo.as_deref(),
            Some("gitlab.com/group/sub/project")
        );

        let merge = classify(&argv("gitlab-cli mr merge !12 --squash")).expect("merge");
        assert_eq!(merge.state, BadgePullRequestState::Merged);
        assert_eq!(merge.selector_number, Some(12));
        let update = classify(&argv("glab mr update 4 --title x")).expect("update");
        assert_eq!(update.state, BadgePullRequestState::Updated);

        let short = parse_output_reference(BadgeForgeKind::Gitlab, "✓ Merged !33").expect("short");
        assert_eq!(short.number, 33);
    }

    #[test]
    fn other_commands_are_not_forge_requests() {
        for line in [
            "gh pr view 3",
            "gh pr list",
            "gh issue create",
            "gh repo clone a/b",
            "glab mr list",
            "git commit -m x",
            "ghx pr create",
            "gh",
        ] {
            assert_eq!(classify(&argv(line)), None, "{line}");
        }
        assert_eq!(
            parse_output_reference(BadgeForgeKind::Github, "no reference here"),
            None
        );
        assert_eq!(
            parse_output_reference(BadgeForgeKind::Github, "pull request #0"),
            None
        );
    }
}
