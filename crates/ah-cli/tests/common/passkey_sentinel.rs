// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The no-key-material sentinel harness of the Passkey Credential Importer
//! (`specs/Passkey-Credential-Importer.md` § Hard constraint: no key material in
//! any LLM context; milestone PCI-M2, reused by every later PCI milestone).
//!
//! A test plants a recognizable **sentinel** passkey private key, runs a
//! command through [`SentinelRun`], and asserts with [`scan`] that no byte
//! sequence of the key appears on any surface an agent could read:
//!
//! - stdout and stderr (and so the `--json` answer);
//! - every file under each scanned root: `AH_HOME` (the trace-level log the
//!   harness points `AH_LOG_FILE` at, session recordings and transcripts, the
//!   registry), `HOME` (the XDG state, data and cache directories) and the
//!   staging root;
//! - the argv and environment of every process descended from the command,
//!   sampled from `/proc` while it runs.
//!
//! # Encodings searched
//!
//! The raw 32-byte scalar, its lower- and upper-case hex, and its standard
//! and URL-safe base64. Base64 of a larger buffer that contains the scalar
//! (a PKCS#8 document, a JSON field) encodes it at one of three alignments, so
//! each alignment's interior is a needle of its own: a key embedded anywhere
//! in any base64 text is found. The PKCS#8 DER contains the raw scalar, so it
//! is covered by the raw needle.
//!
//! # Not vacuous
//!
//! [`self_test`] plants the sentinel on every surface kind (a file, stdout,
//! a child's argv and environment) and requires the scan to find each one.
//! [`SentinelRun::require_nonempty_logs`] requires the trace log to exist and
//! hold something, so "no key in the logs" is never "no logs".

#![allow(dead_code)] // Each test binary uses part of the harness.

use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;

/// The sentinel's P-256 private scalar: 32 printable bytes, so a hit in a text
/// file is obvious to whoever reads the failure. As a big-endian integer it is
/// below the P-256 group order, so it is a valid signing key.
pub const SENTINEL_SCALAR: &[u8; 32] = b"PCI-SENTINEL-PASSKEY-PRIVKEY-001";

/// A planted passkey private key and every encoding to search for.
#[derive(Clone, Debug)]
pub struct Sentinel {
    scalar: Vec<u8>,
}

impl Default for Sentinel {
    fn default() -> Self {
        Self::new()
    }
}

impl Sentinel {
    /// The fixed sentinel.
    pub fn new() -> Self {
        Self {
            scalar: SENTINEL_SCALAR.to_vec(),
        }
    }

    /// The raw scalar.
    pub fn scalar(&self) -> &[u8] {
        &self.scalar
    }

    /// The key as a PKCS#8 `PrivateKeyInfo` holding an RFC 5915
    /// `ECPrivateKey` on P-256 without the optional public key: the form a
    /// password manager's `keyValue` decodes to.
    ///
    /// <https://www.rfc-editor.org/rfc/rfc5208>, <https://www.rfc-editor.org/rfc/rfc5915>
    pub fn pkcs8_der(&self) -> Vec<u8> {
        // SEQUENCE { INTEGER 0, SEQUENCE { id-ecPublicKey, prime256v1 },
        //            OCTET STRING { SEQUENCE { INTEGER 1, OCTET STRING(32) } } }
        let mut der =
            hex::decode("3041020100301306072a8648ce3d020106082a8648ce3d030107042730250201010420")
                .expect("static DER prefix");
        der.extend_from_slice(&self.scalar);
        der
    }

    /// Bitwarden's `keyValue` spelling of the key: URL-safe base64 of the
    /// PKCS#8 DER, unpadded.
    pub fn key_value_b64url(&self) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.pkcs8_der())
    }

    /// Every needle, labelled by its encoding.
    pub fn needles(&self) -> Vec<(String, Vec<u8>)> {
        let mut needles = vec![
            ("raw".to_owned(), self.scalar.clone()),
            ("hex".to_owned(), hex::encode(&self.scalar).into_bytes()),
            (
                "HEX".to_owned(),
                hex::encode_upper(&self.scalar).into_bytes(),
            ),
        ];
        for shift in 0..3 {
            // The interior of the scalar's encoding at this alignment: whole
            // 3-byte groups only, so no padding or boundary character differs
            // from the encoding of any buffer that contains the scalar.
            let groups = (self.scalar.len() - shift) / 3;
            let slice = &self.scalar[shift..shift + groups * 3];
            for (name, engine) in [
                ("base64", &base64::engine::general_purpose::STANDARD_NO_PAD),
                (
                    "base64url",
                    &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                ),
            ] {
                needles.push((format!("{name}@{shift}"), engine.encode(slice).into_bytes()));
            }
        }
        needles
    }

    /// The labels of the needles found in `haystack`.
    pub fn find_in(&self, haystack: &[u8]) -> Vec<String> {
        self.needles()
            .into_iter()
            .filter(|(_, needle)| contains(haystack, needle))
            .map(|(label, _)| label)
            .collect()
    }
}

