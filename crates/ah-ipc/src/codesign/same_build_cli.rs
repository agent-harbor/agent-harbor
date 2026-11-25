// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **same-build CLI record**: the one other executable an unsigned or
//! ad-hoc-signed daemon accepts as "signed like the daemon"
//! (`specs/Sensitive-Data-Sources.md`, § "Daemon authentication as
//! implemented (SDS5)", and `specs/Packaging.md`, § "Nix-Built macOS App").
//!
//! The Nix-built `Agent Harbor.app` and the flake's standalone `ah` package are
//! built from the same revision but are different executables, and neither
//! has a team identity to compare. The app derivation therefore writes, at
//! build time, the identity of that revision's standalone CLI into the bundle,
//! beside the bundled `ah`:
//!
//! ```text
//! # comment lines and blank lines are ignored
//! format=1
//! executable=/nix/store/<hash>-agent-harbor-cli-<version>/bin/.ah-wrapped
//! cdhash=<40 lower-case hex digits>
//! ```
//!
//! `executable` is the CLI's real executable (the file the `bin/ah` wrapper
//! `exec`s), `cdhash` the hash of its code directory, the identity macOS
//! records for running code (`kSecCodeInfoUnique`). The writer is
//! `scripts/assemble-macos-app.py` (`--same-build-cli`). A peer is admitted
//! only when **both** match: its canonical executable path is exactly the
//! recorded one (not a prefix, not a look-alike reached through a symlink),
//! and its running code has exactly the recorded cdhash, so a rebuilt or
//! modified file at that path is refused too. Nothing is trusted because of
//! where it lives: any local user can add new paths to the Nix store, so
//! "anything under `/nix/store`" would admit arbitrary code.
//!
//! This module is platform-independent so the rule is unit-tested everywhere;
//! only macOS consults it (`super::macos::attest`).

use crate::CodeSignatureAttestation;
use std::path::{Component, Path, PathBuf};

/// The record's file name, in the directory of the daemon's own executable
/// (`Agent Harbor.app/Contents/Resources/cli/`).
pub const RECORD_FILE_NAME: &str = "same-build-cli";

/// The only record format this build reads.
const RECORD_FORMAT: &str = "1";

/// Length of a code-directory hash (`CS_CDHASH_LEN` in xnu's
/// `osfmk/kern/cs_blobs.h`): every hash type is truncated to 20 bytes.
pub const CDHASH_LEN: usize = 20;

/// Upper bound on the record's size. A valid record is a few hundred bytes;
/// the bound keeps a hostile file from being read whole.
#[cfg(unix)]
const MAX_RECORD_BYTES: u64 = 4096;

/// The identity of the CLI built from the same revision as this daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SameBuildCli {
    executable: PathBuf,
    cdhash: [u8; CDHASH_LEN],
}

