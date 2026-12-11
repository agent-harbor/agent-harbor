// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Teams on a vault (M6–M8): which teams a vault knows, which member it is on
//! each, which objects a team shares, how a signed shared version is opened,
//! how a local object is told apart, and that removing a member marks the
//! team's objects for the next push.
//!
//! No mocks: a real vault in a temp dir, the real Team Key and provenance
//! code. The second member is a generated device keypair.

use std::path::PathBuf;

use ah_vault::{LocalObject, Vault, VaultError, generate_device, object_id};

const PASSPHRASE: &str = "team-sharing-test-passphrase";
const SECRET: &[u8] = br#"{"token":"invented-team-secret"}"#;

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-team-sharing-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

fn new_vault(dir: &tempfile::TempDir) -> Vault {
    let mut vault = Vault::open(dir.path().join("credentials"));
    vault.create(PASSPHRASE).expect("create");
    vault
}

#[test]
fn teams_are_listed_by_id_and_a_member_finds_itself() {
    let log = log_file("teams_are_listed_by_id_and_a_member_finds_itself");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = new_vault(&dir);
    assert!(vault.list_team_ids().expect("list").is_empty());

    let me = vault.identity_x25519_public().expect("identity");
    let bob = generate_device().x25519_public();
    vault
        .create_team("platform", &[("alice".into(), me), ("bob".into(), bob)])
        .expect("team");
    vault.create_team("design", &[("bob".into(), bob)]).expect("team");
    // Neither a directory without a team state nor an unreadable one is a team.
    let teams = vault.paths().teams_dir();
    std::fs::create_dir_all(teams.join("stray")).expect("stray");
    std::fs::create_dir_all(teams.join("broken")).expect("broken");
    std::fs::write(teams.join("broken").join("team.json"), "not json").expect("broken");
    std::fs::write(teams.join("loose-file"), "{}").expect("file");

    let ids = vault.list_team_ids().expect("list");
    std::fs::write(&log, format!("{ids:?}\n")).expect("log");
    assert_eq!(ids, ["design", "platform"]);

    assert_eq!(vault.my_member_id("platform").expect("member"), "alice");
    assert!(matches!(
        vault.my_member_id("design"),
        Err(VaultError::MemberNotFound(_))
    ));
    assert!(matches!(
        vault.my_member_id("no-such-team"),
        Err(VaultError::TeamNotFound(_))
    ));
}

/// A team shares an object when it names a per-secret refresher for it; a
/// team-wide default refresher alone shares nothing, and unsharing ends it.
#[test]
fn a_team_shares_only_the_objects_it_names_a_refresher_for() {
    let log = log_file("a_team_shares_only_the_objects_it_names_a_refresher_for");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = new_vault(&dir);
    let me = vault.identity_x25519_public().expect("identity");
    let signer = vault.identity_ed25519_public().expect("identity");
    vault.create_team("platform", &[("alice".into(), me)]).expect("team");
    vault.create_team("design", &[("alice".into(), me)]).expect("team");
    let shared = object_id("work", "claude");
    let other = object_id("work", "codex");

    vault.set_team_default_refresher("platform", "alice", signer).expect("default");
    assert!(!vault.team_shares_object("platform", &shared).expect("check"));

    vault
        .set_team_secret_refresher("platform", &shared, "alice", signer)
        .expect("override");
    assert!(vault.team_shares_object("platform", &shared).expect("check"));
    assert!(!vault.team_shares_object("platform", &other).expect("check"));
    assert!(!vault.team_shares_object("design", &shared).expect("check"));
    assert!(
        !vault.team_shares_object("no-such-team", &shared).expect("check"),
        "an unknown team shares nothing; it is not an error"
    );

    vault.unshare_object("platform", &shared).expect("unshare");
    assert!(!vault.team_shares_object("platform", &shared).expect("check"));
    std::fs::write(&log, "shared and unshared\n").expect("log");
}