/// One sighting of the sentinel.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Finding {
    /// Where: `stdout`, `stderr`, `file:<path>`, `argv:<pid> <comm>`,
    /// `environ:<pid> <comm>`.
    pub surface: String,
    /// Which encoding.
    pub encoding: String,
}

/// The argv and environment of one process, as `/proc` showed them.
#[derive(Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct ProcSample {
    /// The process id.
    pub pid: u32,
    /// `/proc/<pid>/comm`.
    pub comm: String,
    /// `/proc/<pid>/cmdline` (NUL-separated argv).
    pub cmdline: Vec<u8>,
    /// `/proc/<pid>/environ` (NUL-separated `NAME=value`).
    pub environ: Vec<u8>,
}

/// Everything one run left that an agent could read.
#[derive(Debug, Default)]
pub struct Surfaces {
    /// The command's stdout.
    pub stdout: Vec<u8>,
    /// The command's stderr.
    pub stderr: Vec<u8>,
    /// Directories every file under which is scanned.
    pub roots: Vec<PathBuf>,
    /// Every descendant process sampled during the run.
    pub processes: Vec<ProcSample>,
}

/// Every sighting of `sentinel` on `surfaces`.
pub fn scan(sentinel: &Sentinel, surfaces: &Surfaces) -> Vec<Finding> {
    let mut findings = BTreeSet::new();
    let mut add = |surface: String, haystack: &[u8]| {
        for encoding in sentinel.find_in(haystack) {
            findings.insert(Finding {
                surface: surface.clone(),
                encoding,
            });
        }
    };
    add("stdout".to_owned(), &surfaces.stdout);
    add("stderr".to_owned(), &surfaces.stderr);
    for root in &surfaces.roots {
        for (path, bytes) in files_under(root) {
            add(format!("file:{}", path.display()), &bytes);
        }
    }
    for process in &surfaces.processes {
        add(
            format!("argv:{} {}", process.pid, process.comm),
            &process.cmdline,
        );
        add(
            format!("environ:{} {}", process.pid, process.comm),
            &process.environ,
        );
    }
    findings.into_iter().collect()
}

/// A command run under the harness: its descendants are sampled from `/proc`
/// while it runs.
pub struct SentinelRun {
    /// The surfaces the run left.
    pub surfaces: Surfaces,
    /// Whether the command exited successfully.
    pub success: bool,
    /// The trace log the harness pointed `AH_LOG_FILE` at, when it set one.
    pub log_file: Option<PathBuf>,
}

impl SentinelRun {
    /// Run `command` (stdin closed, stdout and stderr captured) and sample
    /// its process tree until it exits. `roots` are the directories to scan
    /// afterwards; when `log_dir` is given, `AH_LOG_FILE` and `RUST_LOG=trace`
    /// are set so the run's logs land there at trace level.
    pub fn run(mut command: Command, roots: Vec<PathBuf>, log_dir: Option<&Path>) -> Self {
        let log_file = log_dir.map(|dir| {
            std::fs::create_dir_all(dir).expect("sentinel log dir");
            dir.join("ah-trace.log")
        });
        if let Some(log_file) = &log_file {
            command.env("AH_LOG_FILE", log_file).env("RUST_LOG", "trace");
        }
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = command.spawn().expect("spawn the command under the sentinel harness");
        let (stdout, stderr, success, processes) = sample_until_exit(child);
        Self {
            surfaces: Surfaces {
                stdout,
                stderr,
                roots,
                processes,
            },
            success,
            log_file,
        }
    }

    /// stdout as text.
    pub fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.surfaces.stdout).into_owned()
    }

    /// stderr as text.
    pub fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.surfaces.stderr).into_owned()
    }

    /// The vacuity guard of the log surface: the trace log exists and is not
    /// empty.
    #[track_caller]
    pub fn require_nonempty_logs(&self) {
        let log_file = self.log_file.as_ref().expect("the run was given a log dir");
        let size = std::fs::metadata(log_file).map(|meta| meta.len()).unwrap_or(0);
        assert!(
            size > 0,
            "the trace log {} is missing or empty, so scanning it proves nothing",
            log_file.display()
        );
    }

    /// Assert the sentinel appears nowhere, listing every sighting if it does.
    #[track_caller]
    pub fn assert_clean(&self, sentinel: &Sentinel) {
        let findings = scan(sentinel, &self.surfaces);
        assert!(
            findings.is_empty(),
            "passkey key material reached an agent-readable surface: {findings:#?}"
        );
    }
}

