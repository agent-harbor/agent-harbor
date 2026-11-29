// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `forge.provider@1.1`: the branch, comparison and pull-request-check reads
//! (`specs/Forge-CI-Provider-Contracts.md` § `forge.provider@1`, "Refs,
//! comparisons and pull request checks (1.1)"; the operator's decision (2) of
//! 2026-11-22, milestones/2026-11-04-Promotion-Monitor.milestones.org PMON-M4).
//!
//! Four optional methods, each present iff a capability flag says so, so a
//! 1.0 provider (the X9c `github` and `gitlab` reference plugins) stays
//! conformant without them:
//!
//! | method                 | flag        | returns                                 |
//! |------------------------|-------------|-----------------------------------------|
//! | `getBranches`          | `refs`      | `{ items: (BranchTip \| null)[] }`      |
//! | `listBranches`         | `refs`      | `{ items: Branch[], truncated? }`       |
//! | `compareRefs`          | `compare`   | `RefComparison \| null`                 |
//! | `listPullRequestHeads` | `prChecks`  | `{ items: PullRequestHead[] }`          |
//!
//! This module holds the serialized shapes (the contract is the JSON, not a
//! language) and the argument checks every implementation applies; the core's
//! GitHub implementation is `ah_rest_server::plugin_forge_github`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::providers::PrState;
use crate::services::RepoRef;

/// The interface these methods extend.
pub const FORGE_PROVIDER_INTERFACE: &str = "forge.provider";
/// The minor of `forge.provider@1` that adds them.
pub const FORGE_REFS_MINOR: u32 = 1;

/// `id()` over the wire: answers `{ value: "<forge>" }`.
pub const METHOD_ID: &str = "id";
/// `capabilities()` over the wire: answers `{ value: ForgeCapabilities }`.
pub const METHOD_CAPABILITIES: &str = "capabilities";
/// The tip of each named branch.
pub const METHOD_GET_BRANCHES: &str = "getBranches";
/// The branches whose name starts with a prefix.
pub const METHOD_LIST_BRANCHES: &str = "listBranches";
/// Ahead / behind between two refs.
pub const METHOD_COMPARE_REFS: &str = "compareRefs";
/// The newest pull requests into a base branch, with their head's checks.
pub const METHOD_LIST_PULL_REQUEST_HEADS: &str = "listPullRequestHeads";

/// The most names one `getBranches` call may ask for.
pub const GET_BRANCHES_MAX_NAMES: usize = 20;
/// `listBranches` `first` when the caller gives none.
pub const LIST_BRANCHES_DEFAULT_FIRST: u32 = 30;
/// The largest `listBranches` `first`.
pub const LIST_BRANCHES_MAX_FIRST: u32 = 100;
/// `listPullRequestHeads` `last` when the caller gives none.
pub const PULL_REQUEST_HEADS_DEFAULT_LAST: u32 = 5;
/// The largest `listPullRequestHeads` `last`.
pub const PULL_REQUEST_HEADS_MAX_LAST: u32 = 50;

/// A branch and its tip commit (`getBranches`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchTip {
    /// The branch name, without `refs/heads/`.
    pub name: String,
    /// The tip commit.
    pub sha: String,
    /// The tip commit's committer date, when the forge reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_at: Option<String>,
}

/// A branch of a `listBranches` answer: its tip and, when the call named a
/// `compareTo` ref, how many of its commits that ref lacks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Branch {
    /// The branch name, without `refs/heads/`.
    pub name: String,
    /// The tip commit.
    pub sha: String,
    /// The tip commit's committer date, when the forge reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_at: Option<String>,
    /// The commits of this branch that `compareTo` lacks (0: the branch is
    /// contained in it). Absent when no `compareTo` was given or it does not
    /// exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead_by: Option<u64>,
}

/// `compareRefs(base, head)`: the `base...head` comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefComparison {
    /// Commits `head` has that `base` lacks.
    pub ahead_by: u64,
    /// Commits `base` has that `head` lacks.
    pub behind_by: u64,
}

/// The combined state of a commit's checks (GitHub's `StatusCheckRollup`
/// states, lower-cased).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckState {
    Success,
    Failure,
    Error,
    Pending,
    Expected,
}

impl CheckState {
    /// Parse a forge's rollup state (any case); `None` for one this contract
    /// does not know.
    pub fn parse(state: &str) -> Option<Self> {
        match state.to_ascii_lowercase().as_str() {
            "success" => Some(Self::Success),
            "failure" => Some(Self::Failure),
            "error" => Some(Self::Error),
            "pending" => Some(Self::Pending),
            "expected" => Some(Self::Expected),
            _ => None,
        }
    }
}

