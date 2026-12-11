// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The counting rules as a pure function (`specs/VCS-Activity-Metrics.md`
//! § "Counting rules", § "Forge import (VAM-M4)"; `ah_vcs_activity::count`):
//! what a pass counts from the facts it read, checked without Git or a
//! database.
//!
//! * `vam_unresolved_authors_are_listed_up_to_the_bound`: every unregistered
//!   author of a counted commit is listed for the forge import with its
//!   commits, at most `MAX_UNRESOLVED_AUTHORS` of them, and the bound never
//!   changes what is counted.
//! * `vam_a_commit_without_a_patch_id_joins_the_change_ranked_first`: a
//!   commit without a patch id joins the first in rank of the changes its
//!   message matches, ties of author date going to the smaller commit id,
//!   and the change it joins is counted under the remote that reaches it.
//!
//! # Mocks
//!
//! None: the facts are values, as the engine reads them from its cache.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ah_domain_types::telemetry_badge::BadgeWindow;
use ah_vcs_activity::count::{
    AuthorPolicy, CommitFacts, CountedRemote, MAX_UNRESOLVED_AUTHORS, count,
};

const DAY: u64 = 86_400;
const NOW: u64 = 1_800_000_000;
const REPO: &str = "github.com/acme/widgets";

/// A non-merge commit `id` by `email`, authored a day before [`NOW`], with
/// no patch id or message digest (so it is a change of its own).
fn commit(id: usize, email: &str) -> CommitFacts {
    CommitFacts {
        commit_id: format!("{id:040x}"),
        author_name: "Someone".into(),
        author_email: email.into(),
        author_date: i64::try_from(NOW - DAY).expect("date"),
        parents: 1,
        ..CommitFacts::default()
    }
}

/// One remote reaching every commit of `commits` from its default branch.
fn remote(commits: &HashMap<String, CommitFacts>) -> CountedRemote {
    let reachable: BTreeSet<String> = commits.keys().cloned().collect();
    CountedRemote {
        repo: REPO.into(),
        default_reach: reachable.clone(),
        reachable,
        roots: BTreeSet::from(["root".to_string()]),
        ..CountedRemote::default()
    }
}

/// The unresolved authors are listed with their commits, at most
/// `MAX_UNRESOLVED_AUTHORS` of them, while every commit still counts.
#[test]
fn vam_unresolved_authors_are_listed_up_to_the_bound() {
    let authors = MAX_UNRESOLVED_AUTHORS + 1;
    let mut commits: HashMap<String, CommitFacts> = (0..authors)
        .map(|index| commit(index, &format!("dev{index}@example.com")))
        .map(|facts| (facts.commit_id.clone(), facts))
        .collect();
    // A second commit by the first author: one entry, two commits.
    let again = commit(authors, "dev0@example.com");
    commits.insert(again.commit_id.clone(), again);

    let counts = count(NOW, &[remote(&commits)], &commits, &AuthorPolicy::default());

    assert_eq!(counts.unresolved.len(), MAX_UNRESOLVED_AUTHORS);
    let first = counts.unresolved.get("dev0@example.com").expect("the first author is listed");
    assert_eq!(
        (first.repo.as_str(), first.raw_email.as_str(), first.commits),
        (REPO, "dev0@example.com", 2)
    );
    // The bound limits the list only: every author's changes are counted.
    let counted: u64 = counts
        .commits
        .iter()
        .filter(|((_, _, window), _)| *window == BadgeWindow::Days7)
        .map(|(_, value)| *value)
        .sum();
    assert_eq!(counted, u64::try_from(commits.len()).expect("count"));
}

/// A remote `repo` whose default branch reaches `commits`, with the root
/// commit every remote of these tests shares (so they are one family).
fn remote_reaching(repo: &str, commits: &[&CommitFacts]) -> CountedRemote {
    let reach: BTreeSet<String> = commits.iter().map(|facts| facts.commit_id.clone()).collect();
    CountedRemote {
        repo: repo.into(),
        default_reach: reach.clone(),
        reachable: reach,
        roots: BTreeSet::from(["root".to_string()]),
        ..CountedRemote::default()
    }
}

/// § "Deduplication": the message fold ranks changes by having a patch id,
/// then by author date, then by commit id, and a commit without a patch id
/// joins the first in rank of those its message matches within 14 days.
/// The change it joins is counted under a remote whose default branch
/// reaches any of its commits, the smallest canonical form of them. So when
/// two patches of one message and one author date are on the upstream and
/// an empty commit of that message is on a fork, the fork's commit joins
/// the patch with the smaller commit id, whatever the patch ids, and that
/// patch is the one counted under the fork.
#[test]
fn vam_a_commit_without_a_patch_id_joins_the_change_ranked_first() {
    let fork = "github.com/acme/app";
    let upstream = "github.com/acme/widgets";
    // One message, one author date. Bob's patch id sorts first, Alice's
    // commit id does.
    let alice = CommitFacts {
        patch_id: Some("patch-b".into()),
        message_digest: Some("release".into()),
        ..commit(1, "alice@example.com")
    };
    let bob = CommitFacts {
        patch_id: Some("patch-a".into()),
        message_digest: Some("release".into()),
        ..commit(2, "bob@example.com")
    };
    // An empty commit has no patch id.
    let carol = CommitFacts {
        message_digest: Some("release".into()),
        ..commit(3, "carol@example.com")
    };
    let remotes = [
        remote_reaching(upstream, &[&alice, &bob]),
        remote_reaching(fork, &[&carol]),
    ];
    let commits: HashMap<String, CommitFacts> = [alice, bob, carol]
        .into_iter()
        .map(|facts| (facts.commit_id.clone(), facts))
        .collect();

    let counts = count(NOW, &remotes, &commits, &AuthorPolicy::default());

    let in_7d: BTreeMap<(&str, &str), u64> = counts
        .commits
        .iter()
        .filter(|((_, _, window), _)| *window == BadgeWindow::Days7)
        .map(|((repo, author, _), commits)| ((repo.as_str(), author.as_str()), *commits))
        .collect();
    assert_eq!(
        in_7d,
        BTreeMap::from([
            ((fork, "alice@example.com"), 1),
            ((upstream, "bob@example.com"), 1),
        ]),
        "Carol's commit joins Alice's change: {:#?}",
        counts.commits
    );
}
