// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Protocol 1.7: the `repositories.read` capability's query and interest
//! registration, and protocol 1.8 (RSF-M4): the query's branch prefix, the
//! comparison of a base with many heads and the change notice
//! (`specs/Plugin-Framework.md` § Host Capabilities, "Repositories read";
//! `specs/Repository-State-Fetcher.md` § "Promotion monitor (plugin capability
//! `repositories.read`, RSF-M3)" and § "Promotion monitor, part two:
//! prefixes, comparisons and change notices (RSF-M4)").
//!
//! A plugin granted `repositories.read` names a repository by forge URL; the
//! host sends a `repositories/query` line tagged with the tenant of the worker
//! that asked, and the core answers one `repositories/result` from the
//! repository state fetcher's model of that tenant's organization: each
//! remote of the URL's canonical form with its state, its error (user info
//! removed), when its state was last confirmed, its default branch and tip and
//! its branches, and the ahead/behind and containment relations the query
//! asked for between named branches or commits of that remote. Nothing else
//! of a mirror is reachable: no object content, no diff, no Git command.
//!
//! A plugin may also register **interest** in a repository by forge URL
//! (`repositories/register`, answered by one `repositories/register-result`),
//! but only in a repository its own current, validated options for that
//! tenant name in a field marked `format: repository-url`
//! ([`crate::plugin_options::repository_url_values`]); the repository then
//! joins the fetcher's set, at most [`REPOSITORY_INTERESTS_MAX`] per plugin
//! per tenant.
//!
//! Protocol 1.8 adds an optional `branchPrefix` to the query (only the
//! branches whose names start with it), `repositories/compare` answered by
//! one `repositories/compare-result` (per remote and head: how many commits
//! the head has that a base lacks, the reverse, and the head tip's committer
//! date), and the `repositories/changed` notification the core sends a
//! plugin's worker when a repository it holds interest in changes.
//!
//! Every params struct keeps unknown fields (`extra`), as every protocol
//! message does, so a newer minor's fields survive an older peer.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The Host→Core request method of the `repositories.read` capability
/// (protocol 1.7).
pub const REPOSITORIES_QUERY_METHOD: &str = "repositories/query";
/// The Core→Host reply to a [`REPOSITORIES_QUERY_METHOD`] request (protocol
/// 1.7).
pub const REPOSITORIES_RESULT_METHOD: &str = "repositories/result";

/// [`RepositoriesQueryError::code`]: the plugin was not granted
/// `repositories.read` (its manifest does not declare
/// `"repositories": ["read"]`, or it is not enabled for the tenant that
/// asked).
pub const REPOSITORIES_ERROR_NOT_GRANTED: &str = "not-granted";
/// [`RepositoriesQueryError::code`]: the query came from a shared-tier
/// execution, which has no tenant whose repositories it could read.
pub const REPOSITORIES_ERROR_SHARED_TIER: &str = "shared-tier";
/// [`RepositoriesQueryError::code`]: the query is malformed: no request id or
/// plugin, a URL with no canonical form or longer than
/// [`REPOSITORY_URL_MAX_BYTES`], more than [`REPOSITORY_RELATIONS_MAX`]
/// relations, or a relation of an unknown kind or without its two revisions.
pub const REPOSITORIES_ERROR_INVALID: &str = "invalid";
/// [`RepositoriesQueryError::code`]: no repository state fetcher runs where
/// the query was answered (it is disabled, or the server has no state
/// directory), or the core did not answer in time (a core of an older minor
/// drops the method, and the host answers this itself). Repository state is
/// unavailable, which is not the same as empty.
pub const REPOSITORIES_ERROR_UNAVAILABLE: &str = "unavailable";
/// [`RepositoriesQueryError::code`]: reading the model or a mirror failed
/// this time.
pub const REPOSITORIES_ERROR_FAILED: &str = "failed";

