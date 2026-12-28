// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fetcher against the real `ssh-keygen`: lists signed and certificates
//! issued here, by CAs and list keys made in a temporary directory.

// A test harness: it reads ssh-keygen's short output.
#![allow(clippy::disallowed_methods)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_key_revocation::list::{Entry, RevocationList, SIGNATURE_NAMESPACE, join_signed};
use ah_key_revocation::target::{
    AuthorityConfig, FileOutcome, Outcome, Source, Target, TargetConfig,
};

/// Answers by URL; a URL with no answer is unreachable.
#[derive(Default)]
struct Answers(RefCell<HashMap<String, Vec<u8>>>);

impl Answers {
    fn set(&self, url: &str, bytes: Vec<u8>) {
        self.0.borrow_mut().insert(url.to_string(), bytes);
    }
    fn unset(&self, url: &str) {
        self.0.borrow_mut().remove(url);
    }
}

impl Source for Answers {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        self.0
            .borrow()
            .get(url)
            .cloned()
            .ok_or_else(|| format!("{url}: connection refused"))
    }
}

fn ssh_keygen_path() -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH");
    std::env::split_paths(&path)
        .map(|dir| dir.join("ssh-keygen"))
        .find(|candidate| candidate.is_file())
        .expect("these tests need ssh-keygen on PATH")
}

struct Fixture {
    dir: tempfile::TempDir,
    ssh_keygen: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("tempdir"),
            ssh_keygen: ssh_keygen_path(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// `ssh-keygen` with none of this process's environment.
    fn run(&self, args: &[&str], stdin: Option<&[u8]>) -> std::process::Output {
        let mut child = Command::new(&self.ssh_keygen)
            .env_clear()
            .env("HOME", self.dir.path())
            .current_dir(self.dir.path())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("ssh-keygen");
        if let Some(input) = stdin {
            std::io::Write::write_all(child.stdin.as_mut().expect("stdin"), input).expect("write");
        }
        drop(child.stdin.take());
        child.wait_with_output().expect("wait")
    }

    fn key(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        let output = self.run(
            &[
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                name,
                "-f",
                path.to_str().expect("utf-8"),
            ],
            None,
        );
        assert!(output.status.success(), "{output:?}");
        path
    }

    fn public(&self, key: &Path) -> String {
        let text = std::fs::read_to_string(key.with_extension("pub")).expect("pub");
        text.split_whitespace().take(2).collect::<Vec<_>>().join(" ")
    }

    fn fingerprint(&self, key: &Path) -> String {
        let output = self.run(
            &[
                "-l",
                "-E",
                "sha256",
                "-f",
                key.with_extension("pub").to_str().expect("utf-8"),
            ],
            None,
        );
        String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .nth(1)
            .expect("fingerprint")
            .to_string()
    }

    /// A user certificate by `ca` with this serial and key ID.
    fn certificate(&self, name: &str, ca: &Path, serial: u64, id: &str) -> PathBuf {
        let user = self.key(name);
        let output = self.run(
            &[
                "-q",
                "-s",
                ca.to_str().expect("utf-8"),
                "-I",
                id,
                "-n",
                "alice",
                "-z",
                &serial.to_string(),
                user.with_extension("pub").to_str().expect("utf-8"),
            ],
            None,
        );
        assert!(output.status.success(), "{output:?}");
        self.path(&format!("{name}-cert.pub"))
    }

    /// The signed file of `list`, signed by `key` in `namespace`.
    fn signed(&self, list: &RevocationList, key: &Path, namespace: &str) -> Vec<u8> {
        let body = list.encode().expect("encode");
        let output = self.run(
            &[
                "-Y",
                "sign",
                "-f",
                key.to_str().expect("utf-8"),
                "-n",
                namespace,
            ],
            Some(body.as_bytes()),
        );
        assert!(output.status.success(), "{output:?}");
        join_signed(&body, &String::from_utf8(output.stdout).expect("armored"))
    }

    /// A signed file of any body, as only a broken or newer authority would
    /// write it.
    fn signed_body(&self, body: &str, key: &Path) -> Vec<u8> {
        let output = self.run(
            &[
                "-Y",
                "sign",
                "-f",
                key.to_str().expect("utf-8"),
                "-n",
                SIGNATURE_NAMESPACE,
            ],
            Some(body.as_bytes()),
        );
        assert!(output.status.success(), "{output:?}");
        join_signed(body, &String::from_utf8(output.stdout).expect("armored"))
    }

    /// Whether `sshd` would refuse `certificate` with this revocation file.
    fn revoked(&self, file: &Path, certificate: &Path) -> bool {
        let output = self.run(
            &[
                "-Q",
                "-f",
                file.to_str().expect("utf-8"),
                certificate.to_str().expect("utf-8"),
            ],
            None,
        );
        match output.status.code() {
            Some(0) => false,
            Some(1) => true,
            _ => panic!("ssh-keygen cannot read {}: {output:?}", file.display()),
        }
    }

    fn target(&self, authorities: Vec<AuthorityConfig>) -> Target {
        let state = self.path("state");
        std::fs::create_dir_all(&state).expect("state");
        Target::new(TargetConfig {
            state_dir: state.clone(),
            revoked_keys: state.join("revoked-keys.krl"),
            ssh_keygen: self.ssh_keygen.clone(),
            authorities,
            journalctl: None,
            systemctl: None,
            sshd_programs: Vec::new(),
            file_bytes: None,
        })
        .expect("target")
    }

    /// The fetcher's configuration file for these authorities, as an
    /// installer writes it.
    fn config_file(&self, name: &str, authorities: &[AuthorityConfig]) -> PathBuf {
        let state = self.path("state");
        std::fs::create_dir_all(&state).expect("state");
        let mut text = format!(
            "state_dir = {:?}\nrevoked_keys = {:?}\nssh_keygen = {:?}\n",
            state,
            state.join("revoked-keys.krl"),
            self.ssh_keygen
        );
        for authority in authorities {
            text.push_str(&format!(
                "\n[[authority]]\nname = {:?}\nurl = {:?}\nca_key = {:?}\n",
                authority.name, authority.url, authority.ca_key
            ));
            if let Some(key) = &authority.list_key {
                text.push_str(&format!("list_key = {key:?}\n"));
            }
            if let Some(file) = &authority.list_key_file {
                text.push_str(&format!("list_key_file = {file:?}\n"));
            }
        }
        let path = self.path(name);
        std::fs::write(&path, text).expect("config");
        path
    }

    /// A target from a configuration file, as the fetcher makes one.
    fn loaded(&self, config: &Path) -> Target {
        Target::new(TargetConfig::load(config).expect("load")).expect("target")
    }

    /// The CA file's line for this authority's CA.
    fn ca_line(&self, ca: &Path, name: &str) -> String {
        format!("{} {name}\n", self.public(ca))
    }

    /// The CA file the fetcher keeps for `sshd`; "<missing>" when there is
    /// none.
    fn ca_file(&self) -> String {
        std::fs::read_to_string(self.path("state").join("trusted-user-ca-keys.pub"))
            .unwrap_or_else(|_| "<missing>".into())
    }
}

/// Answers as [`Answers`] does, and records the CA file as it stood when
/// each fetch began.
struct Watching<'a> {
    answers: &'a Answers,
    file: PathBuf,
    seen: RefCell<Vec<String>>,
}

impl Source for Watching<'_> {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        self.seen
            .borrow_mut()
            .push(std::fs::read_to_string(&self.file).unwrap_or_else(|_| "<missing>".into()));
        self.answers.fetch(url)
    }
}

fn authority(name: &str, ca: &Path, list_key: String) -> AuthorityConfig {
    AuthorityConfig {
        name: name.into(),
        url: format!("https://lists.invalid/{name}.txt"),
        ca_key: ca.with_extension("pub"),
        list_key: Some(list_key),
        list_key_file: None,
    }
}

fn list(name: &str, ca_fingerprint: &str, version: u64, entries: Vec<Entry>) -> RevocationList {
    RevocationList {
        authority: name.into(),
        ca_fingerprint: ca_fingerprint.into(),
        version,
        issued_unix: 1_798_000_000 + version,
        entries,
    }
}

fn refused(outcome: &Outcome, part: &str) -> bool {
    matches!(outcome, Outcome::Refused { reason } if reason.contains(part))
}

