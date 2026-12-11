// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test pollution in real native session stores.
//!
//! Agent Harbor's own tests sometimes run a real agent CLI against the
//! operator's real `$HOME`, so their sessions land in the real stores
//! (`~/.codex/sessions`, `~/.claude/projects`, …) next to the operator's work.
//! They are not the operator's history: the corpus audit
//! (`ah session-file audit`) counts them separately instead of counting their
//! failures, and the import leaves them out
//! (`specs/Fleet-Session-Archive.md` §3 "Exclusions", §6).
//!
//! A session is test pollution when, in this order of precedence:
//!
//! 1. it is a Codex rollout whose `session_meta` names one of
//!    [`MOCK_ORIGINATORS`] as its `originator`: Agent Harbor's scenario mock
//!    agent (`tests/tools/mock-agent/src/session_io.py`) or its mock API
//!    server (`server.py`);
//! 2. its working directory is inside a **test dataset**: a path with an
//!    `AH_test_zfs` or `AH_test_apfs` component, or under
//!    `.cache/agent-harbor/btrfs_mount` or `.cache/agent-harbor/fskit_mount`
//!    (the filesystems `just create-test-filesystems` provisions,
//!    `specs/Test-Filesystem.md`), or, on Windows, a branch of the
//!    AgentHarborFS WinFsp test drive, `T:\branches\<branch-id>\…` (the drive
//!    is `T:` and the one [`WINDOWS_TEST_DRIVE_ENV`] names; the branch id is
//!    16 lower-case hex digits). The audit reads old transcripts offline and
//!    cannot ask whether the drive was an AgentHarborFS mount, so only this
//!    AgentHarborFS-specific shape counts: the operator's own directories on
//!    the drive are never matched, at the cost of missing a test session
//!    started outside a branch;
//! 3. its working directory is inside a **temporary root**: `/tmp`,
//!    `/var/tmp`, `/dev/shm`, macOS's per-user `/var/folders` (and their
//!    `/private/…` forms), the auditing process's own temporary directory
//!    ([`std::env::temp_dir`]), or a Windows `…\AppData\Local\Temp` or
//!    `C:\Windows\Temp`.
//!
//! The working directory is the first one the session records, the directory
//! the agent was started in; a session that later `cd`s into `/tmp` is not
//! pollution. Paths are compared lexically (no file system access), with `\`
//! read as `/` so that a store copied from a Windows host classifies the same,
//! and with a Windows verbatim or device prefix ignored (`\\?\C:\Windows\Temp`
//! is `C:\Windows\Temp`, `\\?\UNC\server\share` is `\\server\share`;
//! [`ah_core::path_forms::strip_windows_verbatim_prefix`]).
//!
//! The filter only ever reads record structure: the originator and the
//! working directory. It returns a reason, never a path.

use std::path::{Path, PathBuf};

use ah_core::path_forms;
use serde::{Deserialize, Serialize};

/// The Codex `originator`s of rollouts written by Agent Harbor's scenario
/// mock agent and its mock API server.
pub const MOCK_ORIGINATORS: &[&str] = &["mock-agent", "mock-api-server"];

/// Where each native format records the session's originator. Only Codex
/// records one: `session_meta.payload.originator`, nested under `meta` in
/// some releases.
const ORIGINATOR_POINTERS: &[&str] = &["/payload/originator", "/payload/meta/originator"];

/// Where each native format records the session's working directory:
/// Claude Code and Qwen on every record (`cwd`), Codex in `session_meta` and
/// `turn_context` (`payload.cwd`, `payload.meta.cwd`), Copilot in
/// `session.start` (`data.context.cwd`), Gemini CLI in its metadata line
/// (`projectRoot`), OpenCode in its session JSON (`directory`). Formats
/// that keep it elsewhere (an AntiGravity conversation database, an OpenCode
/// SQLite `session` row) add it through [`PollutionFacts::add_cwd`] once
/// their converter has read it.
const CWD_POINTERS: &[&str] = &[
    "/cwd",
    "/payload/cwd",
    "/payload/meta/cwd",
    "/data/context/cwd",
    "/projectRoot",
    "/directory",
];