impl SameBuildCli {
    /// Parse a record (format above). Strict: every key exactly once, no
    /// unknown key, an absolute and already-normalised executable path, and a
    /// lower-case hex cdhash of [`CDHASH_LEN`] bytes.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut format = None;
        let mut executable = None;
        let mut cdhash = None;
        for (index, line) in text.lines().enumerate() {
            let line_no = index + 1;
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) =
                line.split_once('=').ok_or_else(|| format!("line {line_no} is not key=value"))?;
            let slot = match key {
                "format" => &mut format,
                "executable" => &mut executable,
                "cdhash" => &mut cdhash,
                other => return Err(format!("line {line_no} has an unknown key {other:?}")),
            };
            if slot.replace(value).is_some() {
                return Err(format!("line {line_no} repeats the key {key:?}"));
            }
        }
        match format {
            Some(RECORD_FORMAT) => {}
            Some(other) => return Err(format!("unsupported record format {other:?}")),
            None => return Err("the record has no format".to_string()),
        }
        let executable = parse_executable(executable.ok_or("the record has no executable")?)?;
        let cdhash = parse_cdhash(cdhash.ok_or("the record has no cdhash")?)?;
        Ok(Self { executable, cdhash })
    }

    /// The recorded executable path.
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// The recorded code-directory hash.
    pub fn cdhash(&self) -> &[u8; CDHASH_LEN] {
        &self.cdhash
    }

    /// Read the record that sits beside `daemon_executable`, or `None` when
    /// there is none (every build except the Nix-built app).
    ///
    /// A record that exists but cannot be trusted is an error, never `None`,
    /// so a damaged install is reported instead of silently degrading: it
    /// must be a regular file (opened with `O_NOFOLLOW`, so not a symlink),
    /// writable by neither group nor others, and owned by root or by a user
    /// who could already replace the daemon ([`record_owner_is_trusted`]).
    #[cfg(unix)]
    pub fn load_beside(daemon_executable: &Path) -> Result<Option<Self>, String> {
        use std::io::Read as _;
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

        let directory = daemon_executable.parent().ok_or_else(|| {
            format!(
                "the daemon executable {} has no directory",
                daemon_executable.display()
            )
        })?;
        let path = directory.join(RECORD_FILE_NAME);
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{} cannot be opened: {error}", path.display())),
        };
        // fstat the opened file, so the checks apply to what is read.
        let metadata = file
            .metadata()
            .map_err(|error| format!("{} cannot be inspected: {error}", path.display()))?;
        if !metadata.file_type().is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        let daemon_owner = std::fs::metadata(daemon_executable)
            .map_err(|error| {
                format!(
                    "the daemon executable {} cannot be inspected: {error}",
                    daemon_executable.display()
                )
            })?
            .uid();
        // SAFETY: geteuid has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        if !record_owner_is_trusted(metadata.uid(), euid, daemon_owner) {
            return Err(format!(
                "{} is owned by uid {}, neither root nor the user that runs and owns the daemon",
                path.display(),
                metadata.uid()
            ));
        }
        if metadata.mode() & 0o022 != 0 {
            return Err(format!(
                "{} is writable by group or others (mode {:o})",
                path.display(),
                metadata.mode() & 0o7777
            ));
        }
        let mut text = String::new();
        file.take(MAX_RECORD_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(|error| format!("{} cannot be read: {error}", path.display()))?;
        if text.len() as u64 > MAX_RECORD_BYTES {
            return Err(format!(
                "{} is larger than {MAX_RECORD_BYTES} bytes",
                path.display()
            ));
        }
        Self::parse(&text)
            .map(Some)
            .map_err(|reason| format!("{} is malformed: {reason}", path.display()))
    }

    /// Whether the peer whose main executable is `peer_executable`, running
    /// code with code-directory hash `peer_cdhash`, is this recorded CLI.
    ///
    /// Both paths are canonicalised (symlinks resolved) and must then be
    /// equal as whole paths, and the hashes must be equal. Any failure to
    /// resolve a path refuses.
    pub fn admits(&self, peer_executable: &Path, peer_cdhash: &[u8]) -> Result<(), String> {
        let recorded = self.executable.canonicalize().map_err(|error| {
            format!(
                "the recorded same-build CLI {} cannot be resolved: {error}",
                self.executable.display()
            )
        })?;
        let peer = peer_executable.canonicalize().map_err(|error| {
            format!(
                "the peer's executable {} cannot be resolved: {error}",
                peer_executable.display()
            )
        })?;
        if peer != recorded {
            return Err(format!(
                "{} is not the recorded same-build CLI {}",
                peer.display(),
                self.executable.display()
            ));
        }
        if peer_cdhash != self.cdhash.as_slice() {
            return Err(format!(
                "{} runs code with cdhash {}, not the recorded {}",
                peer.display(),
                hex(peer_cdhash),
                hex(&self.cdhash)
            ));
        }
        Ok(())
    }
}

