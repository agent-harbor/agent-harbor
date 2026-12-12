// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fake-ACL tests of the private-directory decision (#639).
//!
//! The policy in `super` is driven against an in-memory model of Windows
//! directories, owners and DACLs, so these tests run on every platform. The
//! model is faithful where the decision depends on it:
//!
//! - a directory created from a security descriptor that carries a DACL gets
//!   exactly that DACL (protected when the SDDL says `P`);
//! - one created from a descriptor without a DACL inherits its parent's
//!   inheritable entries, unprotected — what a plain `create_dir_all` does,
//!   and how the volume root's `Authenticated Users: Modify` reached the
//!   backstore base;
//! - every DACL a directory has carried is recorded, so a test can prove a
//!   directory never carried the inherited one, not even for an instant.
//!
//! The real Windows security API is exercised by `windows_tests.rs`.

use super::*;
use std::cell::RefCell;
use std::collections::BTreeMap;

const USER: &str = "S-1-5-21-1111111111-2222222222-3333333333-1001";
const OTHER_USER: &str = "S-1-5-21-1111111111-2222222222-3333333333-1002";
const AUTHENTICATED_USERS: &str = "S-1-5-11";
/// `icacls`'s `M`: `FILE_GENERIC_READ | FILE_GENERIC_WRITE |
/// FILE_GENERIC_EXECUTE | DELETE`.
const MODIFY: u32 = 0x0013_01BF;
const INHERITED_ACE: u8 = 0x10;

/// The DACL of a freshly formatted NTFS or ReFS volume's root, as far as the
/// decision is concerned: `Authenticated Users` get `Modify` on everything
/// created below it, unless the new object's DACL is protected.
const VOLUME_ROOT_DACL: &str =
    "D:(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1301bf;;;AU)(A;OICI;0x1200a9;;;BU)";

const VOLUME: &str = "/vol";
const BASE: &str = "/vol/AgentHarbor/agentharborfs-backstores";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dir,
    File,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Acl {
    protected: bool,
    /// `None`: a NULL DACL.
    aces: Option<Vec<AceFacts>>,
}

#[derive(Debug, Clone)]
struct Node {
    kind: Kind,
    owner: String,
    acl: Acl,
    /// Every DACL the object has carried, the one it was created with first.
    history: Vec<Acl>,
    /// `false`: replacing the DACL fails with `PermissionDenied`, as it does
    /// without `WRITE_DAC`.
    dacl_writable: bool,
    /// `true`: replacing the DACL reports success and changes nothing.
    dacl_writes_ignored: bool,
}

impl Node {
    fn new(kind: Kind, owner: &str, acl: Acl) -> Self {
        Self {
            kind,
            owner: owner.to_string(),
            history: vec![acl.clone()],
            acl,
            dacl_writable: true,
            dacl_writes_ignored: false,
        }
    }
}

/// The test's own log file (AGENTS.md, "Test writing guidelines"): every
/// call the policy made of the model, and the model's final state, written
/// when the test ends. Its path and size are printed only when the test
/// fails, so a passing run prints nothing.
struct TestLog {
    path: PathBuf,
    lines: RefCell<Vec<String>>,
}

impl TestLog {
    /// A log named after the running test (libtest names each test's
    /// thread after it) and this process.
    fn start() -> Self {
        let test = std::thread::current().name().unwrap_or("private_dir-test").replace("::", "-");
        let path = std::env::temp_dir()
            .join("agentharborfs-core-test-logs")
            .join(format!("{test}-{}.log", std::process::id()));
        Self {
            path,
            lines: RefCell::new(Vec::new()),
        }
    }

    fn line(&self, line: impl Into<String>) {
        self.lines.borrow_mut().push(line.into());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let mut text = self.lines.borrow().join("\n");
        text.push('\n');
        let written = self
            .path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&self.path, &text));
        if std::thread::panicking() {
            use std::io::Write as _;
            let mut stderr = std::io::stderr().lock();
            let _ = match written {
                Ok(()) => writeln!(
                    stderr,
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    text.len()
                ),
                Err(e) => writeln!(
                    stderr,
                    "could not write the test log {}: {e}",
                    self.path.display()
                ),
            };
        }
    }
}

/// Windows as the policy sees it, in memory.
struct FakeWindows {
    user: String,
    nodes: RefCell<BTreeMap<PathBuf, Node>>,
    /// Every directory whose DACL the policy replaced, in order.
    dacl_writes: RefCell<Vec<PathBuf>>,
    log: TestLog,
}

impl Drop for FakeWindows {
    fn drop(&mut self) {
        self.log.line("final state:");
        for (path, node) in self.nodes.borrow().iter() {
            self.log.line(format!("  {}: {node:?}", path.display()));
        }
        self.log.line(format!("DACL writes: {:?}", self.dacl_writes.borrow()));
    }
}

impl FakeWindows {
    /// A filesystem with one volume, `/vol`, whose root has the default
    /// DACL.
    fn with_volume() -> Self {
        Self::with_volume_as(USER)
    }

    /// [`Self::with_volume`], seen by a process running as `user`.
    fn with_volume_as(user: &str) -> Self {
        let fake = Self {
            user: user.to_string(),
            nodes: RefCell::new(BTreeMap::new()),
            dacl_writes: RefCell::new(Vec::new()),
            log: TestLog::start(),
        };
        fake.log.line(format!("process user: {user}"));
        let root_acl = parse_dacl("D:P(A;OICI;FA;;;SY)").expect("root DACL");
        fake.put("/", Node::new(Kind::Dir, SYSTEM_SID, root_acl));
        let volume_acl = parse_dacl(VOLUME_ROOT_DACL).expect("volume DACL");
        fake.put(VOLUME, Node::new(Kind::Dir, ADMINISTRATORS_SID, volume_acl));
        fake
    }