/// Why a session is test pollution, in order of precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TestPollution {
    /// A Codex rollout whose `originator` is one of [`MOCK_ORIGINATORS`].
    MockAgentOriginator,
    /// The working directory is inside a test dataset.
    TestDatasetCwd,
    /// The working directory is inside a temporary root.
    TemporaryCwd,
}

impl TestPollution {
    /// The stable name used in reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MockAgentOriginator => "mock-agent-originator",
            Self::TestDatasetCwd => "test-dataset-cwd",
            Self::TemporaryCwd => "temporary-cwd",
        }
    }
}

/// What a session's records say about where it came from: its originators and
/// its first recorded working directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PollutionFacts {
    /// Every distinct originator recorded.
    pub originators: Vec<String>,
    /// The first working directory recorded.
    pub cwd: Option<String>,
}

impl PollutionFacts {
    /// Take the originator and working directory from one native record, a
    /// JSON object of any supported format.
    pub fn observe_record(&mut self, record: &serde_json::Value) {
        for pointer in ORIGINATOR_POINTERS {
            if let Some(originator) = record.pointer(pointer).and_then(serde_json::Value::as_str) {
                if !self.originators.iter().any(|known| known == originator) {
                    self.originators.push(originator.to_string());
                }
            }
        }
        if self.cwd.is_none() {
            let cwd = CWD_POINTERS
                .iter()
                .filter_map(|pointer| record.pointer(pointer).and_then(serde_json::Value::as_str))
                .find(|cwd| !cwd.trim().is_empty());
            if let Some(cwd) = cwd {
                self.cwd = Some(cwd.to_string());
            }
        }
    }

    /// Use `cwd` as the working directory when no record named one (the
    /// converter's own reading of a store, e.g. an OpenCode `session` row).
    pub fn add_cwd(&mut self, cwd: &Path) {
        if self.cwd.is_none() {
            let cwd = cwd.to_string_lossy();
            if !cwd.trim().is_empty() {
                self.cwd = Some(cwd.into_owned());
            }
        }
    }
}

/// The temporary roots and Windows test drives a working directory is
/// checked against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollutionRoots {
    /// Normalized (`/`-separated, no trailing `/`) roots.
    temporary: Vec<String>,
    /// Upper-case letters of the drives the AgentHarborFS WinFsp test host
    /// mounts ([`DEFAULT_WINDOWS_TEST_DRIVE`] and [`WINDOWS_TEST_DRIVE_ENV`]).
    windows_test_drives: Vec<char>,
}

/// The drive the Windows test-filesystem setup mounts the AgentHarborFS WinFsp
/// host at unless [`WINDOWS_TEST_DRIVE_ENV`] names another
/// (`scripts/test-filesystems-config.sh`, `specs/Test-Filesystem.md`).
pub const DEFAULT_WINDOWS_TEST_DRIVE: char = 'T';

/// The environment variable that moves the Windows test drive
/// (`AH_WIN_TEST_DRIVE=U:`), as `scripts/test-filesystems-config.sh` reads it.
pub const WINDOWS_TEST_DRIVE_ENV: &str = "AH_WIN_TEST_DRIVE";

/// The directory of an AgentHarborFS mount that holds one directory per
/// branch (`agentharborfs_core::path_classify`, the WinFsp host's
/// `resolve_path`).
const AGENTHARBORFS_BRANCHES_DIR: &str = "branches";

/// Width of a branch id in a branch directory's name: `BranchId`'s canonical
/// lower-case hex encoding (`agentharborfs_core::types::BranchId`).
const AGENTHARBORFS_BRANCH_ID_HEX_LEN: usize = 16;

/// The temporary roots of every POSIX host the fleet runs (`/var/folders` is
/// macOS's per-user `$TMPDIR` parent; `/private/…` is how macOS resolves the
/// others).
const POSIX_TEMPORARY_ROOTS: &[&str] = &[
    "/tmp",
    "/var/tmp",
    "/dev/shm",
    "/var/folders",
    "/private/tmp",
    "/private/var/tmp",
    "/private/var/folders",
];