/// The decision an unsigned or ad-hoc-signed daemon (no team identifier)
/// makes about a validly signed peer: it is "signed like the daemon" when it
/// runs **the daemon's own code**, or when it is the recorded same-build CLI.
///
/// "The daemon's own code" is decided by the code-directory hash, not by
/// the executable's path. Both cdhashes come from the kernel's view of the
/// running code (`kSecCodeInfoUnique`, read after `SecCodeCheckValidity`
/// accepted each side), so the comparison does not depend on which file of
/// the build either process was started from, or how its path was spelled.
/// One build often lives at several paths: a Cargo target directory holds
/// `debug/ah` and a byte-identical `debug/deps/ah-<hash>` (two files once a
/// copied target directory breaks their hard link), and the path rule this
/// replaces refused the daemon's own build started from the other one
/// (`issues/2026-11-25-an-unsigned-daemon-refuses-its-own-build-run-from-another-path.org`).
/// It is no weaker than the path rule it replaces: a different build has a
/// different cdhash, a file rebuilt in place at the daemon's own path is now
/// refused too, and a byte-identical copy elsewhere runs exactly the code the
/// daemon runs, which its own user could start from the original anyway.
///
/// `own_executable` and `peer_executable` are used only to find the record
/// and to name the peer in a refusal. `own_cdhash` and `peer_cdhash` yield
/// the running cdhashes; an error from either is `Unknown`, never a match.
/// `load_record` finds the record for `own_executable`
/// ([`SameBuildCli::load_beside`] in production) and is called only when the
/// cdhashes differ. This is the single place the rule lives;
/// `super::macos::attest` supplies the inputs from the Security framework.
pub fn attest_unsigned_peer(
    own_executable: &Path,
    peer_executable: &Path,
    own_cdhash: impl FnOnce() -> Result<Vec<u8>, String>,
    load_record: impl FnOnce(&Path) -> Result<Option<SameBuildCli>, String>,
    peer_cdhash: impl FnOnce() -> Result<Vec<u8>, String>,
) -> CodeSignatureAttestation {
    let peer_cdhash = match peer_cdhash() {
        Ok(cdhash) => cdhash,
        Err(reason) => return CodeSignatureAttestation::Unknown(reason),
    };
    let own_cdhash = match own_cdhash() {
        Ok(cdhash) => cdhash,
        Err(reason) => return CodeSignatureAttestation::Unknown(reason),
    };
    // An empty hash identifies nothing; `cdhash` never returns one, but the
    // rule must not admit two unreadable identities as equal.
    if !own_cdhash.is_empty() && peer_cdhash == own_cdhash {
        return CodeSignatureAttestation::SameSigner;
    }
    let refusal = format!(
        "this unsigned build accepts only its own executable (code with cdhash {}), not {} (cdhash {})",
        hex(&own_cdhash),
        peer_executable.display(),
        hex(&peer_cdhash)
    );
    let record = match load_record(own_executable) {
        Ok(Some(record)) => record,
        Ok(None) => return CodeSignatureAttestation::Mismatch(refusal),
        Err(reason) => {
            return CodeSignatureAttestation::Mismatch(format!(
                "{refusal}; its same-build CLI record is unusable: {reason}"
            ));
        }
    };
    match record.admits(peer_executable, &peer_cdhash) {
        Ok(()) => CodeSignatureAttestation::SameSigner,
        Err(reason) => CodeSignatureAttestation::Mismatch(format!(
            "this unsigned build accepts only its own executable and its same-build CLI: {reason}"
        )),
    }
}

/// Whether a record owned by `record_owner` can be trusted by a daemon that
/// runs as `daemon_euid` from an executable owned by `daemon_owner`.
///
/// Root can change anything. Otherwise the owner must be the daemon's own
/// user *and* the owner of its executable: the owner of a file can always
/// rewrite it, so that user can already replace the daemon itself and gains
/// nothing from the record. A record owned by the daemon's user beside a
/// root-owned daemon (or by the executable's owner while the daemon runs as
/// someone else) would let that user widen trust it could not otherwise
/// widen, so it is refused.
#[cfg(unix)]
fn record_owner_is_trusted(record_owner: u32, daemon_euid: u32, daemon_owner: u32) -> bool {
    record_owner == 0 || (record_owner == daemon_euid && record_owner == daemon_owner)
}

fn parse_executable(text: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(text);
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return Err(format!("the executable {text:?} is not an absolute path"));
    }
    if !components.all(|component| matches!(component, Component::Normal(_))) {
        return Err(format!("the executable {text:?} has a . or .. component"));
    }
    // `components()` silently drops a doubled or trailing `/`; requiring the
    // text to survive the round trip keeps the recorded path exact.
    if path.components().collect::<PathBuf>().as_os_str() != path.as_os_str()
        || path.file_name().is_none()
    {
        return Err(format!(
            "the executable {text:?} is not a normalised file path"
        ));
    }
    Ok(path)
}