    fn put(&self, path: &str, node: Node) {
        self.nodes.borrow_mut().insert(PathBuf::from(path), node);
    }

    fn node(&self, path: &str) -> Node {
        self.nodes
            .borrow()
            .get(Path::new(path))
            .cloned()
            .unwrap_or_else(|| panic!("{path} does not exist in the model"))
    }

    fn update(&self, path: &str, change: impl FnOnce(&mut Node)) {
        let mut nodes = self.nodes.borrow_mut();
        change(nodes.get_mut(Path::new(path)).expect("node exists"));
    }

    /// What `std::fs::create_dir` does: a directory owned by `owner` that
    /// inherits its parent's inheritable entries.
    fn mkdir_plain(&self, path: &str, owner: &str) {
        let parent = Path::new(path).parent().expect("parent");
        let inherited = self.inherit_from(parent).expect("parent exists");
        self.put(path, Node::new(Kind::Dir, owner, inherited));
    }

    /// The DACL a new directory inherits from `parent`: its container-
    /// inheritable entries, marked inherited, unprotected.
    fn inherit_from(&self, parent: &Path) -> Option<Acl> {
        let nodes = self.nodes.borrow();
        let parent = nodes.get(parent)?;
        let aces = parent.acl.aces.as_ref().map(|aces| {
            aces.iter()
                .filter(|ace| ace.flags & 0x02 != 0)
                .map(|ace| AceFacts {
                    flags: (ace.flags & INHERIT_TO_CHILDREN) | INHERITED_ACE,
                    ..ace.clone()
                })
                .collect()
        });
        Some(Acl {
            protected: false,
            aces,
        })
    }
}

impl AclPlatform for FakeWindows {
    type Object = PathBuf;

    fn user_sid(&self) -> io::Result<String> {
        Ok(self.user.clone())
    }

    fn create_dir_with_sddl(&self, path: &Path, sddl: &str) -> io::Result<()> {
        self.log.line(format!("create_dir_with_sddl({}, {sddl})", path.display()));
        if self.nodes.borrow().contains_key(path) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let parent_is_dir = self.nodes.borrow().get(parent).map(|n| n.kind) == Some(Kind::Dir);
        if !parent_is_dir {
            return Err(io::ErrorKind::NotFound.into());
        }
        let (owner, dacl) = parse_sddl(sddl)?;
        // A descriptor without a DACL leaves the DACL to inheritance.
        let acl = match dacl {
            Some(acl) => acl,
            None => self.inherit_from(parent).expect("parent exists"),
        };
        let owner = owner.unwrap_or_else(|| self.user.clone());
        self.nodes
            .borrow_mut()
            .insert(path.to_path_buf(), Node::new(Kind::Dir, &owner, acl));
        Ok(())
    }

    fn open_no_follow(&self, path: &Path) -> io::Result<PathBuf> {
        self.log.line(format!("open_no_follow({})", path.display()));
        if self.nodes.borrow().contains_key(path) {
            Ok(path.to_path_buf())
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    }

    fn kind(&self, object: &PathBuf) -> io::Result<ObjectKind> {
        Ok(match self.nodes.borrow()[object].kind {
            Kind::Dir => ObjectKind::Directory,
            Kind::Link => ObjectKind::Link,
            Kind::File => ObjectKind::Other,
        })
    }

    fn security(&self, object: &PathBuf) -> io::Result<SecurityFacts> {
        let nodes = self.nodes.borrow();
        let node = &nodes[object];
        Ok(SecurityFacts {
            owner_sid: node.owner.clone(),
            dacl_protected: node.acl.protected,
            aces: node.acl.aces.clone(),
        })
    }

    fn set_dacl(&self, object: &PathBuf, dacl_sddl: &str) -> io::Result<()> {
        self.log.line(format!("set_dacl({}, {dacl_sddl})", object.display()));
        self.dacl_writes.borrow_mut().push(object.clone());
        let mut nodes = self.nodes.borrow_mut();
        let node = nodes.get_mut(object).expect("open object exists");
        if !node.dacl_writable {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Access is denied. (os error 5)",
            ));
        }
        if node.dacl_writes_ignored {
            return Ok(());
        }
        let (owner, dacl) = parse_sddl(dacl_sddl)?;
        assert!(
            owner.is_none(),
            "set_dacl must not change the owner: {dacl_sddl}"
        );
        let acl = dacl.expect("set_dacl is given a DACL");
        node.history.push(acl.clone());
        node.acl = acl;
        Ok(())
    }
}

// ── A small SDDL reader: the subset the policy writes and the tests use ──

fn sid_of(token: &str) -> io::Result<String> {
    Ok(match token {
        "SY" => SYSTEM_SID.to_string(),
        "BA" => ADMINISTRATORS_SID.to_string(),
        "AU" => AUTHENTICATED_USERS.to_string(),
        "BU" => "S-1-5-32-545".to_string(),
        "WD" => "S-1-1-0".to_string(),
        sid if is_sid(sid) => sid.to_string(),
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown trustee {other:?}"),
            ));
        }
    })
}