#[test]
fn test_a_single_serial_and_a_range_both_reach_the_revocation_file() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let fingerprint = fixture.fingerprint(&ca);
    let certificates: Vec<(u64, PathBuf)> = [6, 7, 8, 19, 20, 31, 32]
        .into_iter()
        .map(|serial| {
            let name = format!("serial-{serial}");
            (serial, fixture.certificate(&name, &ca, serial, &name))
        })
        .collect();
    let target = fixture.target(vec![authority("a", &ca, fixture.public(&list_key))]);
    let file = target.config().revoked_keys.clone();
    let answers = Answers::default();
    let block = list(
        "a",
        &fingerprint,
        2,
        vec![
            Entry::Serials {
                first: 7,
                last: 7,
                ca: None,
            },
            Entry::Serials {
                first: 20,
                last: 31,
                ca: None,
            },
        ],
    );
    answers.set(
        &target.config().authorities[0].url,
        fixture.signed(&block, &list_key, SIGNATURE_NAMESPACE),
    );

    let report = target.refresh(&answers);
    assert_eq!(
        report.authorities[0].1,
        Outcome::Updated { version: 2 },
        "{report:?}"
    );
    assert_eq!(report.revoked_keys, FileOutcome::Rewritten, "{report:?}");
    for (serial, certificate) in &certificates {
        let expected = matches!(serial, 7 | 20 | 31);
        assert_eq!(
            fixture.revoked(&file, certificate),
            expected,
            "serial {serial}: revoked should be {expected} (6, 8, 19 and 32 are the negative \
             controls beside the single serial and the range's ends)"
        );
    }
}

#[test]
fn test_older_or_unsigned_revocation_list_is_refused() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let other_key = fixture.key("other");
    let fingerprint = fixture.fingerprint(&ca);
    let blocked = fixture.certificate("blocked", &ca, 7, "ah-session build-02/s-1");
    let target = fixture.target(vec![authority("a", &ca, fixture.public(&list_key))]);
    let file = target.config().revoked_keys.clone();
    let url = target.config().authorities[0].url.clone();
    let answers = Answers::default();
    let round = |bytes: Vec<u8>| {
        answers.set(&url, bytes);
        target.refresh(&answers)
    };
    let block = list(
        "a",
        &fingerprint,
        2,
        vec![Entry::Serials {
            first: 7,
            last: 7,
            ca: None,
        }],
    );

    let report = round(fixture.signed(&block, &list_key, SIGNATURE_NAMESPACE));
    assert_eq!(report.authorities[0].1, Outcome::Updated { version: 2 });
    assert_eq!(report.revoked_keys, FileOutcome::Rewritten);
    assert!(
        fixture.revoked(&file, &blocked),
        "vacuity: the block is in force"
    );
    let in_force = std::fs::read(&file).expect("file");

    let lifted = list("a", &fingerprint, 1, Vec::new());
    let mut attempts: Vec<(&str, Vec<u8>, &str)> = vec![(
        "an older list",
        fixture.signed(&lifted, &list_key, SIGNATURE_NAMESPACE),
        "older than the last good version 2",
    )];
    let newer = list("a", &fingerprint, 3, Vec::new());
    attempts.push((
        "an unsigned list",
        newer.encode().expect("encode").into_bytes(),
        "not a signed list",
    ));
    attempts.push((
        "a list signed by another key",
        fixture.signed(&newer, &other_key, SIGNATURE_NAMESPACE),
        "the signature is not a's list key's",
    ));
    attempts.push((
        "a signature made for another purpose",
        fixture.signed(&newer, &list_key, "file"),
        "the signature is not a's list key's",
    ));
    let mut tampered = fixture.signed(&newer, &list_key, SIGNATURE_NAMESPACE);
    let at = tampered.windows(9).position(|window| window == b"version 3").expect("version");
    tampered[at + 8] = b'4';
    attempts.push((
        "a list changed after signing",
        tampered,
        "the signature is not a's list key's",
    ));
    attempts.push((
        "another authority's list",
        fixture.signed(
            &list("b", &fingerprint, 3, Vec::new()),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
        "names authority b, not a",
    ));
    attempts.push((
        "a list for another CA",
        fixture.signed(
            &list(
                "a",
                "SHA256:ywU1ATqm7hQYcdwVqtRNXjgFh6Kr/iYvCoOedAggt9s",
                3,
                Vec::new(),
            ),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
        "is configured with CA",
    ));
    attempts.push((
        "the same version with other content",
        fixture.signed(
            &list("a", &fingerprint, 2, Vec::new()),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
        "version 2 again",
    ));
    for (what, bytes, reason) in attempts {
        let report = round(bytes);
        assert!(
            refused(&report.authorities[0].1, reason),
            "{what}: {report:?}"
        );
        assert_eq!(report.revoked_keys, FileOutcome::Kept, "{what}");
        assert_eq!(std::fs::read(&file).expect("file"), in_force, "{what}");
        assert!(fixture.revoked(&file, &blocked), "{what} lifted the block");
    }

    let report = round(fixture.signed(&block, &list_key, SIGNATURE_NAMESPACE));
    assert_eq!(report.authorities[0].1, Outcome::Unchanged { version: 2 });
    assert_eq!(report.revoked_keys, FileOutcome::Kept);

    // Negative control: a newer list, properly signed, lifts the block.
    let report = round(fixture.signed(&newer, &list_key, SIGNATURE_NAMESPACE));
    assert_eq!(report.authorities[0].1, Outcome::Updated { version: 3 });
    assert_eq!(report.revoked_keys, FileOutcome::Rewritten);
    assert!(
        !fixture.revoked(&file, &blocked),
        "negative control: a newer list is applied"
    );
}

#[test]
fn test_two_authorities_lists_are_joined_and_neither_lifts_the_others() {
    let fixture = Fixture::new();
    let ca_a = fixture.key("ca-a");
    let ca_b = fixture.key("ca-b");
    let key_a = fixture.key("list-a");
    let key_b = fixture.key("list-b");
    let (fingerprint_a, fingerprint_b) = (fixture.fingerprint(&ca_a), fixture.fingerprint(&ca_b));
    // The same serial from each CA: a serial is the CA's own.
    let by_a = fixture.certificate("by-a", &ca_a, 7, "ah-session build-02/s-1");
    let by_b = fixture.certificate("by-b", &ca_b, 7, "ah-session build-03/s-2 nightly");
    let target = fixture.target(vec![
        authority("a", &ca_a, fixture.public(&key_a)),
        authority("b", &ca_b, fixture.public(&key_b)),
    ]);
    let file = target.config().revoked_keys.clone();
    let (url_a, url_b) = (
        target.config().authorities[0].url.clone(),
        target.config().authorities[1].url.clone(),
    );
    let answers = Answers::default();

    answers.set(
        &url_a,
        fixture.signed(
            &list(
                "a",
                &fingerprint_a,
                1,
                vec![Entry::Serials {
                    first: 7,
                    last: 7,
                    ca: None,
                }],
            ),
            &key_a,
            SIGNATURE_NAMESPACE,
        ),
    );
    let report = target.refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Updated { version: 1 });
    assert!(matches!(
        report.authorities[1].1,
        Outcome::Unreachable { .. }
    ));
    assert!(fixture.revoked(&file, &by_a), "a's block is in force");
    assert!(
        !fixture.revoked(&file, &by_b),
        "a's serial 7 does not reach b's certificates"
    );

    // b's list, empty and newer than anything of a's, lifts nothing of a's.
    answers.set(
        &url_b,
        fixture.signed(
            &list("b", &fingerprint_b, 40, Vec::new()),
            &key_b,
            SIGNATURE_NAMESPACE,
        ),
    );
    let report = target.refresh(&answers);
    assert_eq!(report.authorities[1].1, Outcome::Updated { version: 40 });
    assert!(
        fixture.revoked(&file, &by_a),
        "b's empty list leaves a's block"
    );

    // a list key cannot speak for b.
    answers.set(
        &url_b,
        fixture.signed(
            &list("b", &fingerprint_b, 41, Vec::new()),
            &key_a,
            SIGNATURE_NAMESPACE,
        ),
    );
    assert!(refused(
        &target.refresh(&answers).authorities[1].1,
        "not b's list key's"
    ));

    answers.set(
        &url_b,
        fixture.signed(
            &list(
                "b",
                &fingerprint_b,
                41,
                vec![Entry::KeyId("ah-session build-03/s-2 nightly".into())],
            ),
            &key_b,
            SIGNATURE_NAMESPACE,
        ),
    );
    answers.unset(&url_a);
    let report = target.refresh(&answers);
    assert!(matches!(
        report.authorities[0].1,
        Outcome::Unreachable { .. }
    ));
    assert_eq!(report.authorities[1].1, Outcome::Updated { version: 41 });
    assert!(
        fixture.revoked(&file, &by_a),
        "a unreachable: its last good list stays"
    );
    assert!(fixture.revoked(&file, &by_b), "b's block by key ID");
}

#[test]
fn test_a_damaged_answer_leaves_the_last_good_file() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let fingerprint = fixture.fingerprint(&ca);
    let blocked = fixture.certificate("blocked", &ca, 9, "ah-session build-02/s-1");
    // The list key from its public key file.
    let target = fixture.target(vec![AuthorityConfig {
        list_key: None,
        list_key_file: Some(list_key.with_extension("pub")),
        ..authority("a", &ca, String::new())
    }]);
    let file = target.config().revoked_keys.clone();
    let url = target.config().authorities[0].url.clone();

    // The installer's empty file, which a second run never replaces.
    assert_eq!(target.init(), Ok(true));
    assert!(!fixture.revoked(&file, &blocked), "the empty file reads");
    let answers = Answers::default();
    let good = fixture.signed(
        &list(
            "a",
            &fingerprint,
            5,
            vec![Entry::Serials {
                first: 9,
                last: 9,
                ca: None,
            }],
        ),
        &list_key,
        SIGNATURE_NAMESPACE,
    );
    answers.set(&url, good.clone());
    assert_eq!(
        target.refresh(&answers).revoked_keys,
        FileOutcome::Rewritten
    );
    assert_eq!(
        target.init(),
        Ok(false),
        "init never replaces a file that is there"
    );
    assert!(fixture.revoked(&file, &blocked));
    let in_force = std::fs::read(&file).expect("file");

    let newer = fixture.signed(
        &list("a", &fingerprint, 6, Vec::new()),
        &list_key,
        SIGNATURE_NAMESPACE,
    );
    for (what, answer) in [
        ("cut", Some(newer[..newer.len() / 2].to_vec())),
        (
            "cut in the signature",
            Some(newer[..newer.len() - 20].to_vec()),
        ),
        ("empty", Some(Vec::new())),
        (
            "not a list",
            Some(b"<html>502 Bad Gateway</html>\n".to_vec()),
        ),
        ("unreachable", None),
    ] {
        match answer {
            Some(bytes) => answers.set(&url, bytes),
            None => answers.unset(&url),
        }
        let report = target.refresh(&answers);
        assert!(
            matches!(
                report.authorities[0].1,
                Outcome::Refused { .. } | Outcome::Unreachable { .. }
            ),
            "{what}: {report:?}"
        );
        assert_eq!(report.revoked_keys, FileOutcome::Kept, "{what}");
        assert_eq!(std::fs::read(&file).expect("file"), in_force, "{what}");
    }

    // A missing file, or one that does not read (sshd would refuse every
    // key of the account), is put back from the last good list at the next
    // round, while the authority stays unreachable.
    for (what, damage) in [
        ("missing", None),
        ("cut", Some(in_force[..in_force.len() / 2].to_vec())),
        ("garbage", Some(b"not a key revocation list\n".to_vec())),
    ] {
        match damage {
            None => std::fs::remove_file(&file).expect("remove"),
            Some(bytes) => std::fs::write(&file, bytes).expect("damage"),
        }
        let report = target.refresh(&answers);
        assert!(
            matches!(report.revoked_keys, FileOutcome::PutBack(_)),
            "{what}: {report:?}"
        );
        // Built again from the same list: the same file but for the time
        // ssh-keygen writes in its header.
        assert_eq!(
            without_generated_date(std::fs::read(&file).expect("file")),
            without_generated_date(in_force.clone()),
            "{what}"
        );
        assert!(
            fixture.revoked(&file, &blocked),
            "{what}: put back from the last good list"
        );
    }
    // Negative control: a file that reads is kept as it is.
    assert_eq!(target.refresh(&answers).revoked_keys, FileOutcome::Kept);
}

