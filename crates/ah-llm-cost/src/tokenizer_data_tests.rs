// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The tokenizer data is the data the specification records
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4, "Tokenizer sources"; milestone M4
//! of `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! No mocks: the checks read the real files of the repository (the vendored
//! vocabulary, its licence texts, `THIRD-PARTY.md`, `Cargo.lock`, the
//! specification's table, the manifests and the counting sources) and a check
//! that has to fail is run against a temporary copy of the data directory with
//! one thing broken.
//!
//! The expected values are never constants of this file: the specification's
//! table names the versions, the `THIRD-PARTY.md` note pins versions and
//! hashes, `Cargo.lock` carries the crate's checksum, and the files carry their
//! own bytes. The checks compare each with the others. (There is no Nix
//! fixed-output derivation to compare with: the Claude vocabulary is vendored
//! with its pinned hash, which the specification's table records, instead of
//! fetched by the build.)

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::test_log::TestLog;

type Note = BTreeMap<String, BTreeMap<String, String>>;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    manifest_dir()
        .parent()
        .and_then(Path::parent)
        .expect("the crate is at <root>/crates/ah-llm-cost")
        .to_path_buf()
}

fn data_dir() -> PathBuf {
    manifest_dir().join("data/tokenizers")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256_hex(path: &Path) -> String {
    let bytes =
        std::fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    hex_of(&Sha256::digest(bytes))
}

/// The note's sections: `## <name>` then `- key: value` lines.
fn parse_note(text: &str) -> Note {
    let mut note = Note::new();
    let mut section: Option<String> = None;
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("## ") {
            section = Some(name.trim().to_string());
            note.entry(name.trim().to_string()).or_default();
        } else if let (Some(section), Some(entry)) = (&section, line.strip_prefix("- ")) {
            if let Some((key, value)) = entry.split_once(": ") {
                note.get_mut(section)
                    .expect("section exists")
                    .insert(key.trim().to_string(), value.trim().to_string());
            }
        }
    }
    note
}

/// The `version`/`checksum` of package `name` in a `Cargo.lock`.
fn lock_entry(lock: &str, name: &str) -> Option<(String, String)> {
    let mut parts = lock.split("[[package]]");
    parts.next();
    parts.find_map(|block| {
        let field = |key: &str| {
            block
                .lines()
                .find_map(|line| line.strip_prefix(&format!("{key} = \"")))
                .and_then(|rest| rest.strip_suffix('"'))
                .map(str::to_string)
        };
        (field("name").as_deref() == Some(name)).then(|| {
            (
                field("version").unwrap_or_default(),
                field("checksum").unwrap_or_default(),
            )
        })
    })
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current).expect("list a directory").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out
}

/// The paths, relative to the data directory and `/`-separated, that the data
/// directory may hold: `THIRD-PARTY.md` and every section's `file` and
/// comma-separated `license-files` entries.
fn listed_files(note: &Note) -> BTreeSet<String> {
    let mut listed = BTreeSet::from(["THIRD-PARTY.md".to_string()]);
    for entry in note.values() {
        if let Some(file) = entry.get("file") {
            listed.insert(file.trim().to_string());
        }
        if let Some(files) = entry.get("license-files") {
            listed.extend(
                files
                    .split(',')
                    .map(str::trim)
                    .filter(|file| !file.is_empty())
                    .map(str::to_string),
            );
        }
    }
    listed
}