fn parse_ace(body: &str) -> io::Result<AceFacts> {
    let fields: Vec<&str> = body.split(';').collect();
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, format!("bad ACE {body:?}"));
    let [kind, flags, rights, _, _, trustee] = fields[..] else {
        return Err(bad());
    };
    let ace_type = match kind {
        "A" => ACCESS_ALLOWED,
        "D" => 1,
        _ => return Err(bad()),
    };
    let mut flag_bits = 0u8;
    for pair in flags.as_bytes().chunks(2) {
        flag_bits |= match pair {
            b"OI" => 0x01,
            b"CI" => 0x02,
            b"NP" => 0x04,
            b"IO" => 0x08,
            b"ID" => INHERITED_ACE,
            _ => return Err(bad()),
        };
    }
    let mask = match rights {
        "FA" => FILE_ALL_ACCESS,
        hex => u32::from_str_radix(hex.trim_start_matches("0x"), 16).map_err(|_| bad())?,
    };
    Ok(AceFacts {
        ace_type,
        flags: flag_bits,
        mask,
        sid: sid_of(trustee)?,
    })
}

/// `D:<flags>(<ace>)…` → the DACL.
fn parse_dacl(sddl: &str) -> io::Result<Acl> {
    let rest = sddl
        .strip_prefix("D:")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no D:"))?;
    let flags_end = rest.find('(').unwrap_or(rest.len());
    let (flags, mut aces_text) = rest.split_at(flags_end);
    let mut aces = Vec::new();
    while let Some(body) = aces_text.strip_prefix('(') {
        let end = body
            .find(')')
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unclosed ACE"))?;
        aces.push(parse_ace(&body[..end])?);
        aces_text = &body[end + 1..];
    }
    if !aces_text.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "trailing SDDL"));
    }
    Ok(Acl {
        protected: flags.contains('P'),
        aces: Some(aces),
    })
}

/// `[O:<sid>][D:…]` → the owner and the DACL, each when present.
fn parse_sddl(sddl: &str) -> io::Result<(Option<String>, Option<Acl>)> {
    let (owner_part, dacl_part) = match sddl.find("D:") {
        Some(at) => (&sddl[..at], Some(&sddl[at..])),
        None => (sddl, None),
    };
    let owner = match owner_part.strip_prefix("O:") {
        Some(sid) => Some(sid_of(sid)?),
        None if owner_part.is_empty() => None,
        None => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported SDDL {sddl:?}"),
            ));
        }
    };
    Ok((owner, dacl_part.map(parse_dacl).transpose()?))
}

// ── Assertions written out, not borrowed from the code under test ──

/// `acl` is the private DACL for `USER`: protected, and exactly one
/// `FullControl`, `OICI`, not-inherited allow entry for each of the user,
/// `SYSTEM` and Administrators.
fn assert_private(acl: &Acl, what: &str) {
    assert!(acl.protected, "{what}: the DACL must be protected: {acl:?}");
    let aces = acl.aces.as_ref().unwrap_or_else(|| panic!("{what}: NULL DACL"));
    let mut trustees: Vec<&str> = aces.iter().map(|ace| ace.sid.as_str()).collect();
    trustees.sort_unstable();
    let mut expected = vec![USER, SYSTEM_SID, ADMINISTRATORS_SID];
    expected.sort_unstable();
    assert_eq!(trustees, expected, "{what}: trustees: {acl:?}");
    for ace in aces {
        assert_eq!(ace.ace_type, 0, "{what}: an allow entry: {ace:?}");
        assert_eq!(ace.flags, 0x03, "{what}: OICI, not inherited: {ace:?}");
        assert_eq!(ace.mask, 0x001F_01FF, "{what}: FullControl: {ace:?}");
    }
}

fn grants(acl: &Acl, sid: &str) -> bool {
    acl.aces
        .as_ref()
        .is_some_and(|aces| aces.iter().any(|ace| ace.ace_type == 0 && ace.sid == sid))
}

// ── The decision ──

#[test]
fn a_missing_base_and_its_interpose_sessions_are_born_private_without_a_window_of_the_volume_acl() {
    let fake = FakeWindows::with_volume();
    // The hazard is real in the model: a plain directory below the volume
    // root grants Authenticated Users Modify.
    fake.mkdir_plain("/vol/plain", USER);
    let plain = fake.node("/vol/plain").acl;
    assert!(
        plain.aces.as_ref().unwrap().iter().any(|ace| ace.sid == AUTHENTICATED_USERS
            && ace.mask == MODIFY
            && ace.flags & INHERITED_ACE != 0),
        "precondition: a plain directory inherits Modify for Authenticated Users: {plain:?}"
    );

    let (outcome, _held) = ensure_private_dir_with(&fake, Path::new(BASE)).expect("base");
    assert_eq!(outcome, PrivateDirOutcome::Created);

    let sessions = format!(
        "{BASE}/{}",
        crate::session_backstore::INTERPOSE_SESSIONS_DIR
    );
    let (outcome, _held) =
        ensure_private_dir_with(&fake, Path::new(&sessions)).expect("interpose-sessions");
    assert_eq!(outcome, PrivateDirOutcome::Created);

    for path in ["/vol/AgentHarbor", BASE, sessions.as_str()] {
        let node = fake.node(path);
        assert_eq!(node.owner, USER, "{path}: owned by the user");
        assert_eq!(
            node.history.len(),
            1,
            "{path} carried a DACL before the private one (a window of the inherited ACL): {:?}",
            node.history
        );
        assert_private(&node.history[0], path);
        assert!(
            !grants(&node.history[0], AUTHENTICATED_USERS),
            "{path}: {:?}",
            node.history
        );
    }
    assert!(
        fake.dacl_writes.borrow().is_empty(),
        "nothing needed tightening: {:?}",
        fake.dacl_writes.borrow()
    );
}