/// A version signed by the team's refresher opens through the verified path,
/// and `read_object` tells a shared object from a personal one and from none.
#[test]
fn a_signed_shared_version_opens_verified_and_reads_as_shared() {
    let log = log_file("a_signed_shared_version_opens_verified_and_reads_as_shared");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = new_vault(&dir);
    let me = vault.identity_x25519_public().expect("identity");
    let signer = vault.identity_ed25519_public().expect("identity");
    let team_key = vault.create_team("platform", &[("alice".into(), me)]).expect("team");
    vault
        .set_team_default_refresher("platform", "alice", signer)
        .expect("refresher");

    let shared = vault
        .seal_shared_credential_signed("platform", &team_key, "work", "claude", SECRET, "alice")
        .expect("seal signed");
    assert_eq!(
        vault.open_shared_object_verified("platform", &shared, &team_key).expect("open"),
        SECRET
    );
    assert!(matches!(
        vault.open_shared_object_verified("platform", "cred_work_absent", &team_key),
        Err(VaultError::ObjectNotFound(_))
    ));

    let personal = vault
        .seal_registry_credential("work", "codex", br#"{"token":"invented-personal"}"#)
        .expect("seal personal");
    match vault.read_object(&shared).expect("read") {
        Some(LocalObject::Shared(object)) => {
            assert_eq!(object.id, shared);
            assert_eq!(object.team_id, "platform");
        }
        other => panic!("expected a shared object, got {other:?}"),
    }
    match vault.read_object(&personal).expect("read") {
        Some(LocalObject::Personal(object)) => assert_eq!(object.id, personal),
        other => panic!("expected a personal object, got {other:?}"),
    }
    assert!(vault.read_object("cred_work_absent").expect("read").is_none());
    std::fs::write(&log, format!("{shared} {personal}\n")).expect("log");
}

/// Removing a member rotates the Team Key; each of the team's objects is a new
/// local version in the new epoch, so a sync pass pushes it, and the
/// remaining member opens it with the rotated key.
#[test]
fn removing_a_member_marks_the_teams_objects_for_the_next_push() {
    let log = log_file("removing_a_member_marks_the_teams_objects_for_the_next_push");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = new_vault(&dir);
    let me = vault.identity_x25519_public().expect("identity");
    let bob = generate_device().x25519_public();
    let team_key = vault
        .create_team("platform", &[("alice".into(), me), ("bob".into(), bob)])
        .expect("team");
    let id = vault
        .seal_shared_credential("platform", &team_key, "work", "claude", SECRET)
        .expect("seal");
    // A push stored it, and the platform confirmed version 3.
    vault.set_object_version(&id, 3).expect("stamp");
    let pushed = vault.read_sync_state().expect("ledger").objects[&id].clone();
    assert!(!pushed.changed_since_sync());

    let outcome = vault.remove_team_member("platform", &team_key, "bob", true).expect("remove");
    let rotated = vault.read_sync_state().expect("ledger").objects[&id].clone();
    std::fs::write(&log, format!("before {pushed:?}\nafter {rotated:?}\n")).expect("log");
    assert_eq!(outcome.affected_secrets, std::slice::from_ref(&id));
    assert_eq!(rotated.version, 4, "one version past the pushed one");
    assert_eq!(rotated.epoch, outcome.new_epoch);
    assert_eq!(rotated.synced_version, Some(3));
    assert!(rotated.changed_since_sync(), "the next sync pass pushes it");

    let new_key = vault.unwrap_team_key_as_identity("platform").expect("rotated key");
    assert_eq!(
        vault.open_shared_object(&id, &new_key).expect("open"),
        SECRET
    );
}

/// A lazy removal marks the team's objects; the first lazy rewrap moves an
/// object to the new Team Key, and any later one is a no-op that reports
/// `false`, since the object is no longer marked and is at the new epoch.
#[test]
fn a_lazily_rotated_object_is_rewrapped_once() {
    let log = log_file("a_lazily_rotated_object_is_rewrapped_once");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = new_vault(&dir);
    let me = vault.identity_x25519_public().expect("identity");
    let bob = generate_device().x25519_public();
    let old_key = vault
        .create_team("platform", &[("alice".into(), me), ("bob".into(), bob)])
        .expect("team");
    let id = vault
        .seal_shared_credential("platform", &old_key, "work", "claude", SECRET)
        .expect("seal");

    let outcome = vault.remove_team_member("platform", &old_key, "bob", false).expect("remove");
    assert!(!outcome.eager_rewrap);
    let new_key = vault.unwrap_team_key_as_identity("platform").expect("rotated key");
    assert_eq!(new_key.epoch, outcome.new_epoch);
    let marked = vault.read_shared_object(&id).expect("read").expect("present");
    assert!(marked.must_rotate);

    assert!(
        vault.lazy_rewrap_shared_object(&id, &old_key, &new_key).expect("rewrap"),
        "a marked object is rewrapped"
    );
    let rewrapped = vault.read_shared_object(&id).expect("read").expect("present");
    assert!(!rewrapped.must_rotate);
    assert_eq!(rewrapped.team_key_epoch, new_key.epoch);
    assert_eq!(
        vault.open_shared_object(&id, &new_key).expect("open"),
        SECRET
    );

    assert!(
        !vault.lazy_rewrap_shared_object(&id, &old_key, &new_key).expect("no-op"),
        "an object at the new epoch is not rewrapped again"
    );
    let unchanged = vault.read_shared_object(&id).expect("read").expect("present");
    assert_eq!(unchanged.team_key_epoch, new_key.epoch);
    assert_eq!(
        vault.open_shared_object(&id, &new_key).expect("open"),
        SECRET
    );
    assert!(matches!(
        vault.lazy_rewrap_shared_object("cred_work_absent", &old_key, &new_key),
        Err(VaultError::ObjectNotFound(_))
    ));
    std::fs::write(&log, format!("{id} rewrapped to epoch {}\n", new_key.epoch)).expect("log");
}

/// A shared object pulled from the platform is installed as it came, with
/// the platform's version recorded as in step (so the next push leaves it
/// alone) and the epoch of the Team Key that wraps it.
///
/// The copy is one a member's sync pass installs: its refresher signed it at
/// the version the platform serves it under (its seventh write, version 7),
/// and the receiver is a member of the team that verifies that signature
/// against the team's authorized refresher before installing it, as
/// `Vault::write_shared_object_with_version` asks of its caller. The test
/// used to install, on a vault outside the team, a copy signed at version 1
/// under the platform's version 7: an install nobody could verify, of the
/// relabelling the version binding refuses
/// (specs/Platform-Login-and-Credential-Sync.md § "Object binding").
#[test]
fn a_pulled_shared_object_is_installed_at_the_platforms_version() {
    let log = log_file("a_pulled_shared_object_is_installed_at_the_platforms_version");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = new_vault(&dir);
    let other = tempfile::tempdir().expect("tempdir");
    let mut receiver = new_vault(&other);
    let me = vault.identity_x25519_public().expect("identity");
    let bob = receiver.identity_x25519_public().expect("identity");
    let signer = vault.identity_ed25519_public().expect("identity");
    let team_key = vault
        .create_team("platform", &[("alice".into(), me), ("bob".into(), bob)])
        .expect("team");
    vault
        .set_team_default_refresher("platform", "alice", signer)
        .expect("refresher");
    // Each refresh signs the object's next version: the seventh is signed at 7.
    let mut ids = Vec::new();
    for _ in 0..7 {
        ids.push(
            vault
                .seal_shared_credential_signed(
                    "platform", &team_key, "work", "claude", SECRET, "alice",
                )
                .expect("seal signed"),
        );
    }
    ids.dedup();
    let [id] = ids.as_slice() else {
        panic!("each refresh writes the same object: {ids:?}");
    };
    let pulled = vault.read_shared_object(id).expect("read").expect("a shared object");
    assert_eq!(
        pulled.provenance.as_ref().map(|signed| signed.version),
        Some(7),
        "the copy the platform serves at version 7 is the one signed at 7"
    );

    // The team reaches the member out of band, as in the sync client's tests:
    // its state, holding the Team Key wrapped to each member.
    std::fs::create_dir_all(receiver.paths().team_dir("platform")).expect("team dir");
    std::fs::copy(
        vault.paths().team_state_file("platform"),
        receiver.paths().team_state_file("platform"),
    )
    .expect("team state");
    let team = receiver.read_team("platform").expect("the member knows the team");
    let member_key = receiver
        .unwrap_team_key_as_identity("platform")
        .expect("the member unwraps the Team Key");
    assert_eq!(
        pulled.open_verified(&team, &member_key).expect("verified before installing"),
        SECRET
    );

    receiver.write_shared_object_with_version(&pulled, 7).expect("install");
    let installed = receiver.read_shared_object(id).expect("read").expect("installed");
    assert_eq!(
        serde_json::to_value(&installed).expect("json"),
        serde_json::to_value(&pulled).expect("json"),
        "installed as it came"
    );
    assert_eq!(
        receiver
            .open_shared_object_verified("platform", id, &member_key)
            .expect("the installed copy opens verified"),
        SECRET
    );
    let state = receiver.read_sync_state().expect("ledger").objects[id].clone();
    assert_eq!((state.version, state.synced_version), (7, Some(7)));
    assert_eq!(state.epoch, pulled.team_key_epoch);
    assert!(
        !state.changed_since_sync(),
        "a pulled copy is not pushed back"
    );
    std::fs::write(&log, format!("{id} at version {}\n", state.version)).expect("log");
}