#[test]
fn test_init_puts_the_last_good_lists_back_when_the_file_is_missing() {
    let fixture = Fixture::new();
    let ca_a = fixture.key("ca-a");
    let ca_b = fixture.key("ca-b");
    let list_key_a = fixture.key("list-a");
    let list_key_b = fixture.key("list-b");
    let blocked = fixture.certificate("blocked", &ca_a, 9, "ah-session build-02/s-1");
    let other = fixture.certificate("other", &ca_a, 10, "ah-session build-02/s-2");
    let target = fixture.target(vec![
        authority("a", &ca_a, fixture.public(&list_key_a)),
        authority("b", &ca_b, fixture.public(&list_key_b)),
    ]);
    let file = target.config().revoked_keys.clone();

    // No list yet: every authority is named, and init writes an empty list.
    assert_eq!(
        target.authorities_without_a_last_good_list(),
        Ok(vec!["a".to_string(), "b".to_string()])
    );
    assert_eq!(target.init(), Ok(true));
    assert!(!fixture.revoked(&file, &blocked), "the empty list reads");

    // a's list is fetched; b's authority cannot be reached.
    let answers = Answers::default();
    answers.set(
        &target.config().authorities[0].url,
        fixture.signed(
            &list(
                "a",
                &fixture.fingerprint(&ca_a),
                3,
                vec![Entry::Serials {
                    first: 9,
                    last: 9,
                    ca: None,
                }],
            ),
            &list_key_a,
            SIGNATURE_NAMESPACE,
        ),
    );
    assert_eq!(
        target.refresh(&answers).revoked_keys,
        FileOutcome::Rewritten
    );
    assert_eq!(
        target.authorities_without_a_last_good_list(),
        Ok(vec!["b".to_string()]),
        "only b has no last good list"
    );

    // At boot, or at a second install, the file is missing: init builds it
    // from the kept lists, not empty, and a round then keeps it.
    std::fs::remove_file(&file).expect("remove");
    assert_eq!(target.init(), Ok(true));
    assert!(
        fixture.revoked(&file, &blocked),
        "init puts the last good list back"
    );
    assert!(
        !fixture.revoked(&file, &other),
        "negative control: a serial no list names"
    );
    answers.unset(&target.config().authorities[0].url);
    assert_eq!(target.refresh(&answers).revoked_keys, FileOutcome::Kept);
    assert!(fixture.revoked(&file, &blocked), "the next round keeps it");
}

#[test]
fn test_a_file_that_loads_but_is_not_what_the_kept_lists_give_is_built_anew() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let blocked = fixture.certificate("blocked", &ca, 9, "ah-session build-02/s-1");
    let target = fixture.target(vec![authority("a", &ca, fixture.public(&list_key))]);
    let file = target.config().revoked_keys.clone();
    let url = target.config().authorities[0].url.clone();
    let answers = Answers::default();
    answers.set(
        &url,
        fixture.signed(
            &list(
                "a",
                &fixture.fingerprint(&ca),
                4,
                vec![Entry::Serials {
                    first: 9,
                    last: 9,
                    ca: None,
                }],
            ),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );
    assert_eq!(
        target.refresh(&answers).revoked_keys,
        FileOutcome::Rewritten
    );
    assert!(fixture.revoked(&file, &blocked));

    // A valid but empty list in its place, as a failed rebuild leaves the
    // installer's empty file: it loads, and the list is unchanged. With the
    // authority answering and without it, the next round builds it anew.
    for (what, reachable) in [("unchanged list", true), ("unreachable", false)] {
        let empty = file.with_extension("empty");
        let status = Command::new(ssh_keygen_path())
            .args(["-q", "-k", "-f"])
            .arg(&empty)
            .env_clear()
            .stdin(Stdio::null())
            .status()
            .expect("ssh-keygen");
        assert!(status.success());
        std::fs::rename(&empty, &file).expect("rename");
        assert!(
            !fixture.revoked(&file, &blocked),
            "{what}: the empty list reads"
        );
        if !reachable {
            answers.unset(&url);
        }
        let report = target.refresh(&answers);
        assert!(
            matches!(&report.revoked_keys, FileOutcome::PutBack(why)
                if why.contains("not the file the last good lists give")),
            "{what}: {report:?}"
        );
        assert!(
            fixture.revoked(&file, &blocked),
            "{what}: built anew from the kept list"
        );
    }
    // Negative control: a file that is what the kept lists give is kept, and
    // not written again.
    let before = std::fs::read(&file).expect("file");
    assert_eq!(target.refresh(&answers).revoked_keys, FileOutcome::Kept);
    assert_eq!(std::fs::read(&file).expect("file"), before);
}