#[test]
fn an_existing_base_that_inherited_modify_for_authenticated_users_is_tightened() {
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    fake.mkdir_plain(BASE, USER);
    let before = fake.node(BASE).acl;
    assert!(
        grants(&before, AUTHENTICATED_USERS) && !before.protected,
        "precondition: the base is as a plain create_dir_all left it: {before:?}"
    );

    let (outcome, _held) = ensure_private_dir_with(&fake, Path::new(BASE)).expect("tightened");
    assert_eq!(outcome, PrivateDirOutcome::Tightened);
    let after = fake.node(BASE);
    assert_private(&after.acl, BASE);
    assert!(!grants(&after.acl, AUTHENTICATED_USERS), "{:?}", after.acl);
    assert_eq!(after.owner, USER, "tightening keeps the owner");
    assert_eq!(*fake.dacl_writes.borrow(), vec![PathBuf::from(BASE)]);

    // Idempotent: a private directory is left as it is.
    let (outcome, _held) = ensure_private_dir_with(&fake, Path::new(BASE)).expect("again");
    assert_eq!(outcome, PrivateDirOutcome::AlreadyPrivate);
    assert_eq!(fake.dacl_writes.borrow().len(), 1, "no second write");
}

#[test]
fn an_existing_wide_directory_owned_by_administrators_is_tightened() {
    // An elevated process's default owner is the Administrators group, so
    // a base an elevated `ah` created with `create_dir_all` is owned by it.
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", ADMINISTRATORS_SID);
    fake.mkdir_plain(BASE, ADMINISTRATORS_SID);

    let (outcome, _held) = ensure_private_dir_with(&fake, Path::new(BASE)).expect("tightened");
    assert_eq!(outcome, PrivateDirOutcome::Tightened);
    let after = fake.node(BASE);
    assert_private(&after.acl, BASE);
    assert_eq!(after.owner, ADMINISTRATORS_SID);
}

#[test]
fn a_null_dacl_owned_by_the_user_is_tightened() {
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    fake.put(
        BASE,
        Node::new(
            Kind::Dir,
            USER,
            Acl {
                protected: false,
                aces: None,
            },
        ),
    );
    let (outcome, _held) = ensure_private_dir_with(&fake, Path::new(BASE)).expect("tightened");
    assert_eq!(outcome, PrivateDirOutcome::Tightened);
    assert_private(&fake.node(BASE).acl, BASE);
}

#[test]
fn a_directory_owned_by_another_account_is_refused_and_left_alone() {
    // The attack: another local user creates the base first, so that what
    // the victim puts in it stays under their control.
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", OTHER_USER);
    fake.mkdir_plain(BASE, OTHER_USER);
    let before = fake.node(BASE);

    let err = ensure_private_dir_with(&fake, Path::new(BASE)).expect_err("refused");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
    let message = err.to_string();
    assert!(message.contains(BASE), "names the path: {message}");
    assert!(message.contains(OTHER_USER), "names the owner: {message}");

    assert!(fake.dacl_writes.borrow().is_empty(), "nothing was written");
    let after = fake.node(BASE);
    assert_eq!(after.acl, before.acl);
    assert_eq!(after.owner, OTHER_USER);
}

#[test]
fn a_foreign_owner_is_refused_even_when_the_dacl_looks_private() {
    // An owner can rewrite the DACL whenever it likes, so the DACL of a
    // directory someone else owns proves nothing.
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    let private = parse_dacl(&private_dacl_sddl(USER).unwrap()).unwrap();
    fake.put(BASE, Node::new(Kind::Dir, OTHER_USER, private));

    let err = ensure_private_dir_with(&fake, Path::new(BASE)).expect_err("refused");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
    assert!(fake.dacl_writes.borrow().is_empty());
}

#[test]
fn only_the_user_and_administrators_are_trusted_owners() {
    // The rule is "owned by the user or Administrators"; any other owner,
    // `SYSTEM` included, is refused rather than tightened.
    for owner in [SYSTEM_SID, AUTHENTICATED_USERS, "S-1-1-0", "S-1-5-32-545"] {
        let fake = FakeWindows::with_volume();
        fake.mkdir_plain("/vol/AgentHarbor", USER);
        fake.mkdir_plain(BASE, owner);
        let err = ensure_private_dir_with(&fake, Path::new(BASE)).expect_err(owner);
        assert_eq!(
            err.kind(),
            io::ErrorKind::PermissionDenied,
            "{owner}: {err}"
        );
        assert!(fake.dacl_writes.borrow().is_empty(), "{owner}");
    }
}

#[test]
fn a_directory_on_a_volume_without_access_control_is_refused_saying_so() {
    // On FAT and exFAT, Windows reports every file as owned by Everyone,
    // and a descriptor passed at creation is dropped: even a directory just
    // created is refused, and "make the current user its owner" cannot help.
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    fake.mkdir_plain(BASE, "S-1-1-0");

    let err = ensure_private_dir_with(&fake, Path::new(BASE)).expect_err("refused");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
    let message = err.to_string();
    assert!(message.contains(BASE), "{message}");
    assert!(message.contains("S-1-1-0"), "{message}");
    assert!(
        message.contains("FAT or exFAT") && message.contains("NTFS or ReFS"),
        "{message}"
    );
    assert!(
        fake.dacl_writes.borrow().is_empty(),
        "{:?}",
        fake.dacl_writes.borrow()
    );
}

#[test]
fn a_link_in_place_of_the_directory_is_refused() {
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    let inherited = fake.inherit_from(Path::new("/vol/AgentHarbor")).unwrap();
    fake.put(BASE, Node::new(Kind::Link, USER, inherited));

    let err = ensure_private_dir_with(&fake, Path::new(BASE)).expect_err("refused");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
    assert!(err.to_string().contains(BASE), "{err}");
    assert!(
        fake.dacl_writes.borrow().is_empty(),
        "a link's target is never restricted"
    );
}