impl PollutionRoots {
    /// The fixed roots plus this process's temporary directory, and the
    /// default Windows test drive plus the one [`WINDOWS_TEST_DRIVE_ENV`]
    /// names on this host, if any.
    pub fn for_current_host() -> Self {
        let roots = Self::with_extra_temporary_roots([std::env::temp_dir()]);
        match std::env::var(WINDOWS_TEST_DRIVE_ENV) {
            Ok(drive) => roots.with_windows_test_drive(&drive),
            Err(_) => roots,
        }
    }

    /// The fixed roots plus `extra` (an extra root of `/` is ignored: it
    /// would make every session pollution), and the default Windows test
    /// drive.
    pub fn with_extra_temporary_roots(extra: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut temporary: Vec<String> =
            POSIX_TEMPORARY_ROOTS.iter().map(|root| (*root).to_string()).collect();
        for root in extra {
            let root = normalize(&root.to_string_lossy());
            if !root.is_empty() && !temporary.contains(&root) {
                temporary.push(root);
            }
        }
        Self {
            temporary,
            windows_test_drives: vec![DEFAULT_WINDOWS_TEST_DRIVE],
        }
    }

    /// Also treat `drive` (`U:`, `U`, `u:\`, as [`WINDOWS_TEST_DRIVE_ENV`] is
    /// written) as a Windows test drive. The default drive stays one:
    /// sessions recorded before the variable was set ran there. A value that
    /// names no drive letter is ignored.
    pub fn with_windows_test_drive(mut self, drive: &str) -> Self {
        let drive = drive.trim();
        let mut chars = drive.chars();
        let letter = chars.next().filter(char::is_ascii_alphabetic);
        let names_a_drive = matches!(chars.as_str(), "" | ":" | ":\\" | ":/");
        if let Some(letter) = letter.filter(|_| names_a_drive) {
            let letter = letter.to_ascii_uppercase();
            if !self.windows_test_drives.contains(&letter) {
                self.windows_test_drives.push(letter);
            }
        }
        self
    }

    /// Whether, and why, a session with these facts is test pollution.
    pub fn classify(&self, facts: &PollutionFacts) -> Option<TestPollution> {
        if facts
            .originators
            .iter()
            .any(|originator| MOCK_ORIGINATORS.contains(&originator.as_str()))
        {
            return Some(TestPollution::MockAgentOriginator);
        }
        let cwd = normalize(facts.cwd.as_deref()?);
        if is_test_dataset_path(&cwd) || self.is_windows_test_drive_branch(&cwd) {
            return Some(TestPollution::TestDatasetCwd);
        }
        if self.is_temporary_path(&cwd) {
            return Some(TestPollution::TemporaryCwd);
        }
        None
    }

    fn is_temporary_path(&self, cwd: &str) -> bool {
        if self.temporary.iter().any(|root| is_under(cwd, root)) {
            return true;
        }
        // Windows: %TEMP% (`C:\Users\<user>\AppData\Local\Temp`) and the
        // system temporary directory, case-insensitively.
        let lower = cwd.to_ascii_lowercase();
        let after_drive = lower
            .split_once(':')
            .filter(|(drive, _)| drive.len() == 1)
            .map(|(_, rest)| rest)
            .unwrap_or(&lower);
        lower.contains("/appdata/local/temp/")
            || lower.ends_with("/appdata/local/temp")
            || is_under(after_drive, "/windows/temp")
    }