#[test]
fn test_a_rebuild_that_failed_is_done_at_the_next_round_with_the_same_version() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let blocked = fixture.certificate("blocked", &ca, 9, "ah-session build-02/s-1");
    // ssh-keygen that refuses to add to a list (-u) while the flag file is
    // there, as a full disk would; otherwise the real one.
    let flag = fixture.path("updates-fail");
    let stand_in = fixture.path("ssh-keygen-stand-in");
    std::fs::write(
        &stand_in,
        format!(
            "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = -u ] && [ -e '{}' ]; then\n    \
             echo 'stand-in: cannot write the list' >&2; exit 1\n  fi\ndone\nexec '{}' \"$@\"\n",
            flag.display(),
            fixture.ssh_keygen.display()
        ),
    )
    .expect("stand-in");
    std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).expect("mode");
    let mut config = fixture
        .target(vec![authority("a", &ca, fixture.public(&list_key))])
        .config()
        .clone();
    config.ssh_keygen = stand_in;
    let target = Target::new(config).expect("target");
    let file = target.config().revoked_keys.clone();
    assert_eq!(target.init(), Ok(true), "the installer's empty list");

    let answers = Answers::default();
    answers.set(
        &target.config().authorities[0].url,
        fixture.signed(
            &list(
                "a",
                &fixture.fingerprint(&ca),
                4,
                vec![Entry::Serials {
                    first: 9,
                    last: 9,
                    ca: None,
                }],
            ),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );
    // The new list is accepted, and building the file from it fails once:
    // an error of the round, which health names.
    std::fs::write(&flag, b"").expect("flag");
    let report = target.refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Updated { version: 4 });
    assert!(
        matches!(report.revoked_keys, FileOutcome::Failed(_)),
        "{report:?}"
    );
    assert!(
        !fixture.revoked(&file, &blocked),
        "the empty list is still in force"
    );
    let health = target.file_health().expect("health names the failed build");
    assert!(
        health.contains("building it from the last good lists failed"),
        "{health}"
    );

    // The next round, with the same version: the file is built from it, and
    // the revoked certificate is refused.
    std::fs::remove_file(&flag).expect("flag");
    let report = target.refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Unchanged { version: 4 });
    assert!(
        matches!(&report.revoked_keys, FileOutcome::PutBack(why)
            if why.contains("not the file the last good lists give")),
        "{report:?}"
    );
    assert!(
        fixture.revoked(&file, &blocked),
        "the revoked certificate is refused"
    );
    assert_eq!(
        target.file_health(),
        None,
        "health is clear once a build succeeded"
    );
}

#[test]
fn test_only_lists_taken_since_a_time_count_as_taken() {
    let fixture = Fixture::new();
    let ca_a = fixture.key("ca-a");
    let ca_b = fixture.key("ca-b");
    let list_key_a = fixture.key("list-a");
    let list_key_b = fixture.key("list-b");
    let target = fixture.target(vec![
        authority("a", &ca_a, fixture.public(&list_key_a)),
        authority("b", &ca_b, fixture.public(&list_key_b)),
    ]);
    let both = || Ok(vec!["a".to_string(), "b".to_string()]);
    let since = std::time::SystemTime::now();
    assert_eq!(target.authorities_not_taken_since(since), both());

    let answers = Answers::default();
    answers.set(
        &target.config().authorities[0].url,
        fixture.signed(
            &list("a", &fixture.fingerprint(&ca_a), 1, Vec::new()),
            &list_key_a,
            SIGNATURE_NAMESPACE,
        ),
    );
    target.refresh(&answers);
    assert_eq!(
        target.authorities_not_taken_since(since),
        Ok(vec!["b".to_string()]),
        "a's list was taken at or after the time asked about"
    );
    // A list taken before the time asked about does not count: a later
    // installation with another configuration has to take it again.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    assert_eq!(target.authorities_not_taken_since(later), both());
    // The same list again (unchanged) is taken again.
    target.refresh(&answers);
    assert_eq!(
        target.authorities_not_taken_since(since),
        Ok(vec!["b".to_string()])
    );
}

#[test]
fn test_a_damaged_file_with_no_last_good_list_is_never_replaced_by_an_empty_one() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let target = fixture.target(vec![authority("a", &ca, fixture.public(&list_key))]);
    let file = target.config().revoked_keys.clone();
    assert_eq!(target.init(), Ok(true));
    assert_eq!(
        target.file_health(),
        None,
        "vacuity: the installer's file is no fault"
    );
    let damaged = b"not a key revocation list\n".to_vec();
    std::fs::write(&file, &damaged).expect("damage");
    let report = target.refresh(&Answers::default());
    assert!(
        matches!(&report.revoked_keys, FileOutcome::Failed(why) if why.contains("nothing is put in its place")),
        "{report:?}"
    );
    assert_eq!(std::fs::read(&file).expect("file"), damaged);
    // Health says so until a list has been fetched.
    let health = target.file_health().expect("health names the damaged file");
    assert!(health.contains("nothing is put in its place"), "{health}");
    // A missing one held no list: the installer's empty file stands in.
    std::fs::remove_file(&file).expect("remove");
    let report = target.refresh(&Answers::default());
    assert!(
        matches!(&report.revoked_keys, FileOutcome::PutBack(why) if why.contains("an empty one stands in")),
        "{report:?}"
    );
    let listed = fixture.run(&["-Q", "-l", "-f", file.to_str().expect("utf-8")], None);
    assert!(listed.status.success(), "the empty file loads: {listed:?}");
    let health = target.file_health().expect("health names the empty file");
    assert!(health.contains("an empty one stands in"), "{health}");
    // A fetched list ends it.
    let answers = Answers::default();
    answers.set(
        &target.config().authorities[0].url,
        fixture.signed(
            &list(
                "a",
                &fixture.fingerprint(&ca),
                1,
                vec![Entry::Serials {
                    first: 3,
                    last: 3,
                    ca: None,
                }],
            ),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );
    assert_eq!(
        target.refresh(&answers).revoked_keys,
        FileOutcome::Rewritten
    );
    assert_eq!(target.file_health(), None);
}

#[test]
fn test_a_damaged_file_is_put_back_before_a_slow_authority_is_asked() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let fingerprint = fixture.fingerprint(&ca);
    let blocked = fixture.certificate("blocked", &ca, 9, "ah-session build-02/s-1");
    let target = fixture.target(vec![authority("a", &ca, fixture.public(&list_key))]);
    let file = target.config().revoked_keys.clone();
    let url = target.config().authorities[0].url.clone();
    assert_eq!(target.init(), Ok(true));
    let answers = Answers::default();
    answers.set(
        &url,
        fixture.signed(
            &list(
                "a",
                &fingerprint,
                5,
                vec![Entry::Serials {
                    first: 9,
                    last: 9,
                    ca: None,
                }],
            ),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );
    assert_eq!(
        target.refresh(&answers).revoked_keys,
        FileOutcome::Rewritten
    );
    std::fs::write(&file, b"no list\n").expect("damage");
    // The authority is asked only after the file is back.
    struct Looks<'a>(&'a Path, &'a Fixture, &'a Path);
    impl Source for Looks<'_> {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, String> {
            assert!(
                self.1.revoked(self.0, self.2),
                "asked before the file was put back"
            );
            Err("unreachable".into())
        }
    }
    let report = target.refresh(&Looks(&file, &fixture, &blocked));
    assert!(
        matches!(report.revoked_keys, FileOutcome::PutBack(_)),
        "{report:?}"
    );
    // Put back, and a new list in the same round: both are said.
    std::fs::write(&file, b"no list\n").expect("damage");
    answers.set(
        &url,
        fixture.signed(
            &list(
                "a",
                &fingerprint,
                6,
                vec![Entry::Serials {
                    first: 9,
                    last: 9,
                    ca: None,
                }],
            ),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );
    let report = target.refresh(&answers);
    assert!(
        matches!(&report.revoked_keys, FileOutcome::PutBack(why) if why.contains("then a new list was applied")),
        "{report:?}"
    );
    assert!(fixture.revoked(&file, &blocked));
}