#[test]
fn a_file_in_place_of_the_directory_is_refused() {
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    let inherited = fake.inherit_from(Path::new("/vol/AgentHarbor")).unwrap();
    fake.put(BASE, Node::new(Kind::File, USER, inherited));

    let err = ensure_private_dir_with(&fake, Path::new(BASE)).expect_err("refused");
    assert_eq!(err.kind(), io::ErrorKind::NotADirectory, "{err}");
    assert!(fake.dacl_writes.borrow().is_empty());
}

#[test]
fn a_dacl_that_cannot_be_written_is_an_error_naming_the_path() {
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    fake.mkdir_plain(BASE, ADMINISTRATORS_SID);
    fake.update(BASE, |node| node.dacl_writable = false);

    let err = ensure_private_dir_with(&fake, Path::new(BASE)).expect_err("not writable");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
    assert!(err.to_string().contains(BASE), "{err}");
}

#[test]
fn a_tightening_that_does_not_take_effect_is_an_error_not_a_success() {
    // The DACL is read back after it is replaced; a write the platform
    // reported but did not apply must not be mistaken for a private base.
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    fake.mkdir_plain(BASE, USER);
    fake.update(BASE, |node| node.dacl_writes_ignored = true);

    let err = ensure_private_dir_with(&fake, Path::new(BASE)).expect_err("not applied");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
    assert!(err.to_string().contains("did not take effect"), "{err}");
}

#[test]
fn a_filesystem_root_is_never_restricted() {
    let fake = FakeWindows::with_volume();
    let err = ensure_private_dir_with(&fake, Path::new("/")).expect_err("a root");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
    assert!(fake.dacl_writes.borrow().is_empty());
}

// ── The private ACL itself ──

#[test]
fn the_sddl_names_the_three_principals_as_the_updaters_private_directory_does() {
    let _log = TestLog::start();
    // `ah-windows-updater`'s `acl::private_dir_sddl`, for the same SID.
    assert_eq!(
        private_dir_sddl("S-1-5-21-1-2-3-1001").unwrap(),
        "O:S-1-5-21-1-2-3-1001D:P(A;OICI;FA;;;S-1-5-21-1-2-3-1001)(A;OICI;FA;;;S-1-5-18)(A;OICI;FA;;;S-1-5-32-544)"
    );
    assert_eq!(
        private_dacl_sddl("S-1-5-21-1-2-3-1001").unwrap(),
        "D:P(A;OICI;FA;;;S-1-5-21-1-2-3-1001)(A;OICI;FA;;;S-1-5-18)(A;OICI;FA;;;S-1-5-32-544)"
    );
}

#[test]
fn a_process_running_as_system_gets_one_entry_for_system() {
    let _log = TestLog::start();
    // A service-hosted Agent Harbor runs as LocalSystem: the user is SYSTEM.
    assert_eq!(
        private_dir_sddl(SYSTEM_SID).unwrap(),
        "O:S-1-5-18D:P(A;OICI;FA;;;S-1-5-18)(A;OICI;FA;;;S-1-5-32-544)"
    );
    let entry = |sid: &str| AceFacts {
        ace_type: 0,
        flags: 0x03,
        mask: 0x001F_01FF,
        sid: sid.to_string(),
    };
    assert_eq!(
        check_private_dacl(
            SYSTEM_SID,
            true,
            Some(&[entry(SYSTEM_SID), entry(ADMINISTRATORS_SID)])
        ),
        Ok(())
    );
    // Two entries for SYSTEM are still not the private DACL.
    assert!(
        check_private_dacl(
            SYSTEM_SID,
            true,
            Some(&[
                entry(SYSTEM_SID),
                entry(SYSTEM_SID),
                entry(ADMINISTRATORS_SID)
            ])
        )
        .is_err()
    );
}

#[test]
fn a_service_running_as_system_creates_a_private_base_and_then_reuses_it() {
    // Before, its private DACL named SYSTEM twice. That is a DACL the check
    // calls wider than private, so the base it had just created was
    // "tightened" to the same DACL and refused as unchanged, every time.
    let fake = FakeWindows::with_volume_as(SYSTEM_SID);

    let (outcome, _held) = ensure_private_dir_with(&fake, Path::new(BASE)).expect("create");
    assert_eq!(outcome, PrivateDirOutcome::Created);
    let (outcome, _held) = ensure_private_dir_with(&fake, Path::new(BASE)).expect("reuse");
    assert_eq!(outcome, PrivateDirOutcome::AlreadyPrivate);

    let node = fake.node(BASE);
    assert_eq!(node.owner, SYSTEM_SID);
    assert!(
        node.acl.protected,
        "the DACL must be protected: {:?}",
        node.acl
    );
    let aces = node.acl.aces.as_ref().expect("a DACL, not a NULL one");
    let mut trustees: Vec<&str> = aces.iter().map(|ace| ace.sid.as_str()).collect();
    trustees.sort_unstable();
    assert_eq!(trustees, vec!["S-1-5-18", "S-1-5-32-544"], "{aces:?}");
    for ace in aces {
        assert_eq!(
            (ace.ace_type, ace.flags, ace.mask),
            (0, 0x03, 0x001F_01FF),
            "{ace:?}"
        );
    }
    assert!(!grants(&node.acl, AUTHENTICATED_USERS), "{:?}", node.acl);
    assert!(
        fake.dacl_writes.borrow().is_empty(),
        "nothing needed tightening: {:?}",
        fake.dacl_writes.borrow()
    );
}