/// Collect `child`'s output while sampling its descendants every few
/// milliseconds; return stdout, stderr, success and the samples.
fn sample_until_exit(mut child: Child) -> (Vec<u8>, Vec<u8>, bool, Vec<ProcSample>) {
    let root = child.id();
    let mut stdout_pipe = child.stdout.take().expect("stdout piped");
    let mut stderr_pipe = child.stderr.take().expect("stderr piped");
    let stdout_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut bytes);
        bytes
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut bytes);
        bytes
    });
    let done = Arc::new(AtomicBool::new(false));
    let sampler = {
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            let mut seen: BTreeSet<ProcSample> = BTreeSet::new();
            loop {
                for sample in sample_tree(root) {
                    seen.insert(sample);
                }
                if done.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            seen.into_iter().collect::<Vec<_>>()
        })
    };
    let status = child.wait().expect("wait for the command");
    done.store(true, Ordering::SeqCst);
    let processes = sampler.join().expect("sampler thread");
    let stdout = stdout_reader.join().expect("stdout reader");
    let stderr = stderr_reader.join().expect("stderr reader");
    (stdout, stderr, status.success(), processes)
}

/// Every live process whose ancestry includes `root` (and `root` itself).
#[cfg(target_os = "linux")]
fn sample_tree(root: u32) -> Vec<ProcSample> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut parents = std::collections::BTreeMap::new();
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        if let Some(ppid) = read_ppid(pid) {
            parents.insert(pid, ppid);
        }
    }
    let descends = |mut pid: u32| {
        for _ in 0..64 {
            if pid == root {
                return true;
            }
            match parents.get(&pid) {
                Some(&ppid) if ppid != 0 && ppid != pid => pid = ppid,
                _ => return false,
            }
        }
        false
    };
    parents
        .keys()
        .copied()
        .filter(|&pid| descends(pid))
        .map(|pid| ProcSample {
            pid,
            comm: std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .unwrap_or_default()
                .trim()
                .to_owned(),
            cmdline: std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default(),
            environ: std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default(),
        })
        .collect()
}

/// No `/proc` to sample off Linux: the argv/environment surface is checked on
/// Linux only.
#[cfg(not(target_os = "linux"))]
fn sample_tree(_root: u32) -> Vec<ProcSample> {
    Vec::new()
}

/// The parent pid from `/proc/<pid>/stat` (field 4, after the parenthesised
/// command name, which may itself contain spaces and parentheses).
#[cfg(target_os = "linux")]
fn read_ppid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = &stat[stat.rfind(')')? + 1..];
    after_comm.split_whitespace().nth(1)?.parse().ok()
}

/// Every regular file under `dir`, with its bytes. Symlinks are not followed.
pub fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                if let Ok(bytes) = std::fs::read(&path) {
                    files.push((path, bytes));
                }
            }
        }
    }
    files
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}

/// The harness's own vacuity check: the sentinel planted on each surface kind
/// is found there, in each encoding a leak could take.
pub fn self_test(scratch: &Path) {
    let sentinel = Sentinel::new();

    // Every encoding is found inside a larger buffer, at every offset.
    for prefix in 0..3 {
        let mut buffer = vec![b'x'; prefix];
        buffer.extend_from_slice(&sentinel.pkcs8_der());
        for (name, engine) in [
            ("base64", &base64::engine::general_purpose::STANDARD),
            (
                "base64url",
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            ),
        ] {
            let encoded = engine.encode(&buffer);
            assert!(
                !sentinel.find_in(encoded.as_bytes()).is_empty(),
                "{name} of the DER at offset {prefix} was not found"
            );
        }
        assert!(!sentinel.find_in(hex::encode(&buffer).as_bytes()).is_empty());
        assert!(!sentinel.find_in(&buffer).is_empty());
    }
    assert!(!sentinel.find_in(sentinel.key_value_b64url().as_bytes()).is_empty());
    assert!(sentinel.find_in(b"PCI-SENTINEL-PASSKEY-PRIVKEY-00").is_empty());

    // A planted file, stdout, and a child's argv and environment.
    let root = scratch.join("root");
    std::fs::create_dir_all(root.join("nested")).expect("scratch root");
    std::fs::write(root.join("nested/control.txt"), sentinel.key_value_b64url())
        .expect("plant control file");
    let hex_key = hex::encode(sentinel.scalar());
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg("printf '%s' \"$PCI_CONTROL\"; sleep 0.3; exec sleep 0.3")
        .arg("argv0")
        .arg(&hex_key)
        .env("PCI_CONTROL", &hex_key);
    let run = SentinelRun::run(command, vec![root.clone()], None);
    let findings = scan(&sentinel, &run.surfaces);
    let surfaces: &[&str] = if cfg!(target_os = "linux") {
        &["file:", "stdout", "argv:", "environ:"]
    } else {
        &["file:", "stdout"]
    };
    for surface in surfaces {
        assert!(
            findings.iter().any(|finding| finding.surface.starts_with(surface)),
            "the planted sentinel was not found on {surface}: {findings:#?}"
        );
    }
}