#[test]
fn test_health_warns_of_a_stale_list_or_fetch() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let fingerprint = fixture.fingerprint(&ca);
    let target = fixture.target(vec![authority("a", &ca, fixture.public(&list_key))]);
    let url = target.config().authorities[0].url.clone();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let warns = |at: u64, part: &str| {
        let health = target.health(at);
        health[0].warnings.iter().any(|warning| warning.contains(part))
    };
    assert!(warns(now, "has been accepted yet"), "no list yet");
    assert!(warns(now, "has succeeded yet"), "no fetch yet");

    let answers = Answers::default();
    let mut fresh = list("a", &fingerprint, 1, Vec::new());
    fresh.issued_unix = now - 60;
    answers.set(&url, fixture.signed(&fresh, &list_key, SIGNATURE_NAMESPACE));
    assert_eq!(
        target.refresh(&answers).authorities[0].1,
        Outcome::Updated { version: 1 }
    );
    let health = target.health(now);
    assert_eq!(health[0].last_good, Some((1, now - 60)));
    assert!(
        health[0].warnings.is_empty(),
        "negative control: fresh: {health:?}"
    );

    // The server keeps answering with the same list: each fetch succeeds,
    // but the list ages past an hour.
    let issued = now - 60;
    assert!(
        !warns(issued + 3600, "was issued"),
        "an hour is not yet stale"
    );
    assert!(
        warns(issued + 3660, "was issued 61 min ago"),
        "{:?}",
        target.health(issued + 3660)
    );
    // No fetch for an hour: the last stamp is the one of the round above.
    answers.unset(&url);
    let _ = target.refresh(&answers);
    assert!(
        warns(now + 2 * 3600, "has succeeded for"),
        "{:?}",
        target.health(now + 2 * 3600)
    );
    // A newer list arrives: fresh again.
    let mut newer = list("a", &fingerprint, 2, Vec::new());
    newer.issued_unix = now;
    answers.set(&url, fixture.signed(&newer, &list_key, SIGNATURE_NAMESPACE));
    assert_eq!(
        target.refresh(&answers).authorities[0].1,
        Outcome::Updated { version: 2 }
    );
    assert!(target.health(now + 60)[0].warnings.is_empty());
}

#[test]
fn test_another_authority_s_serial_applies_under_its_ca_and_an_unknown_ca_or_line_is_refused() {
    let fixture = Fixture::new();
    let ca_a = fixture.key("ca-a");
    let ca_b = fixture.key("ca-b");
    let ca_c = fixture.key("ca-c");
    let key_a = fixture.key("list-a");
    let key_b = fixture.key("list-b");
    let (fingerprint_a, fingerprint_b) = (fixture.fingerprint(&ca_a), fixture.fingerprint(&ca_b));
    let fingerprint_c = fixture.fingerprint(&ca_c);
    let by_a = fixture.certificate("by-a", &ca_a, 7, "ah-session build-02/s-1");
    let by_b = fixture.certificate("by-b", &ca_b, 7, "ah-session build-03/s-2");
    let target = fixture.target(vec![
        authority("a", &ca_a, fixture.public(&key_a)),
        authority("b", &ca_b, fixture.public(&key_b)),
    ]);
    let file = target.config().revoked_keys.clone();
    let url_a = target.config().authorities[0].url.clone();
    let answers = Answers::default();
    let refusal = |part: &str| {
        target.health(1_798_000_100)[0]
            .warnings
            .iter()
            .any(|warning| warning.contains("was refused") && warning.contains(part))
    };

    // a blocks b's certificate with serial 7 while b says nothing.
    let other = Entry::Serials {
        first: 7,
        last: 7,
        ca: Some(fingerprint_b.clone()),
    };
    answers.set(
        &url_a,
        fixture.signed(
            &list("a", &fingerprint_a, 1, vec![other.clone()]),
            &key_a,
            SIGNATURE_NAMESPACE,
        ),
    );
    let report = target.refresh(&answers);
    assert_eq!(
        report.authorities[0].1,
        Outcome::Updated { version: 1 },
        "{report:?}"
    );
    assert!(
        fixture.revoked(&file, &by_b),
        "b's serial 7, named by a under b's CA"
    );
    assert!(
        !fixture.revoked(&file, &by_a),
        "negative control: a's own serial 7 is not revoked"
    );

    // A CA that is no configured authority's: the whole list is refused,
    // the last good one stays, and health says so.
    let unknown = Entry::Serials {
        first: 8,
        last: 8,
        ca: Some(fingerprint_c.clone()),
    };
    answers.set(
        &url_a,
        fixture.signed(
            &list("a", &fingerprint_a, 2, vec![other.clone(), unknown]),
            &key_a,
            SIGNATURE_NAMESPACE,
        ),
    );
    assert!(refused(
        &target.refresh(&answers).authorities[0].1,
        "which is no configured authority's"
    ));
    assert!(fixture.revoked(&file, &by_b), "the last good list stays");
    assert!(
        refusal("no configured authority's"),
        "{:?}",
        target.health(1_798_000_100)
    );

    // A line this target does not know.
    let body = list("a", &fingerprint_a, 3, vec![other.clone()]).encode().expect("encode")
        + "quarantine 7\n";
    answers.set(&url_a, fixture.signed_body(&body, &key_a));
    assert!(refused(
        &target.refresh(&answers).authorities[0].1,
        "not an entry"
    ));
    assert!(
        refusal("not an entry"),
        "{:?}",
        target.health(1_798_000_100)
    );
    assert!(fixture.revoked(&file, &by_b));

    // A good list again: no refusal is named, and its disconnects are read.
    answers.set(
        &url_a,
        fixture.signed(
            &list(
                "a",
                &fingerprint_a,
                4,
                vec![
                    other,
                    Entry::Disconnect {
                        first: 7,
                        last: 7,
                        ca: Some(fingerprint_b.clone()),
                    },
                ],
            ),
            &key_a,
            SIGNATURE_NAMESPACE,
        ),
    );
    assert_eq!(
        target.refresh(&answers).authorities[0].1,
        Outcome::Updated { version: 4 }
    );
    assert!(!refusal(""), "{:?}", target.health(1_798_000_100));
    assert_eq!(
        target.disconnects(),
        (vec![(fingerprint_b.clone(), 7, 7)], Vec::new())
    );

    // b is taken out of the configuration, and c comes in. a's kept list
    // still names b's CA, which the target trusts no longer: its entries are
    // left out, and the rest of the file is still built.
    let key_c = fixture.key("list-c");
    let by_c = fixture.certificate("by-c", &ca_c, 3, "ah-session build-04/s-3");
    let without_b = fixture.target(vec![
        authority("a", &ca_a, fixture.public(&key_a)),
        authority("c", &ca_c, fixture.public(&key_c)),
    ]);
    let url_c = without_b.config().authorities[1].url.clone();
    answers.set(
        &url_c,
        fixture.signed(
            &list(
                "c",
                &fingerprint_c,
                1,
                vec![Entry::Serials {
                    first: 3,
                    last: 3,
                    ca: None,
                }],
            ),
            &key_c,
            SIGNATURE_NAMESPACE,
        ),
    );
    let report = without_b.refresh(&answers);
    assert_eq!(
        report.authorities[1].1,
        Outcome::Updated { version: 1 },
        "{report:?}"
    );
    assert_eq!(report.revoked_keys, FileOutcome::Rewritten, "{report:?}");
    assert!(
        fixture.revoked(&file, &by_c),
        "c's serial 3 is in the new file"
    );
    let left_out = |target: &Target| {
        target.health(1_798_000_100)[0]
            .warnings
            .iter()
            .any(|warning| warning.contains(&fingerprint_b) && warning.contains("left out"))
    };
    assert!(
        left_out(&without_b),
        "{:?}",
        without_b.health(1_798_000_100)
    );
    assert!(
        !left_out(&target),
        "negative control: with b configured, nothing is left out"
    );

    // A connection a disconnect entry names that could not be confirmed as
    // closed is reported until a round leaves none.
    assert_eq!(target.disconnect_warning(1_798_000_100), None, "vacuity");
    target
        .record_disconnect_round(&["the connection of certificate serial 7 stays open: x".into()])
        .expect("record");
    let warning = target.disconnect_warning(u64::MAX / 2).expect("a warning");
    assert!(
        warning.starts_with(
            "1 connection that a disconnect entry names could not be confirmed as closed"
        ) && warning.contains("serial 7 stays open: x"),
        "{warning}"
    );
    target.record_disconnect_round(&[]).expect("clear");
    assert_eq!(target.disconnect_warning(1_798_000_100), None);

    // Connections whether a disconnect entry names cannot be told are
    // counted, as information: never a warning.
    assert_eq!(target.untold_info(1_798_000_100), None, "vacuity");
    target
        .record_untold_round(&[
            "process 41, the monitor of a connection of alice, cannot be told".into(),
            "process 42, the monitor of a connection of bob, cannot be told".into(),
        ])
        .expect("record");
    let info = target.untold_info(u64::MAX / 2).expect("information");
    assert!(
        info.starts_with("2 open connections")
            && info.contains("process 41")
            && info.contains("process 42"),
        "{info}"
    );
    assert_eq!(target.disconnect_warning(u64::MAX / 2), None, "no warning");
    assert!(
        target.health(u64::MAX / 2).iter().all(|authority| authority
            .warnings
            .iter()
            .all(|warning| !warning.contains("cannot be told"))),
        "no warning of an authority either"
    );
    target.record_untold_round(&[]).expect("clear");
    assert_eq!(target.untold_info(1_798_000_100), None);
}