/// A pull request's head commit as `listPullRequestHeads` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestHeadCommit {
    /// The head commit's committer date, when the forge reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_at: Option<String>,
    /// The combined state of its checks; `null` when it has none.
    pub checks: Option<CheckState>,
}

/// One pull request of a `listPullRequestHeads` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestHead {
    pub number: u64,
    pub url: String,
    pub state: PrState,
    /// The head branch name.
    pub head_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    /// Its head commit; absent when the forge returned none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<PullRequestHeadCommit>,
}

/// One parsed call of the 1.1 methods, its arguments checked.
#[derive(Debug, Clone, PartialEq)]
pub enum RefsCall {
    GetBranches {
        repo: RepoRef,
        names: Vec<String>,
    },
    ListBranches {
        repo: RepoRef,
        prefix: String,
        first: u32,
        compare_to: Option<String>,
    },
    CompareRefs {
        repo: RepoRef,
        base: String,
        head: String,
    },
    ListPullRequestHeads {
        repo: RepoRef,
        base: String,
        last: u32,
    },
}

impl RefsCall {
    /// The repository the call reads.
    pub fn repo(&self) -> &RepoRef {
        match self {
            RefsCall::GetBranches { repo, .. }
            | RefsCall::ListBranches { repo, .. }
            | RefsCall::CompareRefs { repo, .. }
            | RefsCall::ListPullRequestHeads { repo, .. } => repo,
        }
    }

    /// Parse the wire arguments of `method` (an object with `repo` and the
    /// method's own fields). `Ok(None)` when `method` is not one of the 1.1
    /// methods; `Err` with a sentence for a person when an argument is
    /// missing or not one the contract allows.
    pub fn parse(method: &str, args: &Value) -> Result<Option<Self>, String> {
        let call = match method {
            METHOD_GET_BRANCHES => {
                let names = args
                    .get("names")
                    .and_then(Value::as_array)
                    .ok_or("getBranches needs `names`, an array of branch names")?;
                if names.is_empty() || names.len() > GET_BRANCHES_MAX_NAMES {
                    return Err(format!(
                        "getBranches takes 1 to {GET_BRANCHES_MAX_NAMES} names, got {}",
                        names.len()
                    ));
                }
                let names = names
                    .iter()
                    .map(|n| ref_name(n.as_str(), "names[]"))
                    .collect::<Result<Vec<_>, _>>()?;
                RefsCall::GetBranches {
                    repo: repo_arg(args)?,
                    names,
                }
            }
            METHOD_LIST_BRANCHES => RefsCall::ListBranches {
                repo: repo_arg(args)?,
                prefix: ref_name(args.get("prefix").and_then(Value::as_str), "prefix")?,
                first: bounded(
                    args.get("first"),
                    "first",
                    LIST_BRANCHES_DEFAULT_FIRST,
                    LIST_BRANCHES_MAX_FIRST,
                )?,
                compare_to: match args.get("compareTo") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(ref_name(v.as_str(), "compareTo")?),
                },
            },
            METHOD_COMPARE_REFS => RefsCall::CompareRefs {
                repo: repo_arg(args)?,
                base: ref_name(args.get("base").and_then(Value::as_str), "base")?,
                head: ref_name(args.get("head").and_then(Value::as_str), "head")?,
            },
            METHOD_LIST_PULL_REQUEST_HEADS => RefsCall::ListPullRequestHeads {
                repo: repo_arg(args)?,
                base: ref_name(args.get("base").and_then(Value::as_str), "base")?,
                last: bounded(
                    args.get("last"),
                    "last",
                    PULL_REQUEST_HEADS_DEFAULT_LAST,
                    PULL_REQUEST_HEADS_MAX_LAST,
                )?,
            },
            _ => return Ok(None),
        };
        Ok(Some(call))
    }
}

/// `args.repo`: a `RepoRef` whose owner and name are forge identifiers.
fn repo_arg(args: &Value) -> Result<RepoRef, String> {
    let repo: RepoRef = args
        .get("repo")
        .cloned()
        .ok_or("the call needs `repo` ({ provider, owner, name })")
        .and_then(|v| {
            serde_json::from_value(v).map_err(|_| "`repo` is not { provider, owner, name }")
        })?;
    for (what, part) in [("owner", &repo.owner), ("name", &repo.name)] {
        if !is_repo_part(part) {
            return Err(format!(
                "`repo.{what}` must be 1 to 100 of A-Z a-z 0-9 . _ -"
            ));
        }
    }
    Ok(repo)
}