#[test]
fn a_sid_cannot_smuggle_entries_into_the_sddl() {
    let _log = TestLog::start();
    for bad in ["", "S-1-", "S-1-5-21-1)(A;;FA;;;WD", "BA", "s-1-5-18"] {
        assert!(private_dir_sddl(bad).is_err(), "{bad:?}");
        assert!(private_dacl_sddl(bad).is_err(), "{bad:?}");
    }
}

fn ace(sid: &str) -> AceFacts {
    AceFacts {
        ace_type: ACCESS_ALLOWED,
        flags: INHERIT_TO_CHILDREN,
        mask: FILE_ALL_ACCESS,
        sid: sid.to_string(),
    }
}

#[test]
fn the_private_dacl_passes_in_any_order() {
    let _log = TestLog::start();
    let aces = [ace(SYSTEM_SID), ace(USER), ace(ADMINISTRATORS_SID)];
    assert_eq!(check_private_dacl(USER, true, Some(&aces)), Ok(()));
    // Running as SYSTEM: two entries, since the user is SYSTEM.
    let aces = [ace(SYSTEM_SID), ace(ADMINISTRATORS_SID)];
    assert_eq!(check_private_dacl(SYSTEM_SID, true, Some(&aces)), Ok(()));
}

#[test]
fn every_deviation_from_the_private_dacl_is_wider() {
    let _log = TestLog::start();
    let good = vec![ace(USER), ace(SYSTEM_SID), ace(ADMINISTRATORS_SID)];
    assert!(
        check_private_dacl(USER, false, Some(&good)).is_err(),
        "unprotected"
    );
    assert!(check_private_dacl(USER, true, None).is_err(), "NULL DACL");
    assert!(
        check_private_dacl(USER, true, Some(&good[..2])).is_err(),
        "missing entry"
    );
    let mut extra = good.clone();
    extra.push(AceFacts {
        mask: MODIFY,
        ..ace(AUTHENTICATED_USERS)
    });
    assert!(
        check_private_dacl(USER, true, Some(&extra)).is_err(),
        "Authenticated Users"
    );
    let mut duplicate = good.clone();
    duplicate.push(ace(USER));
    assert!(
        check_private_dacl(USER, true, Some(&duplicate)).is_err(),
        "duplicate"
    );
    for change in 0..5 {
        let mut bad = good.clone();
        match change {
            0 => bad[0].ace_type = 1,
            1 => bad[0].flags = INHERIT_TO_CHILDREN | INHERITED_ACE,
            2 => bad[0].mask = 0x0012_0089,
            3 => bad[0].flags = 0,
            _ => bad[0].flags = INHERIT_TO_CHILDREN | 0x08,
        }
        assert!(
            check_private_dacl(USER, true, Some(&bad)).is_err(),
            "change {change}"
        );
    }
}

#[test]
fn the_owner_decides_between_tightening_and_refusing() {
    let _log = TestLog::start();
    let wide = SecurityFacts {
        owner_sid: USER.to_string(),
        dacl_protected: false,
        aces: Some(vec![ace(USER), ace(AUTHENTICATED_USERS)]),
    };
    assert!(matches!(judge(&wide, USER), Judgement::Tighten(_)));
    let by_admins = SecurityFacts {
        owner_sid: ADMINISTRATORS_SID.to_string(),
        ..wide.clone()
    };
    assert!(matches!(judge(&by_admins, USER), Judgement::Tighten(_)));
    let foreign = SecurityFacts {
        owner_sid: OTHER_USER.to_string(),
        ..wide
    };
    assert_eq!(judge(&foreign, USER), Judgement::ForeignOwner);
}

// ── Persistent store roots: refused, never tightened (#639 follow-up) ──

/// A workspace's persistent store root, `<base>\<leaf>-<hash>`: the
/// directory the WinFsp host's `--backstore persistent` reopens on every
/// start (`config::default_backstore_root`).
const ROOT: &str = "/vol/AgentHarbor/agentharborfs-backstores/proj-0123456789abcdef";

/// The old code created the base, and the store root below it, with
/// `create_dir_all`: both inherited `Authenticated Users: Modify` from the
/// volume root. Tightening the base rewrites the base's own DACL only, so
/// the root keeps the entry, and another account may already have replaced
/// the blobs inside it. Tightening the root now would protect those, so it
/// is refused, and left as it is.
#[test]
fn a_store_root_created_before_its_base_was_made_private_is_refused_not_tightened() {
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    fake.mkdir_plain(BASE, USER);
    fake.mkdir_plain(ROOT, USER);

    let (outcome, _) =
        ensure_private_dir_with(&fake, Path::new(BASE)).expect("the base is tightened");
    assert_eq!(outcome, PrivateDirOutcome::Tightened);
    assert!(
        grants(&fake.node(ROOT).acl, AUTHENTICATED_USERS),
        "the premise: tightening the base leaves the root's inherited entry in place"
    );

    let err = ensure_trusted_dir_with(&fake, Path::new(ROOT))
        .expect_err("a store root other accounts could write to must be refused");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
    let message = err.to_string();
    for needle in [ROOT, AUTHENTICATED_USERS, "delete it"] {
        assert!(
            message.contains(needle),
            "{needle:?} missing from: {message}"
        );
    }
    assert_eq!(
        fake.node(ROOT).history.len(),
        1,
        "the root must be left as it was"
    );
    assert_eq!(*fake.dacl_writes.borrow(), vec![PathBuf::from(BASE)]);
}

