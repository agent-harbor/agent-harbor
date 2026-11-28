// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M3: the author registry from local features
//! (`specs/VCS-Activity-Metrics.md` VAM-AREQ5, § "Author identity"): one
//! configured author recognized by three emails (one of them through the
//! repository's `.mailmap`), a GitHub no-reply address, an SSH-signed and an
//! OpenPGP-signed commit; a commit whose key and email name two authors
//! counted as an identity conflict; the user's own global `user.email` as
//! the author `self`; a CLI-stored feature, and one the configuration
//! shadows.
//!
//! Fixtures: `common` (module documentation). The signatures are real ones
//! (made once with `gpg` and `git commit -S` with `gpg.format = ssh` for
//! these tests, over other commits), written into the fixture commits'
//! `gpgsig` headers: nothing verifies them, which is the behaviour under
//! test, so they need not match the commits. The fetcher's global Git
//! configuration sets `log.showSignature = true` and points `gpg.program`
//! and `gpg.ssh.program` at a script that leaves a marker, so a pass that
//! ran a signature program would be seen.

mod common;

use std::collections::BTreeSet;

use ah_config_types::vcs_activity_metrics::VcsActivityMetricsConfig;
use ah_local_db::{VcsAuthorFeatureRecord, VcsAuthorRecord, VcsAuthorStore};
use ah_vcs_activity::{EngineSettings, FeatureKind, Source};
use common::{Author, DAY, SEED, World, commits, repo, unix_now};

/// An OpenPGP signature by the Ed25519 key whose fingerprint `gpg
/// --list-packets` shows as 98495F57B1A58A5CEECCCA7379382D0B41C919BA (key id
/// 79382D0B41C919BA).
const OPENPGP_SIGNATURE: &str = "-----BEGIN PGP SIGNATURE-----\n\
    \n\
    iHUEABYKAB0WIQSYSV9XsaWKXO7MynN5OC0LQckZugUCawkChgAKCRB5OC0LQckZ\n\
    uu66AP9O5zk2S6PgeQVxHPMfCl33k0/pG1VrXT8drquU7Z4kfwEAg5c7YEtn2ntA\n\
    U6nZON0CLCEWU+BJ4Hrk2R4kypxgegk=\n\
    =Ome9\n\
    -----END PGP SIGNATURE-----";

/// An SSH signature by the Ed25519 key [`SSH_PUBLIC_KEY`], whose
/// `ssh-keygen -l` fingerprint is [`SSH_FINGERPRINT`].
const SSH_SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\n\
    U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgvIOQcqLWFfSfONtFELrN8W9gsP\n\
    jAZQdHFIrkVk3B8K8AAAADZ2l0AAAAAAAAAAZzaGE1MTIAAABTAAAAC3NzaC1lZDI1NTE5\n\
    AAAAQNw37LkoT1jUE5Kbmd90GxwyTKzx8VFsgrFgK3sSY9yWzWRYwtEMS7olPZtxbkopx6\n\
    HWZ3HWaKg9o7W8vLiWwQ0=\n\
    -----END SSH SIGNATURE-----";

const SSH_PUBLIC_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILyDkHKi1hX0nzjbRRC6zfFvYLD4wGUHRxSK5FZNwfCv";

const SSH_FINGERPRINT: &str = "SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM";

const fn who(name: &'static str, email: &'static str) -> Author {
    Author { name, email }
}