    /// A path inside a branch of the AgentHarborFS WinFsp test drive:
    /// `<drive>:/branches/<branch-id>[@<letter>]/…`, where `<drive>` is a
    /// Windows test drive and `<branch-id>` an AgentHarborFS branch id (16
    /// lower-case hex digits; `@<letter>` is the branch's view of another
    /// drive, `agentharborfs_core::config::other_drive_view_name`). A test
    /// runs its agent there (`specs/Test-Filesystem.md` "Windows Setup Flow").
    ///
    /// The audit reads old transcripts offline, so it cannot ask whether the
    /// drive was an AgentHarborFS mount (`<drive>:\.agentharborfs\control`)
    /// when the session ran. The rule is therefore deliberately narrow: the
    /// branch-id shape is specific to AgentHarborFS, so the operator's own
    /// directories on the drive, `T:\branches\feature-x` included, are not
    /// matched. The cost is on the other side: a test session started in the
    /// overlay's workspace root (`T:\src`) rather than in a branch is not
    /// recognized, and an operator directory named exactly like a branch id
    /// under `T:\branches` would be.
    fn is_windows_test_drive_branch(&self, cwd: &str) -> bool {
        let mut components = cwd.split('/').filter(|part| !part.is_empty());
        let on_test_drive = components.next().is_some_and(|drive| {
            let mut chars = drive.chars();
            match (chars.next(), chars.next(), chars.next()) {
                (Some(letter), Some(':'), None) => {
                    self.windows_test_drives.contains(&letter.to_ascii_uppercase())
                }
                _ => false,
            }
        });
        on_test_drive
            && components
                .next()
                .is_some_and(|dir| dir.eq_ignore_ascii_case(AGENTHARBORFS_BRANCHES_DIR))
            && components.next().is_some_and(is_agentharborfs_branch_dir_name)
    }
}