/// A KRL with its header's generated_date (the u64 after the magic, the
/// format version and the KRL version) set to zero.
fn without_generated_date(mut krl: Vec<u8>) -> Vec<u8> {
    if krl.len() >= 28 {
        krl[20..28].fill(0);
    }
    krl
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
}

#[test]
fn test_a_round_stamps_the_digest_of_the_configuration_it_read() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let fingerprint = fixture.fingerprint(&ca);
    let config = fixture.config_file(
        "fetch.toml",
        &[authority("a", &ca, fixture.public(&list_key))],
    );
    let digest = TargetConfig::load(&config).expect("load").digest().expect("digest");
    assert!(
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{digest}"
    );
    let target = fixture.loaded(&config);
    assert_eq!(
        target.authorities_not_taken_under(&digest),
        Ok(vec!["a".to_string()]),
        "vacuity: no round has taken a list yet"
    );
    let answers = Answers::default();
    answers.set(
        &target.config().authorities[0].url,
        fixture.signed(
            &list("a", &fingerprint, 1, vec![]),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );

    let report = target.refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Updated { version: 1 });
    assert_eq!(target.authorities_not_taken_under(&digest), Ok(vec![]));
    assert_eq!(
        target.authorities_not_taken_under(&"0".repeat(64)),
        Ok(vec!["a".to_string()]),
        "negative control: a round under another configuration does not count"
    );
    let stamp = std::fs::read_to_string(fixture.path("state/lists/a.fetched")).expect("stamp");
    assert_eq!(
        stamp.split_whitespace().nth(1),
        Some(digest.as_str()),
        "{stamp}"
    );
    // `ah health` reads the time in it.
    let health = target.health(now_unix());
    assert!(
        health[0].last_fetch_unix.is_some()
            && health[0].warnings.iter().all(|warning| !warning.contains("has succeeded")),
        "{health:?}"
    );

    // A stamp without the digest, as a round before this change wrote it.
    std::fs::write(
        fixture.path("state/lists/a.fetched"),
        format!("{}\n", now_unix()),
    )
    .expect("old stamp");
    assert_eq!(
        target.authorities_not_taken_under(&digest),
        Ok(vec!["a".to_string()])
    );
    let report = target.refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Unchanged { version: 1 });
    assert_eq!(
        target.authorities_not_taken_under(&digest),
        Ok(vec![]),
        "a round that confirms the list under this configuration counts"
    );
}

#[test]
fn test_a_key_file_rewritten_under_the_same_path_changes_the_digest() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let next_ca = fixture.key("ca-a2");
    let list_key = fixture.key("list-a");
    let next_list_key = fixture.key("list-a2");
    let mut a = authority("a", &ca, String::new());
    a.list_key = None;
    a.list_key_file = Some(list_key.with_extension("pub"));
    let config = fixture.config_file("fetch.toml", &[a]);
    let digest = || TargetConfig::load(&config).expect("load").digest().expect("digest");
    let first = digest();
    assert_eq!(digest(), first, "the same files give the same digest");
    let config_bytes = std::fs::read(&config).expect("config");

    std::fs::copy(next_ca.with_extension("pub"), ca.with_extension("pub")).expect("rotate");
    let rotated = digest();
    assert_ne!(rotated, first, "a CA key rewritten under the same path");
    std::fs::copy(
        next_list_key.with_extension("pub"),
        list_key.with_extension("pub"),
    )
    .expect("rotate");
    assert_ne!(
        digest(),
        rotated,
        "a list key file rewritten under the same path"
    );
    assert_eq!(
        std::fs::read(&config).expect("config"),
        config_bytes,
        "vacuity: the configuration file itself did not change"
    );

    let built = fixture.target(vec![authority("a", &ca, fixture.public(&list_key))]);
    assert!(
        built.config().digest().is_err(),
        "a configuration not read from a file has no digest, so no round of it counts"
    );
}

#[test]
fn test_a_round_that_read_the_configuration_before_it_was_rewritten_does_not_count() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let fingerprint = fixture.fingerprint(&ca);
    let old = authority("a", &ca, fixture.public(&list_key));
    let mut new = old.clone();
    new.url = "https://lists.invalid/elsewhere/a.txt".into();
    let config = fixture.config_file("fetch.toml", std::slice::from_ref(&old));
    let running = fixture.loaded(&config);
    fixture.config_file("fetch.toml", std::slice::from_ref(&new));
    let digest = TargetConfig::load(&config).expect("load").digest().expect("digest");
    let answers = Answers::default();
    let signed = fixture.signed(
        &list("a", &fingerprint, 1, vec![]),
        &list_key,
        SIGNATURE_NAMESPACE,
    );
    answers.set(&old.url, signed.clone());
    answers.set(&new.url, signed);

    let report = running.refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Updated { version: 1 });
    assert_eq!(
        running.authorities_not_taken_under(&digest),
        Ok(vec!["a".to_string()]),
        "the round read the configuration before it was rewritten"
    );
    let report = fixture.loaded(&config).refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Unchanged { version: 1 });
    assert_eq!(
        running.authorities_not_taken_under(&digest),
        Ok(vec![]),
        "negative control: a round that read the new configuration counts"
    );
}

#[test]
fn test_a_ca_enters_the_ca_file_only_once_a_list_under_that_key_is_accepted() {
    use std::os::unix::fs::PermissionsExt as _;
    let fixture = Fixture::new();
    let ca_a = fixture.key("ca-a");
    let ca_b = fixture.key("ca-b");
    let list_a = fixture.key("list-a");
    let list_b = fixture.key("list-b");
    let target = fixture.target(vec![
        authority("a", &ca_a, fixture.public(&list_a)),
        authority("b", &ca_b, fixture.public(&list_b)),
    ]);
    let file = fixture.path("state/trusted-user-ca-keys.pub");
    assert_eq!(fixture.ca_file(), "<missing>", "vacuity");
    target.prune_trusted_cas().expect("prune");
    assert_eq!(fixture.ca_file(), "", "before any list, no CA is trusted");
    let mode = || std::fs::metadata(&file).expect("ca file").permissions().mode() & 0o777;
    assert_eq!(mode(), 0o644);

    let answers = Answers::default();
    answers.set(
        &target.config().authorities[0].url,
        fixture.signed(
            &list("a", &fixture.fingerprint(&ca_a), 1, vec![]),
            &list_a,
            SIGNATURE_NAMESPACE,
        ),
    );
    let report = target.refresh(&answers);
    assert!(
        matches!(report.authorities[1].1, Outcome::Unreachable { .. }),
        "{report:?}"
    );
    assert_eq!(report.ca_file, Ok(()), "{report:?}");
    assert_eq!(fixture.ca_file(), fixture.ca_line(&ca_a, "a"));
    assert_eq!(
        target.authorities_without_a_last_good_list(),
        Ok(vec!["b".to_string()])
    );

    answers.set(
        &target.config().authorities[1].url,
        fixture.signed(
            &list("b", &fixture.fingerprint(&ca_b), 1, vec![]),
            &list_b,
            SIGNATURE_NAMESPACE,
        ),
    );
    let report = target.refresh(&answers);
    assert_eq!(report.ca_file, Ok(()), "{report:?}");
    assert_eq!(
        fixture.ca_file(),
        fixture.ca_line(&ca_a, "a") + &fixture.ca_line(&ca_b, "b"),
        "one line per CA, in the configuration's order"
    );
    assert_eq!(mode(), 0o644);
}