/// Whether `s` can be a repository owner or name: 1 to 100 ASCII letters,
/// digits, `.`, `_` or `-` (what GitHub and GitLab allow, and nothing that
/// could change the meaning of a query or a URL).
pub fn is_repo_part(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

/// A branch name, prefix or ref argument: 1 to 255 bytes with no control
/// character, space, `~ ^ : ? * [ \` and not starting with `-` or `/`
/// (a subset of `git check-ref-format`).
fn ref_name(value: Option<&str>, what: &str) -> Result<String, String> {
    let s = value.ok_or_else(|| format!("`{what}` must be a branch name"))?;
    let ok = !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('-')
        && !s.starts_with('/')
        && !s.contains("..")
        && s.chars().all(|c| {
            !c.is_control() && !matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        });
    if ok {
        Ok(s.to_string())
    } else {
        Err(format!("`{what}` is not a branch name"))
    }
}

/// An optional count between 1 and `max`, `default` when absent.
fn bounded(value: Option<&Value>, what: &str, default: u32, max: u32) -> Result<u32, String> {
    match value {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=u64::from(max)).contains(n))
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| format!("`{what}` must be a whole number from 1 to {max}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn repo() -> Value {
        json!({ "provider": "github", "owner": "metacraft-labs", "name": "nim-shm-queue" })
    }

    #[test]
    fn parses_each_method_with_its_defaults() {
        let call = RefsCall::parse(
            METHOD_LIST_BRANCHES,
            &json!({ "repo": repo(), "prefix": "agents-to-dev-", "compareTo": "dev" }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            call,
            RefsCall::ListBranches {
                repo: serde_json::from_value(repo()).unwrap(),
                prefix: "agents-to-dev-".into(),
                first: LIST_BRANCHES_DEFAULT_FIRST,
                compare_to: Some("dev".into()),
            }
        );
        let prs = RefsCall::parse(
            METHOD_LIST_PULL_REQUEST_HEADS,
            &json!({ "repo": repo(), "base": "dev" }),
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            prs,
            RefsCall::ListPullRequestHeads { last: 5, .. }
        ));
        assert_eq!(
            RefsCall::parse("listCommits", &json!({ "repo": repo() })).unwrap(),
            None
        );
    }

    #[test]
    fn refuses_arguments_outside_the_contract() {
        let bad = [
            (METHOD_GET_BRANCHES, json!({ "repo": repo(), "names": [] })),
            (
                METHOD_GET_BRANCHES,
                json!({ "repo": repo(), "names": ["a b"] }),
            ),
            (
                METHOD_COMPARE_REFS,
                json!({ "repo": repo(), "base": "dev", "head": "../x" }),
            ),
            (
                METHOD_LIST_BRANCHES,
                json!({ "repo": repo(), "prefix": "a", "first": 101 }),
            ),
            (
                METHOD_LIST_PULL_REQUEST_HEADS,
                json!({ "repo": repo(), "base": "dev", "last": 0 }),
            ),
            (
                METHOD_COMPARE_REFS,
                json!({ "repo": { "provider": "github", "owner": "a\") { x }", "name": "b" }, "base": "dev", "head": "agents" }),
            ),
        ];
        for (method, args) in bad {
            assert!(RefsCall::parse(method, &args).is_err(), "{method} {args}");
        }
    }

    #[test]
    fn serializes_the_contract_shapes() {
        let head = PullRequestHead {
            number: 13,
            url: "https://github.com/o/r/pull/13".into(),
            state: PrState::Open,
            head_ref: "agents-to-dev-2026-10-03".into(),
            merged_at: None,
            head: Some(PullRequestHeadCommit {
                committed_at: None,
                checks: Some(CheckState::Failure),
            }),
        };
        assert_eq!(
            serde_json::to_value(&head).unwrap(),
            json!({
                "number": 13, "url": "https://github.com/o/r/pull/13", "state": "open",
                "headRef": "agents-to-dev-2026-10-03", "head": { "checks": "failure" }
            })
        );
        assert_eq!(CheckState::parse("SUCCESS"), Some(CheckState::Success));
        assert_eq!(CheckState::parse("NEUTRAL"), None);
    }
}