fn parse_cdhash(text: &str) -> Result<[u8; CDHASH_LEN], String> {
    let malformed = || format!("the cdhash {text:?} is not {CDHASH_LEN} bytes of lower-case hex");
    if text.len() != CDHASH_LEN * 2
        || !text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(malformed());
    }
    let mut cdhash = [0u8; CDHASH_LEN];
    for (index, byte) in cdhash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).map_err(|_| malformed())?;
    }
    Ok(cdhash)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Unit tests of the trust rule. They use real files in a temporary
/// directory (real symlinks, real canonicalisation) and pass the peer's
/// cdhash in directly: that value comes from the kernel through the Security
/// framework, which exists only on macOS and is exercised by
/// `super::macos` tests there. No other test double is involved.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            // Canonical root, so recorded paths below are normalised paths
            // even where the temporary directory sits behind a symlink.
            let root = dir.path().canonicalize().expect("canonical tempdir");
            Self { _dir: dir, root }
        }

        fn file(&self, rel: &str) -> PathBuf {
            let path = self.root.join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, b"binary").expect("write");
            path
        }

        fn record_for(&self, executable: &Path) -> SameBuildCli {
            SameBuildCli::parse(&format!(
                "format=1\nexecutable={}\ncdhash={HASH}\n",
                executable.display()
            ))
            .expect("parse")
        }
    }

    fn hash_bytes() -> Vec<u8> {
        parse_cdhash(HASH).expect("hash").to_vec()
    }

    #[test]
    fn a_record_parses_strictly() {
        let record = SameBuildCli::parse(&format!(
            "# written by assemble-macos-app.py\n\nformat=1\nexecutable=/nix/store/abc-agent-harbor-cli-0.6.15/bin/.ah-wrapped\ncdhash={HASH}\n"
        ))
        .expect("a well-formed record parses");
        assert_eq!(
            record.executable(),
            Path::new("/nix/store/abc-agent-harbor-cli-0.6.15/bin/.ah-wrapped")
        );
        assert_eq!(record.cdhash().as_slice(), hash_bytes().as_slice());

        let good_path = "/nix/store/abc/bin/.ah-wrapped";
        for (text, why) in [
            (
                format!("executable={good_path}\ncdhash={HASH}\n"),
                "no format",
            ),
            (
                format!("format=2\nexecutable={good_path}\ncdhash={HASH}\n"),
                "future format",
            ),
            (format!("format=1\ncdhash={HASH}\n"), "no executable"),
            (format!("format=1\nexecutable={good_path}\n"), "no cdhash"),
            (
                format!("format=1\nexecutable={good_path}\nexecutable=/x\ncdhash={HASH}\n"),
                "repeated key",
            ),
            (
                format!("format=1\nexecutable={good_path}\ncdhash={HASH}\nteam=X\n"),
                "unknown key",
            ),
            (
                format!("format=1\n{good_path}\ncdhash={HASH}\n"),
                "not key=value",
            ),
            (
                format!("format=1\nexecutable=bin/ah\ncdhash={HASH}\n"),
                "relative path",
            ),
            (
                format!("format=1\nexecutable=/nix/store/abc/../evil/ah\ncdhash={HASH}\n"),
                "..",
            ),
            (
                format!("format=1\nexecutable=/nix/store/./abc/ah\ncdhash={HASH}\n"),
                ".",
            ),
            (
                format!("format=1\nexecutable=/nix//store/abc/ah\ncdhash={HASH}\n"),
                "//",
            ),
            (
                format!("format=1\nexecutable=/nix/store/abc/\ncdhash={HASH}\n"),
                "trailing /",
            ),
            (format!("format=1\nexecutable=/\ncdhash={HASH}\n"), "root"),
            (
                format!("format=1\nexecutable= /nix/store/abc/ah\ncdhash={HASH}\n"),
                "leading space",
            ),
            (
                format!("format=1\nexecutable={good_path}\ncdhash={}\n", &HASH[2..]),
                "short hash",
            ),
            (
                format!(
                    "format=1\nexecutable={good_path}\ncdhash={}\n",
                    HASH.to_uppercase()
                ),
                "upper-case hash",
            ),
            (
                format!("format=1\nexecutable={good_path}\ncdhash={HASH}00\n"),
                "long hash",
            ),
            (
                format!("format=1\nexecutable={good_path}\ncdhash=+{}\n", &HASH[1..]),
                "sign in hash",
            ),
        ] {
            assert!(
                SameBuildCli::parse(&text).is_err(),
                "{why} must not parse: {text:?}"
            );
        }
    }

    #[test]
    fn the_recorded_same_build_cli_is_admitted() {
        let fixture = Fixture::new();
        let cli = fixture.file("store/abc-agent-harbor-cli/bin/.ah-wrapped");
        let record = fixture.record_for(&cli);
        record.admits(&cli, &hash_bytes()).expect("the recorded CLI is admitted");
    }

    #[test]
    fn a_different_path_is_refused() {
        let fixture = Fixture::new();
        let cli = fixture.file("store/abc-agent-harbor-cli/bin/.ah-wrapped");
        let other = fixture.file("store/abc-agent-harbor-cli/bin/ah");
        let record = fixture.record_for(&cli);
        let reason = record.admits(&other, &hash_bytes()).expect_err("another file is refused");
        assert!(
            reason.contains("is not the recorded same-build CLI"),
            "{reason}"
        );
    }

    #[test]
    fn a_path_matching_only_by_prefix_is_refused() {
        let fixture = Fixture::new();
        let cli = fixture.file("store/abc-agent-harbor-cli/bin/.ah-wrapped");
        let record = fixture.record_for(&cli);
        // A longer file name, a sibling directory sharing the prefix, and a
        // file below a directory named like the executable.
        for rel in [
            "store/abc-agent-harbor-cli/bin/.ah-wrapped-evil",
            "store/abc-agent-harbor-cli-evil/bin/.ah-wrapped",
            "store/abc-agent-harbor-cli/bin/.ah-wrappedx",
        ] {
            let lookalike = fixture.file(rel);
            assert!(
                record.admits(&lookalike, &hash_bytes()).is_err(),
                "{rel} must be refused"
            );
        }
        // The recorded executable's own directory, and its store root.
        assert!(record.admits(cli.parent().expect("bin"), &hash_bytes()).is_err());
        assert!(
            record
                .admits(
                    &fixture.root.join("store/abc-agent-harbor-cli"),
                    &hash_bytes()
                )
                .is_err()
        );
    }

    #[test]
    fn a_modified_binary_at_the_recorded_path_is_refused() {
        let fixture = Fixture::new();
        let cli = fixture.file("store/abc-agent-harbor-cli/bin/.ah-wrapped");
        let record = fixture.record_for(&cli);
        let mut modified = hash_bytes();
        modified[CDHASH_LEN - 1] ^= 1;
        let reason = record.admits(&cli, &modified).expect_err("a different cdhash is refused");
        assert!(reason.contains("not the recorded"), "{reason}");
        // A hash of another length (a full SHA-256, or nothing) never matches.
        let mut long = hash_bytes();
        long.extend_from_slice(&[0; 12]);
        assert!(record.admits(&cli, &long).is_err());
        assert!(record.admits(&cli, &[]).is_err());
    }

    #[test]
    fn a_symlink_to_another_binary_named_like_the_recorded_one_is_refused() {
        let fixture = Fixture::new();
        let cli = fixture.file("store/abc-agent-harbor-cli/bin/.ah-wrapped");
        let evil = fixture.file("home/attacker/evil");
        let record = fixture.record_for(&cli);
        // A path that *names* the recorded file through a symlinked
        // directory, but resolves to the attacker's binary.
        let fake_store = fixture.root.join("tmp/store/abc-agent-harbor-cli/bin");
        std::fs::create_dir_all(&fake_store).expect("mkdir");
        std::os::unix::fs::symlink(&evil, fake_store.join(".ah-wrapped")).expect("symlink");
        assert!(record.admits(&fake_store.join(".ah-wrapped"), &hash_bytes()).is_err());
        assert!(record.admits(&evil, &hash_bytes()).is_err());

        // A record that names a symlink admits nothing but its resolved
        // target, so a later retarget of the link changes nothing silently.
        let link = fixture.root.join("store/link-to-cli");
        std::os::unix::fs::symlink(&cli, &link).expect("symlink");
        let via_link = fixture.record_for(&link);
        assert!(via_link.admits(&evil, &hash_bytes()).is_err());
    }

    #[test]
    fn an_unrecorded_store_path_is_refused() {
        let fixture = Fixture::new();
        let cli = fixture.file("nix/store/aaa-agent-harbor-cli-0.6.15/bin/.ah-wrapped");
        let unrecorded = fixture.file("nix/store/bbb-agent-harbor-cli-0.6.15/bin/.ah-wrapped");
        let record = fixture.record_for(&cli);
        // Same store, same file name, same version, even the same cdhash:
        // only the recorded path is trusted.
        assert!(record.admits(&unrecorded, &hash_bytes()).is_err());
    }

    #[test]
    fn a_missing_recorded_or_peer_executable_is_refused() {
        let fixture = Fixture::new();
        let cli = fixture.root.join("store/gone/bin/.ah-wrapped");
        let record = fixture.record_for(&cli);
        let peer = fixture.file("store/present/bin/.ah-wrapped");
        assert!(record.admits(&peer, &hash_bytes()).is_err());
        let present = fixture.record_for(&peer);
        assert!(present.admits(&cli, &hash_bytes()).is_err());
    }

    fn write_record(dir: &Path, text: &str, mode: u32) -> PathBuf {
        let path = dir.join(RECORD_FILE_NAME);
        std::fs::write(&path, text).expect("write record");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        path
    }

    #[test]
    fn the_record_is_loaded_only_from_a_safe_file_beside_the_daemon() {
        let fixture = Fixture::new();
        let daemon = fixture.file("app/cli/ah");
        let cli_dir = daemon.parent().expect("cli dir");
        assert_eq!(
            SameBuildCli::load_beside(&daemon),
            Ok(None),
            "no record, no extra trust"
        );

        let text = format!("format=1\nexecutable=/nix/store/abc/bin/.ah-wrapped\ncdhash={HASH}\n");
        let path = write_record(cli_dir, &text, 0o444);
        let loaded = SameBuildCli::load_beside(&daemon).expect("load").expect("a record");
        assert_eq!(
            loaded.executable(),
            Path::new("/nix/store/abc/bin/.ah-wrapped")
        );

        for mode in [0o664, 0o646, 0o666] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
            assert!(
                SameBuildCli::load_beside(&daemon).is_err(),
                "a record writable by others (mode {mode:o}) is refused"
            );
        }
        std::fs::remove_file(&path).expect("rm");

        // A symlink in place of the record is refused, not followed.
        let elsewhere = fixture.root.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("mkdir");
        let target = write_record(&elsewhere, &text, 0o444);
        std::os::unix::fs::symlink(&target, cli_dir.join(RECORD_FILE_NAME)).expect("symlink");
        assert!(SameBuildCli::load_beside(&daemon).is_err());
        std::fs::remove_file(cli_dir.join(RECORD_FILE_NAME)).expect("rm link");

        // A directory, a malformed record and an oversized one are errors.
        std::fs::create_dir(cli_dir.join(RECORD_FILE_NAME)).expect("mkdir");
        assert!(SameBuildCli::load_beside(&daemon).is_err());
        std::fs::remove_dir(cli_dir.join(RECORD_FILE_NAME)).expect("rmdir");
        write_record(cli_dir, "format=1\n", 0o444);
        assert!(SameBuildCli::load_beside(&daemon).is_err());
        std::fs::set_permissions(
            cli_dir.join(RECORD_FILE_NAME),
            std::fs::Permissions::from_mode(0o644),
        )
        .expect("chmod");
        let oversized = format!("{text}{}", "#\n".repeat(MAX_RECORD_BYTES as usize));
        write_record(cli_dir, &oversized, 0o444);
        assert!(SameBuildCli::load_beside(&daemon).is_err());
    }

    #[test]
    fn only_root_or_the_user_that_runs_and_owns_the_daemon_may_own_the_record() {
        // (record owner, daemon euid, daemon executable owner)
        assert!(
            record_owner_is_trusted(0, 501, 0),
            "root-owned, user daemon"
        );
        assert!(record_owner_is_trusted(0, 0, 0), "root-owned, root daemon");
        assert!(
            record_owner_is_trusted(501, 501, 501),
            "a user's own install"
        );
        assert!(
            !record_owner_is_trusted(501, 501, 0),
            "the daemon's user cannot widen trust beside a root-owned daemon"
        );
        assert!(
            !record_owner_is_trusted(501, 0, 501),
            "a root daemon does not take a user-owned record"
        );
        assert!(
            !record_owner_is_trusted(502, 501, 501),
            "another user's record is refused"
        );
    }

    #[test]
    fn the_unsigned_daemon_decision_combines_both_rules() {
        let fixture = Fixture::new();
        let daemon = fixture.file("app/cli/ah");
        let cli = fixture.file("store/abc/bin/.ah-wrapped");
        let other = fixture.file("store/xyz/bin/.ah-wrapped");
        let record = fixture.record_for(&cli);
        let own_hash = || -> Result<Vec<u8>, String> { Ok(vec![0xd0; CDHASH_LEN]) };
        let no_record = |_: &Path| -> Result<Option<SameBuildCli>, String> {
            panic!("no record is consulted for the daemon's own code")
        };

        // Its own code: admitted without a record, whatever path names it.
        // The peer path here deliberately differs from the daemon's (the
        // same build reached through another spelling of its path).
        for peer in [&daemon, &cli, &other] {
            assert_eq!(
                attest_unsigned_peer(&daemon, peer, own_hash, no_record, own_hash),
                CodeSignatureAttestation::SameSigner,
                "{}",
                peer.display()
            );
        }
        // Other code is refused without a record, even at the daemon's own
        // path (a file rebuilt in place), naming both identities.
        for peer in [&daemon, &cli] {
            let CodeSignatureAttestation::Mismatch(reason) =
                attest_unsigned_peer(&daemon, peer, own_hash, |_| Ok(None), || Ok(hash_bytes()))
            else {
                panic!("other code is refused without a record");
            };
            assert_eq!(
                reason,
                format!(
                    "this unsigned build accepts only its own executable (code with cdhash {}), \
                     not {} (cdhash {HASH})",
                    "d0".repeat(CDHASH_LEN),
                    peer.display()
                )
            );
        }
        // The record is looked up for the daemon's own executable.
        let lookup = |own: &Path| {
            assert_eq!(own, daemon.as_path());
            Ok(Some(record.clone()))
        };
        assert_eq!(
            attest_unsigned_peer(&daemon, &cli, own_hash, lookup, || Ok(hash_bytes())),
            CodeSignatureAttestation::SameSigner
        );
        assert!(matches!(
            attest_unsigned_peer(
                &daemon,
                &other,
                own_hash,
                |_| Ok(Some(record.clone())),
                || Ok(hash_bytes())
            ),
            CodeSignatureAttestation::Mismatch(_)
        ));
        assert!(matches!(
            attest_unsigned_peer(
                &daemon,
                &cli,
                own_hash,
                |_| Ok(Some(record.clone())),
                || Ok(vec![0; 20])
            ),
            CodeSignatureAttestation::Mismatch(_)
        ));
        // An unusable record refuses.
        assert!(matches!(
            attest_unsigned_peer(
                &daemon,
                &cli,
                own_hash,
                |_| Err("damaged".to_string()),
                || Ok(hash_bytes())
            ),
            CodeSignatureAttestation::Mismatch(reason) if reason.contains("damaged")
        ));
        // An unreadable cdhash, on either side, is not a match; nor are two
        // empty ones.
        assert!(matches!(
            attest_unsigned_peer(&daemon, &daemon, own_hash, no_record, || Err(
                "no cdhash".to_string()
            )),
            CodeSignatureAttestation::Unknown(_)
        ));
        assert!(matches!(
            attest_unsigned_peer(
                &daemon,
                &daemon,
                || Err("own code changed".to_string()),
                no_record,
                || Ok(hash_bytes())
            ),
            CodeSignatureAttestation::Unknown(_)
        ));
        assert!(matches!(
            attest_unsigned_peer(
                &daemon,
                &daemon,
                || Ok(Vec::new()),
                |_| Ok(None),
                || Ok(Vec::new())
            ),
            CodeSignatureAttestation::Mismatch(_)
        ));
    }
}