/// A store root created after the base was made private inherits the
/// private entries — unprotected, and marked inherited — and nobody else
/// can have written to it: it is used as it is, whether the user or an
/// elevated process (Administrators) created it.
#[test]
fn a_store_root_created_inside_the_private_base_is_used_as_it_is() {
    let fake = FakeWindows::with_volume();
    ensure_private_dir_with(&fake, Path::new(BASE)).expect("the base is created");
    let elevated_root = format!("{ROOT}-elevated");
    fake.mkdir_plain(ROOT, USER);
    fake.mkdir_plain(&elevated_root, ADMINISTRATORS_SID);
    for root in [ROOT, elevated_root.as_str()] {
        let acl = fake.node(root).acl;
        assert!(
            !acl.protected,
            "the premise: an inherited, unprotected DACL: {acl:?}"
        );
        let (outcome, _) =
            ensure_trusted_dir_with(&fake, Path::new(root)).expect("an inherited private root");
        assert_eq!(outcome, PrivateDirOutcome::AlreadyPrivate, "{root}");
        assert_eq!(
            fake.node(root).history.len(),
            1,
            "{root} must not be rewritten"
        );
    }
    assert!(fake.dacl_writes.borrow().is_empty());
}

/// A missing store root is created private, together with any missing
/// parent, each by the call that creates it.
#[test]
fn a_missing_store_root_is_created_private_with_its_base() {
    let fake = FakeWindows::with_volume();
    let (outcome, _) =
        ensure_trusted_dir_with(&fake, Path::new(ROOT)).expect("a missing root is created");
    assert_eq!(outcome, PrivateDirOutcome::Created);
    for dir in ["/vol/AgentHarbor", BASE, ROOT] {
        let node = fake.node(dir);
        assert_private(&node.acl, dir);
        assert_eq!(node.history.len(), 1, "{dir} carried another DACL first");
        assert_eq!(node.owner, USER, "{dir}");
    }
}

/// Owned by another account, on a volume without access control, or a
/// link: refused like a wide DACL, and nothing is changed.
#[test]
fn a_store_root_another_account_owns_or_a_link_in_its_place_is_refused() {
    let fake = FakeWindows::with_volume();
    ensure_private_dir_with(&fake, Path::new(BASE)).expect("the base is created");

    // Inside the private base another account cannot create anything, but
    // one that predates it, or an administrator's chown, can leave a root
    // with a private-looking DACL and a foreign owner.
    fake.mkdir_plain(ROOT, OTHER_USER);
    let err = ensure_trusted_dir_with(&fake, Path::new(ROOT)).expect_err("foreign owner");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
    assert!(
        err.to_string().contains(OTHER_USER) && err.to_string().contains(ROOT),
        "{err}"
    );

    fake.update(ROOT, |node| node.owner = "S-1-1-0".to_string());
    let err = ensure_trusted_dir_with(&fake, Path::new(ROOT)).expect_err("owned by Everyone");
    assert!(err.to_string().contains("FAT"), "{err}");

    fake.update(ROOT, |node| {
        node.owner = USER.to_string();
        node.kind = Kind::Link;
    });
    let err = ensure_trusted_dir_with(&fake, Path::new(ROOT)).expect_err("a link");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
    assert!(err.to_string().contains("reparse point"), "{err}");

    assert!(fake.dacl_writes.borrow().is_empty());
    assert_eq!(fake.node(ROOT).history.len(), 1);
}

/// What "nobody else can have written to it" accepts and refuses, entry by
/// entry.
#[test]
fn only_allow_entries_for_the_private_principals_make_a_directory_trusted() {
    let _log = TestLog::start();
    let check = |sddl: &str| {
        let acl = parse_dacl(sddl).expect("test SDDL");
        check_grants_only_private_principals(USER, acl.aces.as_deref())
    };
    let trusted = [
        // The private DACL itself.
        format!("D:P(A;OICI;FA;;;{USER})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"),
        // Inherited from a private parent: unprotected, marked inherited.
        format!("D:(A;OICIID;FA;;;{USER})(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)"),
        // Less than full control, or fewer principals.
        format!("D:(A;;0x1200a9;;;{USER})"),
        // A deny entry only takes access away.
        format!("D:(D;OICI;FA;;;AU)(A;OICI;FA;;;{USER})"),
        // An empty DACL grants nobody anything.
        "D:".to_string(),
    ];
    for sddl in &trusted {
        assert_eq!(check(sddl), Ok(()), "{sddl}");
    }
    let untrusted = [
        (
            "D:(A;OICIID;0x1301bf;;;AU)".to_string(),
            AUTHENTICATED_USERS,
        ),
        // Inherit-only: lets Authenticated Users into whatever is created
        // inside, which is where a store's blobs are.
        (
            format!("D:(A;OICI;FA;;;{USER})(A;OICIIO;0x1301bf;;;AU)"),
            AUTHENTICATED_USERS,
        ),
        (format!("D:(A;;FA;;;{OTHER_USER})"), OTHER_USER),
        ("D:(A;;0x1;;;WD)".to_string(), "S-1-1-0"),
    ];
    for (sddl, who) in &untrusted {
        let why = check(sddl).expect_err(sddl);
        assert!(why.contains(who), "{sddl}: {why}");
    }
    let null = check_grants_only_private_principals(USER, None).expect_err("NULL DACL");
    assert!(null.contains("NULL"), "{null}");
    // An entry type whose trustee is not read (an object or callback
    // entry) could let anyone in.
    let unread = [AceFacts {
        ace_type: 5,
        flags: 0,
        mask: FILE_ALL_ACCESS,
        sid: String::new(),
    }];
    assert!(check_grants_only_private_principals(USER, Some(&unread)).is_err());
}