/// The registry's configuration source, as a host file writes it.
const AUTHORS: &str = "\
[authors.zahary]
display-name = \"Zahary\"
emails = [\"zahary@work.example\", \"zahary@personal.example\", \"z@third.example\"]
ssh-keys = [\"SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM\"]
openpgp-keys = [\"79382D0B41C919BA\"]
forge-accounts = [\"github:12345\"]

[authors.bob]
emails = [\"bob@example.com\"]
";

#[tokio::test(flavor = "multi_thread")]
async fn vam_registry_merges_an_authors_features() {
    let now = unix_now();
    let mut world = World::new().await;

    // The daemon user's global Git configuration: their own email and
    // signing key (the configured SSH key, so the configured author keeps
    // it), and settings that would run a signature program on any read
    // that showed signatures.
    let marker = world.root.join("signature-program-ran");
    let program = world.root.join("signature-program");
    std::fs::write(
        &program,
        format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 1\n", marker.display()),
    )
    .expect("write the marker program");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    world.add_global_config(&format!(
        "[user]\n\temail = Me@Home.Example\n\tsigningkey = key::{SSH_PUBLIC_KEY}\n\
         [log]\n\tshowSignature = true\n\
         [gpg]\n\tprogram = {program}\n[gpg \"ssh\"]\n\tprogram = {program}\n",
        program = program.display()
    ));

    let forge = world.forge("acme", "registry", now - 30 * DAY);
    forge.commit(
        &SEED,
        now - 6 * DAY,
        "mailmap",
        &[(
            ".mailmap",
            Some(b"Zahary <z@third.example> <old@laptop.local>\n"),
        )],
    );
    let file = |n: usize| format!("src/f{n}.rs");
    let body = |n: usize| format!("line {n}\n").into_bytes();
    let plain = [
        who("Zahary", "zahary@work.example"),
        who("Zahary", "Zahary@Personal.Example"),
        who("Z", "old@laptop.local"),
        who("zah", "12345+zah@users.noreply.github.com"),
        who("Me", "me@home.example"),
        who("Carol", "carol@example.com"),
        who("Dave", "dave@example.com"),
    ];
    for (n, author) in plain.iter().enumerate() {
        forge.commit(
            author,
            now - 5 * DAY + n as u64 * 60,
            &format!("change {n}"),
            &[(file(n).as_str(), Some(body(n).as_slice()))],
        );
    }
    // Signed by the configured keys, under emails no one registered.
    forge.commit_signed(
        &who("CI", "ci-bot@example.org"),
        now - 4 * DAY,
        "ssh signed",
        &[(file(20).as_str(), Some(body(20).as_slice()))],
        SSH_SIGNATURE,
    );
    forge.commit_signed(
        &who("Unknown", "unknown@example.org"),
        now - 4 * DAY + 60,
        "openpgp signed",
        &[(file(21).as_str(), Some(body(21).as_slice()))],
        OPENPGP_SIGNATURE,
    );
    // Zahary's key under Bob's configured email: the key decides, and the
    // commit is an identity conflict.
    let conflicting = forge.commit_signed(
        &who("Bob", "bob@example.com"),
        now - 3 * DAY,
        "signed as bob",
        &[(file(22).as_str(), Some(body(22).as_slice()))],
        OPENPGP_SIGNATURE,
    );
    forge.push("main");
    world.track(&forge).await;

    // The CLI source: Carol is a stored author; a stored link of one of
    // Zahary's configured emails to another author is shadowed.
    let store = VcsAuthorStore::new(world.db.pool());
    for key in ["carol", "intruder"] {
        store
            .upsert_author(&VcsAuthorRecord {
                author_key: key.into(),
                display_name: None,
                source: "cli".into(),
                created_at: now as i64,
            })
            .await
            .expect("store an author");
    }
    for (value, author) in [
        ("carol@example.com", "carol"),
        ("zahary@work.example", "intruder"),
    ] {
        store
            .link(&VcsAuthorFeatureRecord {
                kind: "email".into(),
                value: value.into(),
                author_key: author.into(),
                source: "cli".into(),
                observed_at: now as i64,
                display: None,
            })
            .await
            .expect("store a feature");
    }

    let section: VcsActivityMetricsConfig = toml::from_str(AUTHORS).expect("the authors parse");
    let configured = section.validate().expect("the authors are valid");
    let engine = world.engine(|settings: &mut EngineSettings| {
        *settings = settings.clone().with_config(&configured);
        settings.enabled = true;
    });
    let report = engine.pass(now).await.expect("pass");
    let repo = repo(&forge);

    // Three emails (one through .mailmap), the no-reply address and both
    // signatures, and the conflicting commit: seven commits of one author.
    assert_eq!(
        commits(&report, &repo, "zahary", "7d"),
        Some(7),
        "{report:#?}"
    );
    for gone in [
        "zahary@work.example",
        "zahary@personal.example",
        "old@laptop.local",
        "z@third.example",
        "12345+zah@users.noreply.github.com",
        "ci-bot@example.org",
        "unknown@example.org",
        "intruder",
    ] {
        assert_eq!(commits(&report, &repo, gone, "7d"), None, "{gone}");
    }
    // Bob's only commit was decided by Zahary's key.
    assert_eq!(commits(&report, &repo, "bob", "7d"), None);
    // The user's own email is `self`; the CLI's author is labelled by its
    // key; an unregistered author keeps the email label.
    assert_eq!(commits(&report, &repo, "self", "7d"), Some(1));
    assert_eq!(commits(&report, &repo, "carol", "7d"), Some(1));
    assert_eq!(commits(&report, &repo, "dave@example.com", "7d"), Some(1));

    // The conflict is counted and listed.
    assert_eq!(report.identity_conflicts, 1, "{:#?}", report.conflicts);
    let conflict = &report.conflicts[0];
    assert_eq!(conflict.commit_id, conflicting);
    assert_eq!(conflict.repo, repo);
    assert_eq!(
        (conflict.author.as_str(), conflict.decided_by.as_str()),
        ("zahary", "openpgp_key")
    );
    assert_eq!(
        (
            conflict.other_author.as_str(),
            conflict.other_feature.as_str()
        ),
        ("bob", "email")
    );
    let exposition = ah_vcs_activity::report::render_prometheus(&report, None);
    assert!(
        exposition.contains("ah_vcs_activity_identity_conflicts 1\n"),
        "{exposition}"
    );

    // The registry the pass used: the self source's key went to the
    // configured author, its email to `self`; the CLI's link of a
    // configured email is shadowed.
    let registry = engine.registry().await.expect("registry");
    let owner = |kind, value: &str| {
        registry
            .owner(kind, value)
            .map(|feature| (feature.author.clone(), feature.source))
    };
    assert_eq!(
        owner(FeatureKind::SshKey, SSH_FINGERPRINT),
        Some(("zahary".into(), Source::Config))
    );
    assert_eq!(
        owner(FeatureKind::Email, "me@home.example"),
        Some(("self".into(), Source::SelfIdentity))
    );
    assert_eq!(
        owner(FeatureKind::Email, "carol@example.com"),
        Some(("carol".into(), Source::Cli))
    );
    let shadowed: Vec<(&str, &str)> = registry
        .shadowed()
        .iter()
        .map(|s| (s.author.as_str(), s.shadowed_author.as_str()))
        .collect();
    assert_eq!(shadowed, vec![("zahary", "intruder")]);

    // The cache keeps each signed commit's key, parsed from the commit.
    let keys: BTreeSet<(Option<String>, Option<String>)> =
        ah_local_db::VcsActivityStore::new(world.db.pool())
            .commits(common::ORG)
            .await
            .expect("the cache")
            .into_iter()
            .map(|row| (row.signing_key_kind, row.signing_key))
            .collect();
    assert!(
        keys.contains(&(Some("ssh_key".into()), Some(SSH_FINGERPRINT.into()))),
        "{keys:?}"
    );
    assert!(
        keys.contains(&(
            Some("openpgp_key".into()),
            Some("98495F57B1A58A5CEECCCA7379382D0B41C919BA".into())
        )),
        "{keys:?}"
    );

    // No signature program ran, though the user's configuration asks every
    // `git log` to show signatures.
    assert!(
        !marker.exists(),
        "a signature program ran: {}",
        std::fs::read_to_string(&marker).unwrap_or_default()
    );
}