/// The longest repository URL a query may name, in bytes.
pub const REPOSITORY_URL_MAX_BYTES: usize = 2048;
/// The most relations one query may ask for.
pub const REPOSITORY_RELATIONS_MAX: usize = 64;
/// The longest revision (a branch name or a commit id) a relation may name,
/// in bytes.
pub const REPOSITORY_REVISION_MAX_BYTES: usize = 255;
/// The most branches one remote of a [`RepositoriesResultParams`] carries: the
/// first ones by name, with `branchesTruncated` set when it has more.
pub const REPOSITORY_BRANCHES_MAX: usize = 1000;
/// The longest `branchPrefix` a query or a comparison may name, in bytes
/// (protocol 1.8).
pub const REPOSITORY_BRANCH_PREFIX_MAX_BYTES: usize = 255;
/// The most heads one `repositories/compare` may list (protocol 1.8).
pub const REPOSITORY_COMPARE_HEADS_MAX: usize = 64;

/// [`RelationQuery::kind`]: how far two revisions have diverged (`a`, `b`).
pub const RELATION_AHEAD_BEHIND: &str = "ahead-behind";
/// [`RelationQuery::kind`]: whether `commit` is reachable from `tip`.
pub const RELATION_CONTAINS: &str = "contains";

/// One relation a query asks for, between two revisions of the repository.
/// A revision is a branch of the remote, as the model names it, or a full
/// commit id (40 or 64 hexadecimal digits); anything else answers unknown.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RelationQuery {
    /// [`RELATION_AHEAD_BEHIND`] (with `a` and `b`) or [`RELATION_CONTAINS`]
    /// (with `tip` and `commit`).
    pub kind: String,
    /// `ahead-behind`: the revision whose own commits are counted as ahead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a: Option<String>,
    /// `ahead-behind`: the revision whose own commits are counted as behind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b: Option<String>,
    /// `contains`: the revision whose history is searched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tip: Option<String>,
    /// `contains`: the revision searched for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RelationQuery {
    /// An `ahead-behind` relation between `a` and `b`.
    pub fn ahead_behind(a: impl Into<String>, b: impl Into<String>) -> Self {
        Self {
            kind: RELATION_AHEAD_BEHIND.to_string(),
            a: Some(a.into()),
            b: Some(b.into()),
            tip: None,
            commit: None,
            extra: Map::new(),
        }
    }

    /// A `contains` relation: whether `commit` is reachable from `tip`.
    pub fn contains(tip: impl Into<String>, commit: impl Into<String>) -> Self {
        Self {
            kind: RELATION_CONTAINS.to_string(),
            a: None,
            b: None,
            tip: Some(tip.into()),
            commit: Some(commit.into()),
            extra: Map::new(),
        }
    }

    /// The relation's two revisions in the order its kind names them
    /// (`(a, b)` or `(tip, commit)`), or why the relation is malformed: an
    /// unknown kind, a revision missing, empty or longer than
    /// [`REPOSITORY_REVISION_MAX_BYTES`].
    pub fn revisions(&self) -> Result<(&str, &str), String> {
        let (first, second, names) = match self.kind.as_str() {
            RELATION_AHEAD_BEHIND => (&self.a, &self.b, ("a", "b")),
            RELATION_CONTAINS => (&self.tip, &self.commit, ("tip", "commit")),
            other => return Err(format!("unknown relation kind {other:?}")),
        };
        let check = |value: &Option<String>, name: &str| -> Result<(), String> {
            match value.as_deref() {
                None | Some("") => Err(format!("a {} relation needs `{name}`", self.kind)),
                Some(v) if v.len() > REPOSITORY_REVISION_MAX_BYTES => Err(format!(
                    "`{name}` of a {} relation is longer than {REPOSITORY_REVISION_MAX_BYTES} bytes",
                    self.kind
                )),
                Some(_) => Ok(()),
            }
        };
        check(first, names.0)?;
        check(second, names.1)?;
        Ok((
            first.as_deref().unwrap_or_default(),
            second.as_deref().unwrap_or_default(),
        ))
    }
}