#[test]
fn test_a_ca_enters_the_ca_file_only_once_its_list_is_in_force() {
    let fixture = Fixture::new();
    let ca_a = fixture.key("ca-a");
    let ca_b = fixture.key("ca-b");
    let list_a = fixture.key("list-a");
    let list_b = fixture.key("list-b");
    let blocked = fixture.certificate("blocked", &ca_a, 5, "ah-session build-02/s-1");
    let target = fixture.target(vec![
        authority("a", &ca_a, fixture.public(&list_a)),
        authority("b", &ca_b, fixture.public(&list_b)),
    ]);
    let file = target.config().revoked_keys.clone();
    let answers = Answers::default();
    answers.set(
        &target.config().authorities[0].url,
        fixture.signed(
            &list(
                "a",
                &fixture.fingerprint(&ca_a),
                1,
                vec![Entry::Serials {
                    first: 5,
                    last: 5,
                    ca: None,
                }],
            ),
            &list_a,
            SIGNATURE_NAMESPACE,
        ),
    );
    // b's CA key cannot be read, so no revocation file can be built.
    let b_key = ca_b.with_extension("pub");
    let away = ca_b.with_extension("away");
    std::fs::rename(&b_key, &away).expect("move b's CA key away");

    let report = target.refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Updated { version: 1 });
    assert!(
        matches!(report.revoked_keys, FileOutcome::Failed(_)),
        "vacuity: the build fails: {report:?}"
    );
    assert!(
        !file.exists() || !fixture.revoked(&file, &blocked),
        "vacuity: a's revocation is not in force"
    );
    assert_eq!(
        fixture.ca_file(),
        "",
        "a's CA is not trusted while the certificates its list revokes are not refused"
    );
    assert!(report.ca_file.is_err(), "{report:?}");

    std::fs::rename(&away, &b_key).expect("put b's CA key back");
    let report = target.refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Unchanged { version: 1 });
    assert!(
        fixture.revoked(&file, &blocked),
        "negative control: built, the revocation is in force: {report:?}"
    );
    assert_eq!(
        fixture.ca_file(),
        fixture.ca_line(&ca_a, "a"),
        "negative control: once the file is built, a's CA enters"
    );
}

#[test]
fn test_a_rotated_ca_leaves_the_ca_file_before_the_round_asks_any_authority() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let next_ca = fixture.key("ca-a2");
    let list_key = fixture.key("list-a");
    let old_fingerprint = fixture.fingerprint(&ca);
    let old_line = fixture.ca_line(&ca, "a");
    let target = fixture.target(vec![authority("a", &ca, fixture.public(&list_key))]);
    let url = target.config().authorities[0].url.clone();
    let answers = Answers::default();
    answers.set(
        &url,
        fixture.signed(
            &list("a", &old_fingerprint, 1, vec![]),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );
    target.refresh(&answers);
    assert_eq!(fixture.ca_file(), old_line, "vacuity");

    std::fs::copy(next_ca.with_extension("pub"), ca.with_extension("pub")).expect("rotate");
    let watching = Watching {
        answers: &answers,
        file: fixture.path("state/trusted-user-ca-keys.pub"),
        seen: RefCell::default(),
    };
    let report = target.refresh(&watching);
    assert_eq!(
        watching.seen.borrow().as_slice(),
        [String::new()],
        "the old CA left before the authority was asked"
    );
    assert!(refused(&report.authorities[0].1, "is for CA"), "{report:?}");
    assert_eq!(
        fixture.ca_file(),
        "",
        "the old key's list does not count for the new key"
    );
    assert!(
        matches!(&report.ca_file, Err(error) if error.contains("of a was accepted under another CA key")),
        "the round fails, naming the CA it does not trust: {report:?}"
    );
    // Nor does a line of the new key that the fetcher never vouched for.
    std::fs::write(
        fixture.path("state/trusted-user-ca-keys.pub"),
        fixture.ca_line(&next_ca, "a"),
    )
    .expect("a line put there");
    target.prune_trusted_cas().expect("prune");
    assert_eq!(
        fixture.ca_file(),
        "",
        "its kept list was accepted under the old key"
    );

    answers.set(
        &url,
        fixture.signed(
            &list("a", &fixture.fingerprint(&next_ca), 2, vec![]),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );
    let report = target.refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Updated { version: 2 });
    assert_eq!(fixture.ca_file(), fixture.ca_line(&next_ca, "a"));
    assert_eq!(report.ca_file, Ok(()), "{report:?}");
}

#[test]
fn test_a_ca_no_longer_configured_leaves_the_ca_file_before_the_round_asks_any_authority() {
    let fixture = Fixture::new();
    let ca_a = fixture.key("ca-a");
    let ca_b = fixture.key("ca-b");
    let list_a = fixture.key("list-a");
    let list_b = fixture.key("list-b");
    let a = authority("a", &ca_a, fixture.public(&list_a));
    let b = authority("b", &ca_b, fixture.public(&list_b));
    let both = fixture.target(vec![a.clone(), b.clone()]);
    let answers = Answers::default();
    answers.set(
        &a.url,
        fixture.signed(
            &list("a", &fixture.fingerprint(&ca_a), 1, vec![]),
            &list_a,
            SIGNATURE_NAMESPACE,
        ),
    );
    answers.set(
        &b.url,
        fixture.signed(
            &list("b", &fixture.fingerprint(&ca_b), 1, vec![]),
            &list_b,
            SIGNATURE_NAMESPACE,
        ),
    );
    both.refresh(&answers);
    let line_a = fixture.ca_line(&ca_a, "a");
    let line_b = fixture.ca_line(&ca_b, "b");
    assert_eq!(fixture.ca_file(), format!("{line_a}{line_b}"), "vacuity");

    let watch = || Watching {
        answers: &answers,
        file: fixture.path("state/trusted-user-ca-keys.pub"),
        seen: RefCell::default(),
    };
    let watching = watch();
    fixture.target(vec![a.clone()]).refresh(&watching);
    assert_eq!(
        watching.seen.borrow().as_slice(),
        std::slice::from_ref(&line_a)
    );
    assert_eq!(fixture.ca_file(), line_a);

    // Named again, b's kept list does not bring its CA back before a round
    // has taken or confirmed it.
    answers.unset(&b.url);
    let watching = watch();
    let report = fixture.target(vec![a.clone(), b.clone()]).refresh(&watching);
    assert!(
        matches!(report.authorities[1].1, Outcome::Unreachable { .. }),
        "{report:?}"
    );
    assert_eq!(watching.seen.borrow()[0], line_a);
    assert_eq!(fixture.ca_file(), line_a);
    assert!(
        matches!(&report.ca_file, Err(error) if error.contains("list of b yet")),
        "the round fails, naming the CA it does not trust yet: {report:?}"
    );
    answers.set(
        &b.url,
        fixture.signed(
            &list("b", &fixture.fingerprint(&ca_b), 1, vec![]),
            &list_b,
            SIGNATURE_NAMESPACE,
        ),
    );
    let report = fixture.target(vec![a, b]).refresh(&answers);
    assert_eq!(report.authorities[1].1, Outcome::Unchanged { version: 1 });
    assert_eq!(fixture.ca_file(), format!("{line_a}{line_b}"));
}

#[test]
fn test_a_refused_newer_list_leaves_the_ca_in_the_ca_file() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let other_key = fixture.key("other");
    let fingerprint = fixture.fingerprint(&ca);
    let target = fixture.target(vec![authority("a", &ca, fixture.public(&list_key))]);
    let url = target.config().authorities[0].url.clone();
    let answers = Answers::default();
    answers.set(
        &url,
        fixture.signed(
            &list("a", &fingerprint, 2, vec![]),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );
    target.refresh(&answers);
    let line = fixture.ca_line(&ca, "a");
    assert_eq!(fixture.ca_file(), line, "vacuity");
    for (what, bytes) in [
        (
            "older",
            fixture.signed(
                &list("a", &fingerprint, 1, vec![]),
                &list_key,
                SIGNATURE_NAMESPACE,
            ),
        ),
        (
            "signed by another key",
            fixture.signed(
                &list("a", &fingerprint, 3, vec![]),
                &other_key,
                SIGNATURE_NAMESPACE,
            ),
        ),
    ] {
        answers.set(&url, bytes);
        let report = target.refresh(&answers);
        assert!(
            matches!(report.authorities[0].1, Outcome::Refused { .. }),
            "{what}: {report:?}"
        );
        assert_eq!(
            fixture.ca_file(),
            line,
            "{what}: the last good list stays in force"
        );
    }
}