/// `file` relative to `dir`, with `/` between its components on every
/// platform, so it compares with the note's entries.
fn relative_path(dir: &Path, file: &Path) -> String {
    let relative = file.strip_prefix(dir).unwrap_or(file);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// What the check reads besides the data directory.
struct Sources {
    /// `THIRD-PARTY.md`.
    note: String,
    /// The workspace `Cargo.lock`.
    cargo_lock: String,
    /// `specs/LLM-Request-Capture.md`.
    spec: String,
    /// The manifests whose dependencies the gating check reads.
    manifests: Vec<String>,
}

impl Sources {
    fn real() -> Self {
        let root = repo_root();
        Self {
            note: read(&data_dir().join("THIRD-PARTY.md")),
            cargo_lock: read(&root.join("Cargo.lock")),
            spec: read(&root.join("specs/LLM-Request-Capture.md")),
            manifests: [
                "crates/ah-llm-cost/Cargo.toml",
                "crates/llm-api-proxy/Cargo.toml",
            ]
            .iter()
            .map(|path| read(&root.join(path)))
            .collect(),
        }
    }
}

/// Check the data directory `dir` against `sources`; the first violation.
fn check_tokenizer_data(dir: &Path, sources: &Sources) -> Result<(), String> {
    let note = parse_note(&sources.note);
    if note.is_empty() {
        return Err("THIRD-PARTY.md records no tokenizer".into());
    }
    for (name, entry) in &note {
        let kind = entry.get("kind").ok_or_else(|| format!("{name}: no kind"))?;
        // An excluded tokenizer is recorded, not bundled: no licence entry, no file.
        if kind == "excluded" || kind == "not-bundled" {
            continue;
        }
        // Every bundled tokenizer has a licence entry, and its text beside it.
        let license = entry.get("license").ok_or_else(|| format!("{name}: no license entry"))?;
        let files = entry
            .get("license-files")
            .ok_or_else(|| format!("{name}: no license-files entry ({license})"))?;
        for file in files.split(',').map(str::trim) {
            let path = dir.join(file);
            let text = std::fs::read_to_string(&path).map_err(|error| {
                format!("{name}: licence text {} missing: {error}", path.display())
            })?;
            if text.trim().len() < 200 || !text.contains("Permission is hereby granted") {
                return Err(format!("{name}: {} is not a licence text", path.display()));
            }
        }
        if let Some(expected) = entry.get("license-sha256") {
            let first = files.split(',').next().expect("a licence file").trim();
            let actual = sha256_hex(&dir.join(first));
            if &actual != expected {
                return Err(format!(
                    "{name}: licence text hash {actual} is not the pinned {expected}"
                ));
            }
        }
        match kind.as_str() {
            "crate" => {
                let version = entry.get("version").ok_or_else(|| format!("{name}: no version"))?;
                let checksum =
                    entry.get("checksum").ok_or_else(|| format!("{name}: no checksum"))?;
                let (locked, locked_checksum) = lock_entry(&sources.cargo_lock, name)
                    .ok_or_else(|| format!("{name}: not in Cargo.lock"))?;
                if &locked != version || &locked_checksum != checksum {
                    return Err(format!(
                        "{name}: Cargo.lock has {locked} ({locked_checksum}), THIRD-PARTY.md pins {version} ({checksum})"
                    ));
                }
                // The specification's table names the same crate version.
                if !sources.spec.contains(&format!("`{name}` crate {version}")) {
                    return Err(format!(
                        "{name}: the specification's table does not name version {version}"
                    ));
                }
            }
            "file" => {
                let version = entry.get("version").ok_or_else(|| format!("{name}: no version"))?;
                let file = entry.get("file").ok_or_else(|| format!("{name}: no file"))?;
                let pinned = entry.get("sha256").ok_or_else(|| format!("{name}: no sha256"))?;
                let path = dir.join(file);
                if !path.is_file() {
                    return Err(format!("{name}: {} is missing", path.display()));
                }
                let actual = sha256_hex(&path);
                if &actual != pinned {
                    return Err(format!(
                        "{name}: {file} hashes to {actual}, THIRD-PARTY.md pins {pinned}"
                    ));
                }
                // The specification's table names the version and the hashes.
                let source = entry.get("source").map_or("", String::as_str);
                let package = source
                    .split("registry.npmjs.org/")
                    .nth(1)
                    .and_then(|rest| rest.split("/-/").next())
                    .unwrap_or_default();
                if !sources.spec.contains(&format!("`{package}` {version}")) {
                    return Err(format!(
                        "{name}: the specification's table does not name `{package}` {version}"
                    ));
                }
                for (label, hash) in [
                    ("archive-sha256", entry.get("archive-sha256")),
                    ("sha256", Some(pinned)),
                ] {
                    let hash = hash.ok_or_else(|| format!("{name}: no {label}"))?;
                    let short = format!("`{}…{}`", &hash[..8], &hash[hash.len() - 4..]);
                    if !sources.spec.contains(&short) {
                        return Err(format!(
                            "{name}: the specification's table does not carry {label} {short}"
                        ));
                    }
                }
            }
            other => return Err(format!("{name}: unknown kind {other}")),
        }
    }
    // The Gemma gate, by operator decision (2026-11-11): no Gemma tokenizer is
    // bundled, so no Gemma or SentencePiece file is in the data and no
    // SentencePiece reader is a dependency, whatever the note says. Gemini is
    // counted by the scaled estimate.
    for file in files_under(dir) {
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if name == "tokenizer.model"
            || name.ends_with(".spm")
            || name.contains("gemma")
            || name.contains("sentencepiece")
        {
            return Err(format!(
                "no Gemma tokenizer is bundled, but {} is in the build",
                file.display()
            ));
        }
    }
    // The closed set (`specs/LLM-Request-Capture.md` LRC-AREQ4, "Tokenizer
    // sources"): the directory holds `THIRD-PARTY.md` and only the files the
    // note's sections name (`file`, `license-files`), whatever their names. It
    // runs after the Gemma check, which gives the clearer message for a Gemma
    // file.
    let listed = listed_files(&note);
    let mut present: Vec<String> =
        files_under(dir).iter().map(|file| relative_path(dir, file)).collect();
    // `files_under` walks in directory order; sort so the first violation
    // reported does not depend on the filesystem.
    present.sort();
    if let Some(unlisted) = present.iter().find(|file| !listed.contains(file.as_str())) {
        return Err(format!(
            "the tokenizer data directory is a closed set, but {unlisted} is in it and no \
             section of THIRD-PARTY.md names it"
        ));
    }
    for manifest in &sources.manifests {
        let dependencies = manifest.lines().filter(|line| !line.trim_start().starts_with('#'));
        if dependencies.clone().any(|line| {
            let lower = line.to_ascii_lowercase();
            lower.starts_with("sentencepiece")
                || lower.starts_with("tokenizers")
                || lower.contains("gemma")
        }) {
            return Err(
                "no Gemma tokenizer is bundled, but a manifest depends on a SentencePiece reader"
                    .into(),
            );
        }
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create a directory");
    for entry in std::fs::read_dir(from).expect("list a directory").flatten() {
        let path = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &target);
        } else {
            std::fs::copy(&path, &target).expect("copy a file");
        }
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ah-llm-cost-tokenizer-data-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(&data_dir(), &dir);
    dir
}

#[test]
fn tokenizer_data_is_what_the_spec_the_note_the_lock_and_the_files_say() {
    let mut log = TestLog::new("tokenizer_data_is_what_the_spec_records");
    let sources = Sources::real();
    let note = parse_note(&sources.note);
    log.line(format!("sections: {:?}", note.keys().collect::<Vec<_>>()));
    check_tokenizer_data(&data_dir(), &sources).unwrap_or_else(|error| panic!("{error}"));
    // The bundled tokenizers and the excluded Gemma one are all recorded.
    for name in ["tiktoken-rs", "claude-legacy-bpe", "gemma-sentencepiece"] {
        assert!(note.contains_key(name), "{name} is not recorded");
    }
    assert_eq!(note["gemma-sentencepiece"]["kind"], "excluded");
}

#[test]
fn tokenizer_data_the_embedded_vocabulary_is_the_vendored_file() {
    // With the feature the proxy builds with, the bytes in the binary are the
    // bytes whose hash THIRD-PARTY.md pins (the file is not re-read at run
    // time: it is compiled in).
    let note = parse_note(&read(&data_dir().join("THIRD-PARTY.md")));
    let pinned = &note["claude-legacy-bpe"]["sha256"];
    #[cfg(feature = "tokenizer-data")]
    assert_eq!(
        &hex_of(&Sha256::digest(
            crate::tokenizer_data::CLAUDE_LEGACY_BPE_JSON
        )),
        pinned
    );
    #[cfg(not(feature = "tokenizer-data"))]
    assert_eq!(
        &sha256_hex(&data_dir().join("claude-legacy-bpe/claude.json")),
        pinned
    );
    // The embedded note is the file's.
    assert_eq!(
        crate::tokenizer_data::THIRD_PARTY_NOTE,
        read(&data_dir().join("THIRD-PARTY.md"))
    );
}

#[test]
fn tokenizer_data_altering_one_byte_of_a_vendored_encoding_fails_the_hash_check() {
    let mut log = TestLog::new("tokenizer_data_altered_byte");
    let dir = scratch("altered");
    let path = dir.join("claude-legacy-bpe/claude.json");
    let mut bytes = std::fs::read(&path).expect("read the vocabulary");
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x01;
    std::fs::write(&path, bytes).expect("write the altered vocabulary");
    let error =
        check_tokenizer_data(&dir, &Sources::real()).expect_err("an altered byte must be caught");
    log.line(&error);
    assert!(
        error.contains("claude-legacy-bpe") && error.contains("hashes to"),
        "{error}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn tokenizer_data_a_tokenizer_with_no_license_entry_fails_the_license_check() {
    let mut log = TestLog::new("tokenizer_data_no_license");
    // The note drops the licence entry of one tokenizer.
    let mut sources = Sources::real();
    sources.note = sources
        .note
        .lines()
        .filter(|line| !line.starts_with("- license: "))
        .collect::<Vec<_>>()
        .join("\n");
    let error = check_tokenizer_data(&data_dir(), &sources)
        .expect_err("a missing licence entry must be caught");
    log.line(&error);
    assert!(error.contains("no license entry"), "{error}");

    // ... and the licence text is deleted from beside the data.
    let dir = scratch("no-license-text");
    std::fs::remove_file(dir.join("claude-legacy-bpe/LICENSE")).expect("remove the licence text");
    let error = check_tokenizer_data(&dir, &Sources::real())
        .expect_err("a missing licence text must be caught");
    log.line(&error);
    assert!(
        error.contains("licence text") && error.contains("missing"),
        "{error}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn tokenizer_data_a_gemma_tokenizer_in_the_data_directory_fails_the_gating_check() {
    let mut log = TestLog::new("tokenizer_data_gemma_gate");
    let dir = scratch("gemma");
    std::fs::create_dir_all(dir.join("gemma")).expect("create a directory");
    std::fs::write(
        dir.join("gemma/tokenizer.model"),
        b"not really a SentencePiece model",
    )
    .expect("place a Gemma tokenizer");
    let error = check_tokenizer_data(&dir, &Sources::real()).expect_err("the Gemma gate must hold");
    log.line(&error);
    assert!(error.contains("no Gemma tokenizer is bundled"), "{error}");

    // A SentencePiece dependency is as much a violation as the file.
    let mut sources = Sources::real();
    sources.manifests.push("sentencepiece = \"0.1\"\n".to_string());
    let error =
        check_tokenizer_data(&data_dir(), &sources).expect_err("the dependency must be caught");
    log.line(&error);
    assert!(error.contains("SentencePiece reader"), "{error}");
    let _ = std::fs::remove_dir_all(dir);
}

/// The data directory is a closed set (`specs/LLM-Request-Capture.md`
/// "Tokenizer sources"): a file the note does not name fails the build,
/// whatever its name. The file here has a generic name the Gemma file-name
/// check does not match, so only the closed-set check can catch it (the
/// regression test of the defect recorded on 2026-12-06, where the gate
/// accepted such a file).
#[test]
fn tokenizer_data_an_unlisted_file_in_the_data_directory_fails_the_closed_set_check() {
    let mut log = TestLog::new("tokenizer_data_unlisted_file");
    let dir = scratch("unlisted");
    std::fs::create_dir_all(dir.join("assets")).expect("create a directory");
    std::fs::write(
        dir.join("assets/vocab.bin"),
        b"data no section of the note names",
    )
    .expect("place an unlisted file");
    let result = check_tokenizer_data(&dir, &Sources::real());
    let _ = std::fs::remove_dir_all(&dir);
    let error = result.expect_err("an unlisted file must be caught");
    log.line(&error);
    assert!(error.contains("assets/vocab.bin"), "{error}");
}

#[test]
fn tokenizer_data_the_build_contains_no_step_that_downloads_a_tokenizer() {
    let mut log = TestLog::new("tokenizer_data_no_download");
    let root = repo_root();
    // The counting sources, and any build script of the crates that carry the
    // data or count with it, name no way to reach the network.
    let mut scanned = Vec::new();
    let counting_dir = root.join("crates/llm-api-proxy/src/context_breakdown");
    if counting_dir.is_dir() {
        scanned.extend(files_under(&counting_dir));
    }
    for build_script in [
        "crates/ah-llm-cost/build.rs",
        "crates/llm-api-proxy/build.rs",
    ] {
        let path = root.join(build_script);
        if path.is_file() {
            scanned.push(path);
        }
    }
    assert!(
        scanned.iter().any(|path| path.to_string_lossy().contains("tokenizers")),
        "the counting sources are where this test expects them: {scanned:?}"
    );
    let forbidden = [
        "reqwest",
        "ureq",
        "hyper::",
        "TcpStream",
        "UdpSocket",
        "hf_hub",
        "from_pretrained",
        "huggingface",
        "curl",
        "wget",
        "std::process::Command",
        "tokio::process",
    ];
    for path in &scanned {
        let text = read(path);
        // Comments may cite URLs; code may not reach for a network.
        let code: String = text
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for word in forbidden {
            assert!(
                !code.contains(word),
                "{} reaches for `{word}`",
                path.display()
            );
        }
        log.line(format!("scanned {}", path.display()));
    }
}