/// `repositories/query` — Host→Core (protocol 1.7): a plugin granted
/// `repositories.read` asks about one repository, by forge URL, of the tenant
/// it runs for. The envelope's routing tag names that tenant (`scope:
/// "tenant"`, `tenant`); a shared-tier envelope is refused. The core answers
/// with one [`RepositoriesResultParams`] echoing `requestId`. Read-only: there
/// is no write method.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepositoriesQueryParams {
    /// Chosen by the host, unique among its pending queries; echoed back.
    pub request_id: String,
    /// The plugin asking (its manifest `id`).
    pub plugin: String,
    /// The repository's forge URL, in any spelling Git accepts
    /// (`git@host:o/r.git`, `https://host/o/r`, ...); canonicalized by the
    /// core. At most [`REPOSITORY_URL_MAX_BYTES`].
    pub url: String,
    /// The relations to answer for each remote, at most
    /// [`REPOSITORY_RELATIONS_MAX`]; absent asks for none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<RelationQuery>,
    /// Protocol 1.8: list only the branches whose names start with this
    /// prefix (at most [`REPOSITORY_BRANCH_PREFIX_MAX_BYTES`]); absent lists
    /// every branch, as in 1.7. Either way at most
    /// [`REPOSITORY_BRANCHES_MAX`] by name, with `branchesTruncated` when
    /// more match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_prefix: Option<String>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One answered relation, echoing what was asked. `known` is false when the
/// remote's model or mirror does not hold one of the two revisions (a branch
/// it does not have, a commit not fetched yet): unknown, which is neither an
/// error nor "no".
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RelationAnswer {
    /// The relation's kind, as asked.
    pub kind: String,
    /// `ahead-behind`: `a`, as asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a: Option<String>,
    /// `ahead-behind`: `b`, as asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b: Option<String>,
    /// `contains`: `tip`, as asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tip: Option<String>,
    /// `contains`: `commit`, as asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Whether the relation could be answered.
    pub known: bool,
    /// `ahead-behind`, when known: the commits reachable from `a` and not
    /// from `b`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u64>,
    /// `ahead-behind`, when known: the commits reachable from `b` and not
    /// from `a`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<u64>,
    /// `contains`, when known: whether `commit` is reachable from `tip` (a
    /// commit contains itself).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains: Option<bool>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RelationAnswer {
    /// The relation `query`, unanswered: one of its revisions is unknown.
    pub fn unknown(query: &RelationQuery) -> Self {
        Self {
            kind: query.kind.clone(),
            a: query.a.clone(),
            b: query.b.clone(),
            tip: query.tip.clone(),
            commit: query.commit.clone(),
            known: false,
            ahead: None,
            behind: None,
            contains: None,
            extra: Map::new(),
        }
    }

    /// The `ahead-behind` relation `query`, answered.
    pub fn ahead_behind(query: &RelationQuery, ahead: u64, behind: u64) -> Self {
        Self {
            known: true,
            ahead: Some(ahead),
            behind: Some(behind),
            ..Self::unknown(query)
        }
    }

    /// The `contains` relation `query`, answered.
    pub fn contains(query: &RelationQuery, contains: bool) -> Self {
        Self {
            known: true,
            contains: Some(contains),
            ..Self::unknown(query)
        }
    }
}