#[test]
fn test_a_ca_key_file_with_two_keys_puts_no_line_and_fails_the_round() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let second = fixture.key("ca-x");
    let list_key = fixture.key("list-a");
    let fingerprint = fixture.fingerprint(&ca);
    let target = fixture.target(vec![authority("a", &ca, fixture.public(&list_key))]);
    let answers = Answers::default();
    answers.set(
        &target.config().authorities[0].url,
        fixture.signed(
            &list("a", &fingerprint, 1, vec![]),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );
    target.refresh(&answers);
    assert_eq!(fixture.ca_file(), fixture.ca_line(&ca, "a"), "vacuity");

    let both = format!(
        "{}\n{}",
        std::fs::read_to_string(ca.with_extension("pub")).expect("ca"),
        std::fs::read_to_string(second.with_extension("pub")).expect("ca")
    );
    std::fs::write(ca.with_extension("pub"), both).expect("two keys");
    let report = target.refresh(&answers);
    assert!(
        matches!(&report.ca_file, Err(error) if error.contains("one key")),
        "{report:?}"
    );
    assert_eq!(fixture.ca_file(), "");
}

#[test]
fn test_a_round_exits_1_and_names_each_authority_without_a_last_good_list() {
    let fixture = Fixture::new();
    let ca_a = fixture.key("ca-a");
    let ca_b = fixture.key("ca-b");
    let list_a = fixture.key("list-a");
    let list_b = fixture.key("list-b");
    let mut a = authority("a", &ca_a, fixture.public(&list_a));
    let mut b = authority("b", &ca_b, fixture.public(&list_b));
    a.url = format!("file://{}", fixture.path("a.txt").display());
    b.url = format!("file://{}", fixture.path("b.txt").display());
    let config = fixture.config_file("fetch.toml", &[a, b]);
    let round = || {
        let output = Command::new(env!("CARGO_BIN_EXE_ah-key-revocation-fetch"))
            .env_clear()
            .env("HOME", fixture.path("state"))
            .arg("--config")
            .arg(&config)
            .output()
            .expect("fetcher");
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    std::fs::write(
        fixture.path("a.txt"),
        fixture.signed(
            &list("a", &fixture.fingerprint(&ca_a), 1, vec![]),
            &list_a,
            SIGNATURE_NAMESPACE,
        ),
    )
    .expect("a's list");

    let init = Command::new(env!("CARGO_BIN_EXE_ah-key-revocation-fetch"))
        .env_clear()
        .env("HOME", fixture.path("state"))
        .args(["--init", "--config"])
        .arg(&config)
        .output()
        .expect("fetcher");
    assert!(init.status.success(), "{init:?}");
    assert_eq!(
        fixture.ca_file(),
        "",
        "--init writes the CA file, empty: no CA yet"
    );

    let (code, stderr) = round();
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("no list of b has been accepted yet") && stderr.contains("a: version 1"),
        "{stderr}"
    );
    std::fs::write(
        fixture.path("b.txt"),
        fixture.signed(
            &list("b", &fixture.fingerprint(&ca_b), 1, vec![]),
            &list_b,
            SIGNATURE_NAMESPACE,
        ),
    )
    .expect("b's list");
    let (code, stderr) = round();
    assert_eq!(code, Some(0), "negative control: {stderr}");
    assert_eq!(
        fixture.ca_file(),
        fixture.ca_line(&ca_a, "a") + &fixture.ca_line(&ca_b, "b")
    );
}

#[test]
fn test_a_ca_file_that_cannot_be_read_counts_as_empty_and_is_written_anew() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let target = fixture.target(vec![authority("a", &ca, fixture.public(&list_key))]);
    let url = target.config().authorities[0].url.clone();
    let answers = Answers::default();
    let signed = fixture.signed(
        &list("a", &fixture.fingerprint(&ca), 1, vec![]),
        &list_key,
        SIGNATURE_NAMESPACE,
    );
    answers.set(&url, signed.clone());
    target.refresh(&answers);
    let line = fixture.ca_line(&ca, "a");
    assert_eq!(fixture.ca_file(), line, "vacuity");
    let file = fixture.path("state/trusted-user-ca-keys.pub");
    answers.unset(&url);

    // Not UTF-8, with the line in it: it does not count as there.
    let mut bytes = b"\xff\n".to_vec();
    bytes.extend_from_slice(line.as_bytes());
    std::fs::write(&file, bytes).expect("damage");
    let report = target.refresh(&answers);
    assert!(
        matches!(report.authorities[0].1, Outcome::Unreachable { .. }),
        "{report:?}"
    );
    assert_eq!(
        fixture.ca_file(),
        "",
        "only lists this round took may enter"
    );
    assert!(
        matches!(&report.ca_file, Err(error) if error.contains("cannot be read")),
        "{report:?}"
    );

    // A FIFO is never opened: the round ends, and a plain file replaces it.
    std::fs::remove_file(&file).expect("remove");
    let fifo = std::ffi::CString::new(file.to_str().expect("utf-8")).expect("path");
    // SAFETY: mkfifo with a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0, "mkfifo");
    let report = target.refresh(&answers);
    assert!(
        matches!(&report.ca_file, Err(error) if error.contains("not a plain file")),
        "{report:?}"
    );
    assert!(std::fs::symlink_metadata(&file).expect("file").is_file());
    assert_eq!(fixture.ca_file(), "");

    answers.set(&url, signed);
    let report = target.refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Unchanged { version: 1 });
    assert_eq!(
        fixture.ca_file(),
        line,
        "negative control: a round that confirms it"
    );
    assert_eq!(report.ca_file, Ok(()), "{report:?}");
}

#[test]
fn test_two_authorities_with_one_ca_each_need_their_own_list() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca");
    let list_a = fixture.key("list-a");
    let list_b = fixture.key("list-b");
    let a = authority("a", &ca, fixture.public(&list_a));
    let b = authority("b", &ca, fixture.public(&list_b));
    let fingerprint = fixture.fingerprint(&ca);
    let answers = Answers::default();
    answers.set(
        &a.url,
        fixture.signed(
            &list("a", &fingerprint, 1, vec![]),
            &list_a,
            SIGNATURE_NAMESPACE,
        ),
    );
    answers.set(
        &b.url,
        fixture.signed(
            &list("b", &fingerprint, 1, vec![]),
            &list_b,
            SIGNATURE_NAMESPACE,
        ),
    );
    fixture.target(vec![a.clone(), b.clone()]).refresh(&answers);
    let (line_a, line_b) = (fixture.ca_line(&ca, "a"), fixture.ca_line(&ca, "b"));
    assert_eq!(fixture.ca_file(), format!("{line_a}{line_b}"), "vacuity");
    fixture.target(vec![a.clone()]).prune_trusted_cas().expect("prune");
    assert_eq!(fixture.ca_file(), line_a);

    // b again, unreachable: a's line of the same CA does not stand for it.
    answers.unset(&b.url);
    let report = fixture.target(vec![a, b.clone()]).refresh(&answers);
    assert_eq!(fixture.ca_file(), line_a);
    assert!(
        matches!(&report.ca_file, Err(error) if error.contains("list of b yet")),
        "{report:?}"
    );
    // a goes: nothing of b's was taken under this configuration.
    fixture.target(vec![b]).prune_trusted_cas().expect("prune");
    assert_eq!(fixture.ca_file(), "");
}

#[test]
fn test_a_stamp_never_outlives_the_list_it_was_written_for() {
    let fixture = Fixture::new();
    let ca = fixture.key("ca-a");
    let list_key = fixture.key("list-a");
    let fingerprint = fixture.fingerprint(&ca);
    let old = authority("a", &ca, fixture.public(&list_key));
    let mut new = old.clone();
    new.url = "https://lists.invalid/elsewhere/a.txt".into();
    let config = fixture.config_file("fetch.toml", std::slice::from_ref(&old));
    let first = TargetConfig::load(&config).expect("load").digest().expect("digest");
    let answers = Answers::default();
    answers.set(
        &old.url,
        fixture.signed(
            &list("a", &fingerprint, 1, vec![]),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );
    fixture.loaded(&config).refresh(&answers);
    assert_eq!(
        fixture.loaded(&config).authorities_not_taken_under(&first),
        Ok(vec![]),
        "vacuity"
    );

    // Under another configuration a newer list is kept, and its stamp
    // cannot be written.
    fixture.config_file("fetch.toml", std::slice::from_ref(&new));
    answers.set(
        &new.url,
        fixture.signed(
            &list("a", &fingerprint, 2, vec![]),
            &list_key,
            SIGNATURE_NAMESPACE,
        ),
    );
    std::fs::create_dir(fixture.path("state/lists/.a.fetched.new")).expect("in the way");
    let report = fixture.loaded(&config).refresh(&answers);
    assert_eq!(report.authorities[0].1, Outcome::Updated { version: 2 });
    assert_eq!(
        fixture.loaded(&config).authorities_not_taken_under(&first),
        Ok(vec!["a".to_string()]),
        "the stamp of the first configuration does not stand for the list kept since"
    );
}