/// Which store roots a core checks before opening them
/// (`config::ensure_backstore_root_trusted`): one directly in its
/// workspace's backstore base, the persistent store among them. A root
/// elsewhere is the operator's explicit choice, and a session backstore in
/// `interpose-sessions` is created fresh by its session.
#[test]
fn only_a_store_root_directly_in_the_workspace_base_is_checked() {
    use crate::config::{BackstoreMode, FsConfig, managed_backstore_root};
    let _log = TestLog::start();
    let base_of = |workspace: &Path| {
        assert_eq!(
            workspace,
            Path::new("/vol/ws"),
            "the base of the core's own workspace"
        );
        PathBuf::from(BASE)
    };
    let mut config = FsConfig::default();
    config.overlay.lower_root = Some(PathBuf::from("/vol/ws"));

    config.backstore = BackstoreMode::Persistent { root: ROOT.into() };
    assert_eq!(
        managed_backstore_root(&config, base_of),
        Some(Path::new(ROOT))
    );
    config.backstore = BackstoreMode::HostFs {
        root: ROOT.into(),
        prefer_native_snapshots: true,
    };
    assert_eq!(
        managed_backstore_root(&config, base_of),
        Some(Path::new(ROOT))
    );

    for elsewhere in [
        "/elsewhere/store",
        BASE,
        "/vol/AgentHarbor/agentharborfs-backstores/interpose-sessions/proj-1.session-2",
    ] {
        config.backstore = BackstoreMode::Persistent {
            root: elsewhere.into(),
        };
        assert_eq!(
            managed_backstore_root(&config, base_of),
            None,
            "{elsewhere}"
        );
    }

    config.backstore = BackstoreMode::InMemory;
    assert_eq!(managed_backstore_root(&config, base_of), None);

    config.backstore = BackstoreMode::Persistent { root: ROOT.into() };
    config.overlay.lower_root = None;
    assert_eq!(
        managed_backstore_root(&config, |_| PathBuf::from(BASE)),
        None,
        "no workspace, no workspace base"
    );
}

// ── Placement: `<volume>\AgentHarbor` and the base (#639 follow-up) ──

/// `compute_backstore_placement`'s per-volume step, against the model.
fn place(
    fake: &FakeWindows,
    workspace: &str,
) -> Result<PathBuf, crate::config::BackstorePlacementReason> {
    crate::config::prepare_per_volume_base(Path::new(workspace), Path::new(VOLUME), |dir| {
        ensure_private_dir_with(fake, dir).map(|(outcome, _)| outcome)
    })
}

/// Any account may create `<volume>\AgentHarbor` in a default volume root.
/// One that another account created is refused before anything is created
/// inside it: its owner could replace the base at will. The placement then
/// falls back to the per-user directory.
#[test]
fn an_agentharbor_directory_another_account_created_keeps_the_base_off_the_volume() {
    use crate::config::BackstorePlacementReason::WorkspaceVolumeUnusable;
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", OTHER_USER);
    assert_eq!(place(&fake, "/vol/ws"), Err(WorkspaceVolumeUnusable));
    assert!(
        !fake.nodes.borrow().contains_key(Path::new(BASE)),
        "no base may be created in a directory another account owns"
    );
    assert_eq!(fake.node("/vol/AgentHarbor").history.len(), 1, "left alone");

    // Nor one whose `<volume>\AgentHarbor` is a junction.
    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    fake.update("/vol/AgentHarbor", |node| node.kind = Kind::Link);
    assert_eq!(place(&fake, "/vol/ws"), Err(WorkspaceVolumeUnusable));
    assert!(!fake.nodes.borrow().contains_key(Path::new(BASE)));
}

/// The placement wiring: a missing tree is created private; a wide one the
/// user owns — `<volume>\AgentHarbor` and the base, as the old code left
/// them — is tightened, the parent first; a base another account owns is
/// refused; and a workspace at or above `<volume>\AgentHarbor` never gets
/// a base inside it.
#[test]
fn placement_makes_the_agentharbor_directory_and_the_base_private_or_falls_back() {
    use crate::config::BackstorePlacementReason::WorkspaceVolumeUnusable;
    let fake = FakeWindows::with_volume();
    assert_eq!(place(&fake, "/vol/ws"), Ok(PathBuf::from(BASE)));
    for dir in ["/vol/AgentHarbor", BASE] {
        assert_private(&fake.node(dir).acl, dir);
        assert_eq!(fake.node(dir).history.len(), 1, "{dir}");
    }

    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    fake.mkdir_plain(BASE, USER);
    assert_eq!(place(&fake, "/vol/ws"), Ok(PathBuf::from(BASE)));
    for dir in ["/vol/AgentHarbor", BASE] {
        assert_private(&fake.node(dir).acl, dir);
    }
    assert_eq!(
        *fake.dacl_writes.borrow(),
        vec![PathBuf::from("/vol/AgentHarbor"), PathBuf::from(BASE)]
    );

    let fake = FakeWindows::with_volume();
    fake.mkdir_plain("/vol/AgentHarbor", USER);
    fake.mkdir_plain(BASE, OTHER_USER);
    assert_eq!(place(&fake, "/vol/ws"), Err(WorkspaceVolumeUnusable));
    assert_eq!(
        fake.node(BASE).history.len(),
        1,
        "a foreign base is left alone"
    );

    let fake = FakeWindows::with_volume();
    for workspace in ["/vol", "/vol/AgentHarbor"] {
        assert_eq!(
            place(&fake, workspace),
            Err(WorkspaceVolumeUnusable),
            "{workspace}"
        );
    }
    assert!(!fake.nodes.borrow().contains_key(Path::new("/vol/AgentHarbor")));
}