/// One remote of the asked repository as `repositories.read` shows it: the
/// fetcher's model of it, nothing of its mirror's content.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryRemote {
    /// The state of its last round (`pending`, `ok`, `auth_required`,
    /// `not_found`, `unreachable`, `timed_out`, `offline`, `error`).
    pub state: String,
    /// The last failure's reason, with user info removed from every URL in
    /// it; absent after a success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Its default branch, when the remote advertises one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// The default branch's tip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_tip: Option<String>,
    /// When a round last succeeded: "this state was true at" (RFC 3339);
    /// absent when no round has succeeded yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<String>,
    /// Its branches and their tips, the first [`REPOSITORY_BRANCHES_MAX`] by
    /// name.
    #[serde(default)]
    pub branches: BTreeMap<String, String>,
    /// Whether it has more branches than `branches` carries.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub branches_truncated: bool,
    /// The query's relations answered in this remote, in the order asked;
    /// absent when the query asked for none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<RelationAnswer>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Why a `repositories/query` was refused or failed (protocol 1.7).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RepositoriesQueryError {
    /// One of `not-granted`, `shared-tier`, `invalid`, `unavailable`,
    /// `failed` ([`REPOSITORIES_ERROR_NOT_GRANTED`] and the others); a newer
    /// minor may add codes, which a reader treats as `failed`.
    pub code: String,
    /// A sentence for a person, naming the plugin and the reason.
    pub message: String,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `repositories/result` — Core→Host (protocol 1.7): the answer to one
/// [`RepositoriesQueryParams`]. Exactly one of `remotes` and `error` is set;
/// an answer also carries `canonical` and `fetched`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepositoriesResultParams {
    /// The query's `requestId`.
    pub request_id: String,
    /// The query's `plugin`.
    pub plugin: String,
    /// The canonical form of the asked URL (`host/path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    /// Whether a round of any of `remotes` has succeeded: `false` is "not
    /// fetched yet" (the model holds no remote of that form, or none has been
    /// fetched successfully), never an empty repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched: Option<bool>,
    /// The tenant's remotes of that canonical form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remotes: Option<Vec<RepositoryRemote>>,
    /// Why the query was refused or failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RepositoriesQueryError>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RepositoriesResultParams {
    /// A successful answer for the repository of canonical form `canonical`:
    /// `fetched` is whether any remote has been confirmed by a round.
    pub fn answered(
        query: &RepositoriesQueryParams,
        canonical: impl Into<String>,
        remotes: Vec<RepositoryRemote>,
    ) -> Self {
        let fetched = remotes.iter().any(|remote| remote.confirmed_at.is_some());
        Self {
            request_id: query.request_id.clone(),
            plugin: query.plugin.clone(),
            canonical: Some(canonical.into()),
            fetched: Some(fetched),
            remotes: Some(remotes),
            error: None,
            extra: Map::new(),
        }
    }

    /// A refusal or failure with `code` and a message for a person.
    pub fn refused(request_id: &str, plugin: &str, code: &str, message: impl Into<String>) -> Self {
        Self {
            request_id: request_id.to_string(),
            plugin: plugin.to_string(),
            canonical: None,
            fetched: None,
            remotes: None,
            error: Some(RepositoriesQueryError {
                code: code.to_string(),
                message: message.into(),
                extra: Map::new(),
            }),
            extra: Map::new(),
        }
    }
}