/// `<branch-id>` or `<branch-id>@<letter>`: the name of a branch directory in
/// an AgentHarborFS mount's `branches`.
fn is_agentharborfs_branch_dir_name(name: &str) -> bool {
    let id = match name.split_once('@') {
        Some((id, view)) => {
            let mut letters = view.chars();
            match (letters.next(), letters.next()) {
                (Some(letter), None) if letter.is_ascii_alphabetic() => id,
                _ => return false,
            }
        }
        None => name,
    };
    id.len() == AGENTHARBORFS_BRANCH_ID_HEX_LEN
        && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A path inside one of the POSIX test filesystems of
/// `specs/Test-Filesystem.md`.
fn is_test_dataset_path(cwd: &str) -> bool {
    let components: Vec<&str> = cwd.split('/').filter(|part| !part.is_empty()).collect();
    if components.iter().any(|part| matches!(*part, "AH_test_zfs" | "AH_test_apfs")) {
        return true;
    }
    components.windows(3).any(|window| {
        window[0] == ".cache"
            && window[1] == "agent-harbor"
            && matches!(window[2], "btrfs_mount" | "fskit_mount")
    })
}

/// `/`-separated, without a trailing `/` (except for the root itself, which
/// becomes empty and so matches nothing), and without a Windows verbatim or
/// device prefix: `\\?\C:\Windows\Temp` is `C:/Windows/Temp`, and
/// `\\?\UNC\server\share` is `//server/share`
/// ([`ah_core::path_forms::strip_windows_verbatim_prefix`]). Without that,
/// the drive of `//?/c:/windows/temp` would read `//?/c`.
fn normalize(path: &str) -> String {
    let path = path_forms::strip_windows_verbatim_prefix(path.trim()).replace('\\', "/");
    path.trim_end_matches('/').to_string()
}

/// `path` is `root` or inside it.
fn is_under(path: &str, root: &str) -> bool {
    !root.is_empty()
        && path
            .strip_prefix(root)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roots() -> PollutionRoots {
        PollutionRoots::with_extra_temporary_roots([PathBuf::from("/run/user/1000/tmp/")])
    }

    fn facts_for(records: &[serde_json::Value]) -> PollutionFacts {
        let mut facts = PollutionFacts::default();
        for record in records {
            facts.observe_record(record);
        }
        facts
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_mock_agent_originator_is_pollution_wherever_it_ran() {
        let facts = facts_for(&[json!({
            "type": "session_meta",
            "payload": {"id": "s", "cwd": "/home/u/project", "originator": "mock-agent"}
        })]);
        assert_eq!(
            roots().classify(&facts),
            Some(TestPollution::MockAgentOriginator)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn nested_meta_originator_is_read() {
        let facts = facts_for(&[json!({
            "type": "session_meta",
            "payload": {"meta": {"originator": "mock-api-server", "cwd": "/home/u/p"}}
        })]);
        assert_eq!(
            roots().classify(&facts),
            Some(TestPollution::MockAgentOriginator)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn real_codex_originator_in_a_project_is_not_pollution() {
        let facts = facts_for(&[json!({
            "type": "session_meta",
            "payload": {"cwd": "/home/u/project", "originator": "codex_cli_rs"}
        })]);
        assert_eq!(roots().classify(&facts), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn temporary_roots_are_matched_by_component_not_by_prefix_text() {
        for cwd in [
            "/tmp",
            "/tmp/ah-test-123/repo",
            "/var/tmp/x",
            "/private/var/folders/ab/cd/T/tmp.1",
            "/run/user/1000/tmp/case",
            "C:\\Users\\eli\\AppData\\Local\\Temp\\ah-1",
            "c:/windows/temp/x",
            // The verbatim (`\\?\`) and device (`\\.\`) spellings of the same
            // directories, as `std::fs::canonicalize` and some agents write
            // them, in both separator styles.
            "\\\\?\\C:\\Windows\\Temp\\x",
            "//?/c:/windows/temp/x",
            "\\\\.\\C:\\Windows\\Temp",
            "\\\\?\\C:\\Users\\eli\\AppData\\Local\\Temp\\ah-1",
            "\\\\?\\UNC\\host\\share\\Users\\eli\\AppData\\Local\\Temp\\ah-2",
        ] {
            let facts = facts_for(&[json!({"type": "user", "cwd": cwd})]);
            assert_eq!(
                roots().classify(&facts),
                Some(TestPollution::TemporaryCwd),
                "{cwd}"
            );
        }
        for cwd in [
            "/tmpfoo/project",
            "/home/u/tmp/project",
            "/home/u/var/tmp",
            "D:\\ah\\temp\\work",
            "\\\\?\\D:\\ah\\temp\\work",
            "\\\\?\\C:\\Windows\\Temporary\\x",
            // A share whose first directories read `windows\temp`: the share
            // name is not a drive, so this is not the system directory.
            "\\\\?\\UNC\\windows\\temp\\x",
            "\\\\windows\\temp\\x",
        ] {
            let facts = facts_for(&[json!({"type": "user", "cwd": cwd})]);
            assert_eq!(roots().classify(&facts), None, "{cwd}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_dataset_cwds_are_pollution() {
        for cwd in [
            "/AH_test_zfs/test_dataset/repo",
            "/rpool/AH_test_zfs/test_dataset",
            "/Volumes/AH_test_apfs/x",
            "/home/u/.cache/agent-harbor/btrfs_mount/test_subvol/repo",
        ] {
            let facts = facts_for(&[json!({"cwd": cwd})]);
            assert_eq!(
                roots().classify(&facts),
                Some(TestPollution::TestDatasetCwd),
                "{cwd}"
            );
        }
    }

    /// Windows: the AgentHarborFS WinFsp test drive (`T:` by default) runs an
    /// agent in `<drive>:\branches\<branch-id>\…`
    /// (`specs/Test-Filesystem.md` "Windows Setup Flow"). Only that shape is
    /// test pollution: other directories on the drive, and `branches`
    /// directories whose next component is not an AgentHarborFS branch id,
    /// may be the operator's own.
    #[test]
    #[serial_test::parallel(env)]
    fn windows_test_drive_branch_cwds_are_pollution() {
        for cwd in [
            "T:\\branches\\0123456789abcdef\\repo",
            "t:\\branches\\0123456789abcdef",
            "T:/branches/00000000000000ab/src/sub",
            "T:\\Branches\\0123456789abcdef\\repo",
            // A branch's view of another drive (`<id>@<letter>`).
            "T:\\branches\\0123456789abcdef@C\\Users\\u\\repo",
            "\\\\?\\T:\\branches\\0123456789abcdef\\repo",
        ] {
            let facts = facts_for(&[json!({"cwd": cwd})]);
            assert_eq!(
                roots().classify(&facts),
                Some(TestPollution::TestDatasetCwd),
                "{cwd}"
            );
        }
        for cwd in [
            // The workspace root and the operator's own directories on T:.
            "T:\\repo",
            "T:\\branches",
            "T:\\branches\\feature-x\\repo",
            // Not a canonical branch id: upper-case hex, 15 or 17 digits.
            "T:\\branches\\0123456789ABCDEF\\repo",
            "T:\\branches\\0123456789abcde\\repo",
            "T:\\branches\\0123456789abcdef0\\repo",
            "T:\\work\\branches\\0123456789abcdef",
            // Another drive than the test drive.
            "D:\\branches\\0123456789abcdef\\repo",
            "/branches/0123456789abcdef/repo",
        ] {
            let facts = facts_for(&[json!({"cwd": cwd})]);
            assert_eq!(roots().classify(&facts), None, "{cwd}");
        }
    }

    /// A branch's view of another drive is `<branch-id>@<letter>`, the
    /// suffix exactly one ASCII letter
    /// (`agentharborfs_core::config::parse_other_drive_view_name`). A
    /// `branches` entry whose suffix is a digit, punctuation or a non-ASCII
    /// letter is no AgentHarborFS branch directory, so a session started
    /// there may be the operator's own and is not test pollution.
    #[test]
    #[serial_test::parallel(env)]
    fn a_branch_view_suffix_that_is_no_drive_letter_is_not_a_test_branch() {
        for cwd in [
            "T:\\branches\\0123456789abcdef@1\\repo",
            "T:\\branches\\0123456789abcdef@_\\repo",
            "T:\\branches\\0123456789abcdef@\u{e9}\\repo",
        ] {
            let facts = facts_for(&[json!({"cwd": cwd})]);
            assert_eq!(roots().classify(&facts), None, "{cwd}");
        }
    }

    /// `AH_WIN_TEST_DRIVE` moves the test drive; the spellings the setup
    /// script accepts all name it, the default drive stays a test drive, and
    /// a value that is no drive letter adds nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn a_configured_windows_test_drive_is_a_test_drive_too() {
        let branch = |drive: char| {
            facts_for(&[json!({"cwd": format!("{drive}:\\branches\\0123456789abcdef\\repo")})])
        };
        for configured in ["U:", "u", "U:\\", " u:/ "] {
            let roots = roots().with_windows_test_drive(configured);
            assert_eq!(
                roots.classify(&branch('U')),
                Some(TestPollution::TestDatasetCwd),
                "{configured}"
            );
            assert_eq!(
                roots.classify(&branch('T')),
                Some(TestPollution::TestDatasetCwd),
                "{configured}"
            );
        }
        for configured in ["", "UV:", "1:", "U:\\x", "/mnt/u"] {
            let roots = roots().with_windows_test_drive(configured);
            assert_eq!(roots, self::roots(), "{configured}");
            assert_eq!(roots.classify(&branch('U')), None, "{configured}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_first_recorded_cwd_decides() {
        let facts = facts_for(&[
            json!({"type": "user", "cwd": "/home/u/project"}),
            json!({"type": "user", "cwd": "/tmp/scratch"}),
        ]);
        assert_eq!(facts.cwd.as_deref(), Some("/home/u/project"));
        assert_eq!(roots().classify(&facts), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_converter_cwd_fills_in_when_records_name_none() {
        let mut facts = facts_for(&[json!({"type": "USER_INPUT"})]);
        facts.add_cwd(Path::new("/tmp/agy-workspace"));
        assert_eq!(roots().classify(&facts), Some(TestPollution::TemporaryCwd));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn root_as_an_extra_temporary_root_matches_nothing() {
        let roots = PollutionRoots::with_extra_temporary_roots([PathBuf::from("/")]);
        let facts = facts_for(&[json!({"cwd": "/home/u/project"})]);
        assert_eq!(roots.classify(&facts), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_session_without_facts_is_not_pollution() {
        assert_eq!(roots().classify(&PollutionFacts::default()), None);
    }
}