/// Whether `revision` is a full commit id: 40 (SHA-1) or 64 (SHA-256)
/// hexadecimal digits. Only such an id, or a branch's tip read from the
/// model, ever reaches Git, so a relation can name no revision expression
/// (`main~3`, `HEAD@{1}`) and no option.
pub fn is_full_commit_id(revision: &str) -> bool {
    matches!(revision.len(), 40 | 64) && revision.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The Host→Core request method of an interest registration (protocol 1.7).
pub const REPOSITORIES_REGISTER_METHOD: &str = "repositories/register";
/// The Core→Host reply to a [`REPOSITORIES_REGISTER_METHOD`] request
/// (protocol 1.7).
pub const REPOSITORIES_REGISTER_RESULT_METHOD: &str = "repositories/register-result";

/// [`RepositoriesQueryError::code`] of a registration: the plugin's current,
/// validated options for the tenant do not name the repository in a field
/// marked `format: repository-url`.
pub const REPOSITORIES_ERROR_NOT_NAMED: &str = "not-named";
/// [`RepositoriesQueryError::code`] of a registration: the plugin already
/// holds [`REPOSITORY_INTERESTS_MAX`] live interests for the tenant.
pub const REPOSITORIES_ERROR_LIMIT: &str = "limit";

/// The most repositories one plugin may hold interest in for one tenant
/// (decided 2026-11-30 by the operator: the cap counts per tenant).
pub const REPOSITORY_INTERESTS_MAX: usize = 200;

/// The JSON Schema `format` that marks an option field naming a repository by
/// forge URL (decided 2026-11-30 by the operator).
pub const REPOSITORY_URL_FORMAT: &str = "repository-url";

/// `repositories/register` — Host→Core (protocol 1.7): a plugin granted
/// `repositories.read` registers interest in one repository, by forge URL,
/// for the tenant it runs for. Tagged with that tenant like every routed
/// line; a shared-tier envelope is refused. Answered by one
/// [`RepositoriesRegisterResultParams`] echoing `requestId`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepositoriesRegisterParams {
    /// Chosen by the host, unique among its pending requests; echoed back.
    pub request_id: String,
    /// The plugin asking (its manifest `id`).
    pub plugin: String,
    /// The repository's forge URL, at most [`REPOSITORY_URL_MAX_BYTES`].
    pub url: String,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `repositories/register-result` — Core→Host (protocol 1.7): the answer to
/// one [`RepositoriesRegisterParams`]. Exactly one of `canonical` (the
/// registered repository's canonical form) and `error` is set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepositoriesRegisterResultParams {
    /// The request's `requestId`.
    pub request_id: String,
    /// The request's `plugin`.
    pub plugin: String,
    /// The canonical form the interest is held for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    /// Why the registration was refused or failed: `not-granted`,
    /// `shared-tier`, `invalid`, `not-named`, `limit`, `unavailable` or
    /// `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RepositoriesQueryError>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RepositoriesRegisterResultParams {
    /// The interest is held for `canonical`.
    pub fn registered(request: &RepositoriesRegisterParams, canonical: impl Into<String>) -> Self {
        Self {
            request_id: request.request_id.clone(),
            plugin: request.plugin.clone(),
            canonical: Some(canonical.into()),
            error: None,
            extra: Map::new(),
        }
    }

    /// A refusal or failure with `code` and a message for a person.
    pub fn refused(request_id: &str, plugin: &str, code: &str, message: impl Into<String>) -> Self {
        Self {
            request_id: request_id.to_string(),
            plugin: plugin.to_string(),
            canonical: None,
            error: Some(RepositoriesQueryError {
                code: code.to_string(),
                message: message.into(),
                extra: Map::new(),
            }),
            extra: Map::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Protocol 1.8 (RSF-M4): comparisons and change notices.
// ---------------------------------------------------------------------------

/// The Host→Core comparison request (protocol 1.8).
pub const REPOSITORIES_COMPARE_METHOD: &str = "repositories/compare";
/// The Core→Host reply to a [`REPOSITORIES_COMPARE_METHOD`] request (protocol
/// 1.8).
pub const REPOSITORIES_COMPARE_RESULT_METHOD: &str = "repositories/compare-result";
/// The Core→Host notification that a repository a plugin holds interest in
/// changed (protocol 1.8).
pub const REPOSITORIES_CHANGED_METHOD: &str = "repositories/changed";

/// Why a branch prefix is malformed: longer than
/// [`REPOSITORY_BRANCH_PREFIX_MAX_BYTES`].
pub fn check_branch_prefix(prefix: &str) -> Result<(), String> {
    if prefix.len() > REPOSITORY_BRANCH_PREFIX_MAX_BYTES {
        return Err(format!(
            "a branch prefix is at most {REPOSITORY_BRANCH_PREFIX_MAX_BYTES} bytes"
        ));
    }
    Ok(())
}

/// Why a revision a comparison names is malformed: empty or longer than
/// [`REPOSITORY_REVISION_MAX_BYTES`]. (A well-formed revision that is
/// neither a branch of the model nor a full commit id is not malformed: it
/// answers unknown.)
fn check_revision(what: &str, revision: &str) -> Result<(), String> {
    if revision.is_empty() {
        return Err(format!("{what} is empty"));
    }
    if revision.len() > REPOSITORY_REVISION_MAX_BYTES {
        return Err(format!(
            "{what} is longer than {REPOSITORY_REVISION_MAX_BYTES} bytes"
        ));
    }
    Ok(())
}

/// `repositories/compare` — Host→Core (protocol 1.8): a plugin granted
/// `repositories.read` compares one revision of a repository of its tenant,
/// the `base`, with each of the `heads` it lists, or with each branch whose
/// name starts with `branchPrefix` (exactly one of the two). Revisions
/// resolve as a relation's do: a branch of the remote as the model names it,
/// or a full commit id; anything else answers unknown and never reaches Git.
/// Tagged with the tenant like every routed line; answered by one
/// [`RepositoriesCompareResultParams`] echoing `requestId`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepositoriesCompareParams {
    /// Chosen by the host, unique among its pending requests; echoed back.
    pub request_id: String,
    /// The plugin asking (its manifest `id`).
    pub plugin: String,
    /// The repository's forge URL, at most [`REPOSITORY_URL_MAX_BYTES`].
    pub url: String,
    /// The revision each head is compared with.
    pub base: String,
    /// The heads, at most [`REPOSITORY_COMPARE_HEADS_MAX`]; answered in this
    /// order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heads: Option<Vec<String>>,
    /// The heads are the branches whose names start with this (at most
    /// [`REPOSITORY_BRANCH_PREFIX_MAX_BYTES`]), the first
    /// [`REPOSITORY_BRANCHES_MAX`] by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_prefix: Option<String>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RepositoriesCompareParams {
    /// Why the comparison is malformed: both or neither of `heads` and
    /// `branchPrefix`, more than [`REPOSITORY_COMPARE_HEADS_MAX`] heads, a
    /// prefix over [`REPOSITORY_BRANCH_PREFIX_MAX_BYTES`], or an empty or
    /// over-long revision. (The URL is checked where it is canonicalized.)
    pub fn check(&self) -> Result<(), String> {
        check_revision("the base", &self.base)?;
        match (&self.heads, &self.branch_prefix) {
            (Some(_), Some(_)) => {
                Err("a comparison names heads or a branch prefix, not both".into())
            }
            (None, None) => Err("a comparison names its heads or a branch prefix".into()),
            (Some(heads), None) => {
                if heads.len() > REPOSITORY_COMPARE_HEADS_MAX {
                    return Err(format!(
                        "a comparison lists at most {REPOSITORY_COMPARE_HEADS_MAX} heads, not {}",
                        heads.len()
                    ));
                }
                heads.iter().try_for_each(|head| check_revision("a head", head))
            }
            (None, Some(prefix)) => check_branch_prefix(prefix),
        }
    }
}

/// One head compared with the base, echoing the head as asked (a branch
/// name or a commit id). `known` is false when the model or the mirror does
/// not hold the head or the base: unknown, which is neither an error nor
/// "equal".
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompareHead {
    /// The head, as asked (or the matching branch's name).
    pub head: String,
    /// Whether the comparison could be answered.
    pub known: bool,
    /// When known: the commits the head has and the base lacks (`git
    /// rev-list --left-right --count head...base`, the left count).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u64>,
    /// When known: the commits the base has and the head lacks (the right
    /// count).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<u64>,
    /// When known: the head tip's committer date (`git log -1 --format=%cI`,
    /// strict ISO 8601). Nothing else of the commit is returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_at: Option<String>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CompareHead {
    /// `head`, unanswered.
    pub fn unknown(head: impl Into<String>) -> Self {
        Self {
            head: head.into(),
            known: false,
            ahead: None,
            behind: None,
            committed_at: None,
            extra: Map::new(),
        }
    }

    /// `head`, answered.
    pub fn known(head: impl Into<String>, ahead: u64, behind: u64, committed_at: String) -> Self {
        Self {
            known: true,
            ahead: Some(ahead),
            behind: Some(behind),
            committed_at: Some(committed_at),
            ..Self::unknown(head)
        }
    }
}

/// One remote of the compared repository: the base's resolved tip and each
/// head compared with it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompareRemote {
    /// The commit the base resolved to in this remote; absent when the model
    /// does not name it (an unknown branch, an expression), so every head is
    /// unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_tip: Option<String>,
    /// The heads, in the order asked (or by name, for a prefix).
    #[serde(default)]
    pub heads: Vec<CompareHead>,
    /// A prefix matched more than [`REPOSITORY_BRANCHES_MAX`] branches, and
    /// `heads` holds the first ones by name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `repositories/compare-result` — Core→Host (protocol 1.8): the answer to
/// one [`RepositoriesCompareParams`]. Exactly one of `remotes` and `error`
/// is set; an answer also carries `canonical` and `fetched`, as a query's
/// does.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepositoriesCompareResultParams {
    /// The request's `requestId`.
    pub request_id: String,
    /// The request's `plugin`.
    pub plugin: String,
    /// The canonical form of the asked URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    /// Whether a round of any remote of that form has succeeded (`false`:
    /// not fetched yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched: Option<bool>,
    /// The tenant's remotes of that canonical form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remotes: Option<Vec<CompareRemote>>,
    /// Why the comparison was refused or failed (the codes of a query).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RepositoriesQueryError>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RepositoriesCompareResultParams {
    /// A successful answer for the repository of form `canonical`.
    pub fn answered(
        request: &RepositoriesCompareParams,
        canonical: impl Into<String>,
        fetched: bool,
        remotes: Vec<CompareRemote>,
    ) -> Self {
        Self {
            request_id: request.request_id.clone(),
            plugin: request.plugin.clone(),
            canonical: Some(canonical.into()),
            fetched: Some(fetched),
            remotes: Some(remotes),
            error: None,
            extra: Map::new(),
        }
    }

    /// A refusal or failure with `code` and a message for a person.
    pub fn refused(request_id: &str, plugin: &str, code: &str, message: impl Into<String>) -> Self {
        Self {
            request_id: request_id.to_string(),
            plugin: plugin.to_string(),
            canonical: None,
            fetched: None,
            remotes: None,
            error: Some(RepositoriesQueryError {
                code: code.to_string(),
                message: message.into(),
                extra: Map::new(),
            }),
            extra: Map::new(),
        }
    }
}

/// One branch a round created, moved or deleted.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChangedBranch {
    /// The branch's name (without `refs/heads/`).
    pub name: String,
    /// Its tip before; absent for a branch the round created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    /// Its tip after; absent for a branch the round deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `repositories/changed` — Core→Host notification (protocol 1.8): a remote
/// of the canonical form `canonical`, which `plugin` holds a live interest
/// in for the tenant the routing tag names, changed. Sent once per change of
/// the model (or of the remote's state alone) and only to that tenant's
/// worker of that plugin. Not durable: a hint to read again, never the state
/// itself; a plugin reads again when it starts and whenever it suspects it
/// missed one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepositoriesChangedParams {
    /// The plugin the notice is for (its manifest `id`).
    pub plugin: String,
    /// The repository's canonical form, as the interest names it.
    pub canonical: String,
    /// The remote's model generation after the change.
    pub generation: i64,
    /// The branches the round created, moved or deleted, by name; empty when
    /// only the state changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<ChangedBranch>,
    /// Whether the default branch, or its tip, changed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default_changed: bool,
    /// The remote's new state, when only its state changed (`ok` →
    /// `offline`, a first failure, a recovery that found nothing new).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
