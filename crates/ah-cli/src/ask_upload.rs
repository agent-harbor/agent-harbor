// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real file attachments for `ah ask --upload` (Proposed:
//! `specs/CLI/ai-workflow.md` § "Planned Changes: Real File Attachments and
//! Truthful Timeouts for `ah ask`").
//!
//! Everything here runs before any service is contacted, so a request that a
//! service would refuse, clip or silently drop is refused locally with a
//! message naming the file, the service and the limit:
//!
//! - [`inspect_uploads`] checks that each path is a non-empty regular file,
//!   hashes it, and recognises a zip archive by its content (not its
//!   extension), counting the files inside it.
//! - [`check_upload_limits`] holds the set to one service's
//!   [`UploadLimits`] (config values with documented defaults, never
//!   constants here).
//! - [`check_upload_question`] keeps the typed question short enough that an
//!   adapter never turns it into an attachment of its own.
//! - [`verify_attached`] compares what the automation host reports it attached
//!   with what was asked for, so the run's output records exactly what the
//!   reviewer was given.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_config_types::ask::UploadLimits;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Longest question that may be typed alongside `--upload`, in characters.
///
/// Both browser adapters turn a longer message into an attachment of their own
/// (`LARGE_PROMPT_PASTE_THRESHOLD` in
/// `electron-app/src/main/browser-automation/adapters/{chatgpt,gemini}/index.ts`),
/// which would change the set of files the caller asked for.
pub(crate) const MAX_UPLOAD_QUESTION_CHARS: usize = 12_000;

/// The services whose browser adapters can attach files.
pub(crate) const UPLOAD_SERVICES: &[&str] = &["chatgpt", "gemini"];

/// One file `ah ask --upload` will attach, as inspected before submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UploadFile {
    /// Absolute path the automation host reads the bytes from.
    pub(crate) path: PathBuf,
    /// The file name the service shows (the path's last component).
    pub(crate) name: String,
    /// Size in bytes.
    pub(crate) bytes: u64,
    /// Lowercase hex SHA-256 of the content.
    pub(crate) sha256: String,
    /// Files inside the archive, when the content is a zip archive.
    pub(crate) zip_entries: Option<usize>,
}

/// One file the automation host reports it attached, computed from the bytes
/// it sent (the `attachments` of the `submitResearchBrief` response).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AttachedFile {
    pub(crate) name: String,
    pub(crate) bytes: u64,
    pub(crate) sha256: String,
}

impl From<&UploadFile> for AttachedFile {
    fn from(file: &UploadFile) -> Self {
        AttachedFile {
            name: file.name.clone(),
            bytes: file.bytes,
            sha256: file.sha256.clone(),
        }
    }
}

/// A text as a delivery record describes it (`TextDigest` in the adapters'
/// `types.ts`): its length in Unicode code points and the SHA-256 of its UTF-8.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TextDigest {
    pub(crate) chars: u64,
    pub(crate) sha256: String,
}

/// Prompt text an adapter delivered as an attachment of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeliveredBody {
    /// `pasted` (a ChatGPT "Pasted text" attachment) or `review.md` (a file
    /// Gemini was given under that name).
    #[serde(rename = "as")]
    pub(crate) delivered_as: String,
    pub(crate) chars: u64,
    pub(crate) sha256: String,
}

/// What the automation host reports a submit put into the composer, just
/// before sending it (the `researchBriefDelivery` notification).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeliveryRecord {
    #[serde(default)]
    pub(crate) attachments: Vec<AttachedFile>,
    pub(crate) message: TextDigest,
    #[serde(default)]
    pub(crate) body: Option<DeliveredBody>,
}

/// The code-point length and UTF-8 SHA-256 of `text`, as the adapters
/// compute them.
pub(crate) fn text_digest(text: &str) -> TextDigest {
    TextDigest {
        chars: text.chars().count() as u64,
        sha256: hex::encode(Sha256::digest(text.as_bytes())),
    }
}

/// Where `ah ask` writes its delivery record: the submission, delivery and
/// outcome lines.
///
/// Every line goes to the log (`info!`, so the log file carries it at `-v`),
/// and, when `ah ask -v` ran, also to stderr as plain text. One definition
/// serves both, so the two can never disagree, and a harness that captures a
/// run's stderr has the record without reading the shared log file.
#[derive(Clone, Default)]
pub(crate) struct DeliveryLog {
    /// The copy of each line for the terminal; `None` when `-v` was not given.
    terminal: Option<Arc<Mutex<dyn Write + Send>>>,
}

impl std::fmt::Debug for DeliveryLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeliveryLog")
            .field("terminal", &self.terminal.is_some())
            .finish()
    }
}

impl DeliveryLog {
    /// The log of an `ah ask` run: lines also go to stderr when `verbose`.
    pub(crate) fn for_run(verbose: bool) -> Self {
        if verbose {
            Self::copying_to(std::io::stderr())
        } else {
            Self::default()
        }
    }

    /// A log that copies every line to `writer` (stderr for `-v`; a buffer in
    /// tests).
    pub(crate) fn copying_to(writer: impl Write + Send + 'static) -> Self {
        DeliveryLog {
            terminal: Some(Arc::new(Mutex::new(writer))),
        }
    }

    /// Record one line. A failed terminal write is ignored: the record
    /// cannot be allowed to fail the run it describes, and the log has it.
    pub(crate) fn line(&self, line: &str) {
        tracing::info!("{line}");
        if let Some(terminal) = &self.terminal {
            if let Ok(mut terminal) = terminal.lock() {
                let _ = writeln!(terminal, "{line}");
            }
        }
    }

    /// Record each of `lines`, in order.
    pub(crate) fn lines(&self, lines: impl IntoIterator<Item = String>) {
        for line in lines {
            self.line(&line);
        }
    }
}

/// The `-v` lines `ah ask` logs before it contacts `service`: the prompt it
/// sends and every file it asks to attach. They are logged before the submit
/// so that a run which then fails still records what it tried to send.
pub(crate) fn submission_log_lines(
    service: &str,
    prompt: &str,
    uploads: &[UploadFile],
) -> Vec<String> {
    let prompt = text_digest(prompt);
    let mut lines = vec![format!(
        "ask [{service}] submitting: prompt {} chars, sha256 {}",
        prompt.chars, prompt.sha256
    )];
    lines.extend(uploads.iter().map(|file| {
        format!(
            "ask [{service}] submitting: upload {} ({} bytes, sha256 {})",
            file.name, file.bytes, file.sha256
        )
    }));
    lines
}

/// The `-v` lines for what the host reports it put into `service`'s composer:
/// one per attached file, the typed message, and a line saying whether any
/// prompt text was pasted or sent as `review.md` instead of typed.
pub(crate) fn delivery_log_lines(service: &str, record: &DeliveryRecord) -> Vec<String> {
    let mut lines: Vec<String> = record
        .attachments
        .iter()
        .map(|file| {
            format!(
                "ask [{service}] delivered: attachment {} ({} bytes, sha256 {})",
                file.name, file.bytes, file.sha256
            )
        })
        .collect();
    lines.push(format!(
        "ask [{service}] delivered: typed message {} chars, sha256 {}",
        record.message.chars, record.message.sha256
    ));
    lines.push(match &record.body {
        Some(body) if body.delivered_as == "pasted" => format!(
            "ask [{service}] delivered: PASTED prompt text as a \"Pasted text\" attachment, {} \
             chars, sha256 {}",
            body.chars, body.sha256
        ),
        Some(body) if body.delivered_as == "review.md" => format!(
            "ask [{service}] delivered: prompt text SENT AS review.md, {} chars, sha256 {}",
            body.chars, body.sha256
        ),
        Some(body) => format!(
            "ask [{service}] delivered: prompt text sent as {:?}, {} chars, sha256 {}",
            body.delivered_as, body.chars, body.sha256
        ),
        None => format!("ask [{service}] delivered: whole prompt typed; nothing pasted"),
    });
    lines
}

/// The last line of a provider's record: how its run ended, and after how
/// many seconds of wall-clock time. `ah ask` writes exactly one per provider
/// at the end of every run, because a `delivered` line says only what was
/// placed in the composer, before the send; this line says whether an answer
/// came back. A failure names its first line of error text.
pub(crate) fn outcome_line(
    provider: &str,
    error: Option<&str>,
    elapsed: std::time::Duration,
) -> String {
    let seconds = elapsed.as_secs_f64();
    match error {
        None => format!("ask [{provider}] outcome: answered after {seconds:.1} s"),
        Some(error) => {
            let kind = if is_timeout(error) {
                "timed out"
            } else {
                "failed"
            };
            let first_line = error.lines().next().unwrap_or_default().trim();
            format!("ask [{provider}] outcome: {kind} after {seconds:.1} s: {first_line}")
        }
    }
}

/// Whether a provider's error text reports a timeout: an adapter's
/// `errorCode: "Timeout"` (carried in the RPC error's details), the client's
/// own deadline, or the host's session timeout.
fn is_timeout(error: &str) -> bool {
    error.contains("\"errorCode\":\"Timeout\"")
        || error.contains("Timeout waiting for response")
        || error.contains("timed out")
}

/// Inspect every `--upload` path: an existing, non-empty regular file
/// (symbolic links are followed), with a unique file name.
///
/// # Errors
///
/// A message naming the path when it is missing, not a regular file (a
/// directory, a device, a socket), empty or unreadable, when two paths share a
/// file name (the service would show two indistinguishable attachments), or
/// when a zip archive's directory cannot be read.
pub(crate) fn inspect_uploads(paths: &[PathBuf]) -> Result<Vec<UploadFile>> {
    let mut files: Vec<UploadFile> = Vec::with_capacity(paths.len());
    for path in paths {
        let file = inspect_upload(path)?;
        if let Some(other) = files.iter().find(|f| f.name == file.name) {
            bail!(
                "--upload {} and --upload {} have the same file name {:?}; the service would show \
                 two attachments it cannot tell apart. Rename one.",
                other.path.display(),
                file.path.display(),
                file.name
            );
        }
        files.push(file);
    }
    Ok(files)
}

fn inspect_upload(path: &Path) -> Result<UploadFile> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("--upload {}: cannot read the file", path.display()))?;
    if metadata.is_dir() {
        bail!(
            "--upload {} is a directory; attach its files one by one, or pack them into a zip",
            path.display()
        );
    }
    if !metadata.is_file() {
        bail!("--upload {} is not a regular file", path.display());
    }
    if metadata.len() == 0 {
        bail!("--upload {} is empty", path.display());
    }
    let absolute = std::fs::canonicalize(path)
        .with_context(|| format!("--upload {}: cannot resolve the path", path.display()))?;
    // The service shows the name the caller gave (a symbolic link's own
    // name), while the host reads the bytes from the resolved target.
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .with_context(|| format!("--upload {}: the file name is not UTF-8", path.display()))?;

    let mut file = File::open(&absolute)
        .with_context(|| format!("--upload {}: cannot open the file", path.display()))?;
    let (bytes, sha256, starts_like_zip) = hash_file(&mut file)
        .with_context(|| format!("--upload {}: cannot read the file", path.display()))?;
    let zip_entries = if starts_like_zip {
        match zip_file_entry_count(&mut file) {
            Ok(count) => Some(count),
            Err(error) if error.is::<Zip64Unsupported>() => bail!(
                "--upload {} is a Zip64 archive, which --upload does not support: its files \
                 cannot be counted against the service's limits. Repack it as a plain zip, or \
                 attach the files separately.",
                path.display()
            ),
            Err(error) => {
                return Err(error.context(format!(
                    "--upload {} looks like a zip archive, but its directory cannot be read",
                    path.display()
                )));
            }
        }
    } else {
        None
    };
    Ok(UploadFile {
        path: absolute,
        name,
        bytes,
        sha256,
        zip_entries,
    })
}

/// Stream `file` through SHA-256. Returns its size, the hex digest, and
/// whether it begins with a zip local-file or empty-archive signature.
fn hash_file(file: &mut File) -> std::io::Result<(u64, String, bool)> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut total: u64 = 0;
    let mut head: Vec<u8> = Vec::with_capacity(4);
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        if head.len() < 4 {
            let need = (4 - head.len()).min(read);
            head.extend_from_slice(&buffer[..need]);
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    // https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT
    // § 4.3.7 (local file header) and § 4.3.16 (end of central directory).
    let starts_like_zip = head == b"PK\x03\x04" || head == b"PK\x05\x06";
    Ok((total, hex::encode(hasher.finalize()), starts_like_zip))
}

/// A Zip64 archive (APPNOTE.TXT § 4.3.14), which the entry count refuses.
#[derive(Debug)]
struct Zip64Unsupported;

impl std::fmt::Display for Zip64Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a Zip64 archive, whose entries this check does not count")
    }
}

impl std::error::Error for Zip64Unsupported {}

/// The number of files (entries whose name does not end in `/`) a zip
/// archive's central directory lists.
///
/// Reads the end-of-central-directory record (APPNOTE.TXT § 4.3.16) from the
/// last 64 KiB + 22 bytes, then walks the central directory headers
/// (§ 4.3.12). A Zip64 archive (§ 4.3.14) is refused rather than guessed at.
fn zip_file_entry_count<R: Read + Seek>(reader: &mut R) -> Result<usize> {
    const EOCD_SIGNATURE: &[u8; 4] = b"PK\x05\x06";
    const CENTRAL_SIGNATURE: &[u8; 4] = b"PK\x01\x02";
    const EOCD_MIN: u64 = 22;
    const MAX_COMMENT: u64 = 0xFFFF;

    let len = reader.seek(SeekFrom::End(0))?;
    if len < EOCD_MIN {
        bail!("too short to hold an end-of-central-directory record");
    }
    let tail_len = len.min(EOCD_MIN + MAX_COMMENT);
    reader.seek(SeekFrom::Start(len - tail_len))?;
    let mut tail = vec![0u8; tail_len as usize];
    reader.read_exact(&mut tail)?;
    let eocd_at = (0..=tail.len() - EOCD_MIN as usize)
        .rev()
        .find(|&i| &tail[i..i + 4] == EOCD_SIGNATURE)
        .context("no end-of-central-directory record")?;
    let eocd = &tail[eocd_at..];
    let le16 = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
    let le32 = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let total_entries = le16(eocd, 10);
    let directory_size = le32(eocd, 12);
    let directory_offset = le32(eocd, 16);
    // A Zip64 archive saturates these fields (§ 4.4.1.4) or puts a Zip64
    // end-of-central-directory locator (§ 4.3.15, 20 bytes) right before the
    // record.
    let zip64_locator = eocd_at >= 20 && &tail[eocd_at - 20..eocd_at - 16] == b"PK\x06\x07";
    if zip64_locator
        || total_entries == 0xFFFF
        || directory_size == 0xFFFF_FFFF
        || directory_offset == 0xFFFF_FFFF
    {
        return Err(Zip64Unsupported.into());
    }
    if u64::from(directory_offset) + u64::from(directory_size) > len {
        bail!("the central directory lies outside the file");
    }
    reader.seek(SeekFrom::Start(u64::from(directory_offset)))?;
    let mut directory = vec![0u8; directory_size as usize];
    reader.read_exact(&mut directory)?;

    let mut files = 0usize;
    let mut at = 0usize;
    for _ in 0..total_entries {
        if at + 46 > directory.len() || &directory[at..at + 4] != CENTRAL_SIGNATURE {
            bail!("a central directory header is malformed");
        }
        let name_len = le16(&directory, at + 28) as usize;
        let extra_len = le16(&directory, at + 30) as usize;
        let comment_len = le16(&directory, at + 32) as usize;
        let name_end = at + 46 + name_len;
        if name_end > directory.len() {
            bail!("a central directory file name runs past the directory");
        }
        if !directory[at + 46..name_end].ends_with(b"/") {
            files += 1;
        }
        at = name_end + extra_len + comment_len;
    }
    Ok(files)
}

/// Hold `files` to `service`'s limits.
///
/// # Errors
///
/// A message naming the service, the limit, its config key and the file when a
/// count or size limit would be exceeded, or when a zip archive is refused.
pub(crate) fn check_upload_limits(
    service: &str,
    files: &[UploadFile],
    limits: &UploadLimits,
) -> Result<()> {
    let key = |name: &str| format!("[ask.upload-limits.{service}] {name}");
    if let Some(max) = limits.max_files {
        if files.len() > max {
            bail!(
                "{service} takes at most {max} attached files per message ({}); {} were given",
                key("max-files"),
                files.len()
            );
        }
    }
    let mut total: u64 = 0;
    for file in files {
        if let Some(max) = limits.max_file_bytes {
            if file.bytes > max {
                bail!(
                    "--upload {} is {} bytes; {service} takes at most {max} bytes per file ({})",
                    file.path.display(),
                    file.bytes,
                    key("max-file-bytes")
                );
            }
        }
        if let Some(entries) = file.zip_entries {
            if limits.accept_zip != Some(true) {
                bail!(
                    "--upload {} is a zip archive, and {service} is not configured to take one \
                     ({} is false). Attach the files separately, or set it to true to try.",
                    file.path.display(),
                    key("accept-zip")
                );
            }
            if let Some(max) = limits.max_zip_entries {
                if entries > max {
                    bail!(
                        "--upload {} holds {entries} files; {service} takes a zip of at most {max} \
                         files ({})",
                        file.path.display(),
                        key("max-zip-entries")
                    );
                }
            }
        }
        total = total.saturating_add(file.bytes);
    }
    if let Some(max) = limits.max_total_bytes {
        if total > max {
            bail!(
                "the attached files total {total} bytes; {service} takes at most {max} bytes per \
                 message ({})",
                key("max-total-bytes")
            );
        }
    }
    Ok(())
}

/// Refuse a question too long to be typed as the message next to uploads.
///
/// # Errors
///
/// When `question` is longer than [`MAX_UPLOAD_QUESTION_CHARS`] characters.
pub(crate) fn check_upload_question(question: &str) -> Result<()> {
    let chars = question.trim().chars().count();
    if chars > MAX_UPLOAD_QUESTION_CHARS {
        bail!(
            "with --upload the question is typed as the message and may be at most \
             {MAX_UPLOAD_QUESTION_CHARS} characters; it is {chars}. Put the long text in a file \
             and --upload it."
        );
    }
    Ok(())
}

/// Check that the host attached exactly the files that were asked for, in
/// order, with the same sizes and digests.
///
/// # Errors
///
/// A message listing both sides when they differ in any way.
pub(crate) fn verify_attached(
    service: &str,
    sent: &[UploadFile],
    attached: &[AttachedFile],
) -> Result<()> {
    let expected: Vec<AttachedFile> = sent.iter().map(AttachedFile::from).collect();
    if expected != attached {
        bail!(
            "{service}: the automation host reported attaching {attached:?}, but {expected:?} was \
             asked for; the answer cannot be tied to what the reviewer was given"
        );
    }
    Ok(())
}

/// One stderr line per attached file, so a text-mode run records what the
/// reviewer was given.
pub(crate) fn attached_lines(service: &str, files: &[UploadFile]) -> Vec<String> {
    files
        .iter()
        .map(|f| {
            format!(
                "Attached [{service}]: {} ({} bytes, sha256 {})",
                f.name, f.bytes, f.sha256
            )
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// A cloneable in-memory writer: what a test reads back as "stderr" or
    /// as the log file.
    #[derive(Clone, Default)]
    pub(crate) struct SharedBuffer(pub(crate) Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBuffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("buffer lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl SharedBuffer {
        pub(crate) fn text(&self) -> String {
            String::from_utf8(self.0.lock().expect("buffer lock").clone()).expect("utf-8")
        }
    }

    /// One outcome per run: answered, timed out (however the timeout was
    /// reported) or failed, with the elapsed seconds.
    #[test]
    fn the_outcome_line_says_how_the_run_ended() {
        let elapsed = std::time::Duration::from_millis(12_340);
        assert_eq!(
            outcome_line("gemini", None, elapsed),
            "ask [gemini] outcome: answered after 12.3 s"
        );
        assert_eq!(
            outcome_line(
                "chatgpt",
                Some(
                    "RPC error (code -32003): Streaming failed: no answer\n\
                     Details: {\"errorCode\":\"Timeout\",\"recoverable\":false}"
                ),
                elapsed
            ),
            "ask [chatgpt] outcome: timed out after 12.3 s: RPC error (code -32003): Streaming \
             failed: no answer"
        );
        assert!(
            outcome_line(
                "gemini",
                Some("Timeout waiting for response from chat service."),
                elapsed
            )
            .starts_with("ask [gemini] outcome: timed out after 12.3 s: ")
        );
        assert_eq!(
            outcome_line(
                "gemini",
                Some(
                    "RPC error (code -32003): Streaming failed: x\nDetails: {\"errorCode\":\"RATE_LIMIT\"}"
                ),
                elapsed
            ),
            "ask [gemini] outcome: failed after 12.3 s: RPC error (code -32003): Streaming failed: x"
        );
    }

    /// At `-v` each line reaches stderr exactly once, as plain text, and the
    /// log as well; without `-v` only the log has it.
    #[test]
    fn a_delivery_line_goes_to_the_log_and_at_verbose_to_stderr() {
        let log = SharedBuffer::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer({
                let log = log.clone();
                move || log.clone()
            })
            .finish();
        let terminal = SharedBuffer::default();
        tracing::subscriber::with_default(subscriber, || {
            DeliveryLog::copying_to(terminal.clone())
                .line("ask [gemini] delivered: whole prompt typed; nothing pasted");
            DeliveryLog::for_run(false).line("ask [chatgpt] outcome: answered after 1 s");
        });
        assert_eq!(
            terminal.text(),
            "ask [gemini] delivered: whole prompt typed; nothing pasted\n"
        );
        let log = log.text();
        assert!(
            log.contains("ask [gemini] delivered: whole prompt typed"),
            "{log}"
        );
        assert!(
            log.contains("ask [chatgpt] outcome: answered after 1 s"),
            "{log}"
        );
    }

    /// A stored (uncompressed) zip archive of `entries`, written to the
    /// layout of APPNOTE.TXT §§ 4.3.7, 4.3.12 and 4.3.16. CRCs are left zero:
    /// the count reads only the directory.
    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let offset = out.len() as u32;
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // version, flags, method, time, date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);

            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // made by, needed, flags, method, time, date
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // extra, comment, disk, int attr (2 each), ext attr (4)
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let directory_offset = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&directory_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn gemini() -> UploadLimits {
        UploadLimits::builtin_for("gemini").unwrap()
    }

    fn chatgpt() -> UploadLimits {
        UploadLimits::builtin_for("chatgpt").unwrap()
    }

    #[test]
    fn the_submission_lines_name_the_prompt_and_every_upload() {
        let file = upload("a.md", 3, None);
        let lines = submission_log_lines("gemini", "héllo", &[file]);
        assert_eq!(
            lines,
            vec![
                format!(
                    "ask [gemini] submitting: prompt 5 chars, sha256 {}",
                    hex::encode(Sha256::digest("héllo".as_bytes()))
                ),
                "ask [gemini] submitting: upload a.md (3 bytes, sha256 00)".to_string(),
            ]
        );
    }

    #[test]
    fn the_delivery_lines_mark_pasted_and_review_md_text() {
        let record: DeliveryRecord = serde_json::from_value(serde_json::json!({
            "attachments": [{"name": "a.md", "bytes": 3, "sha256": "ab"}],
            "message": {"chars": 26, "sha256": "cd"},
        }))
        .unwrap();
        assert_eq!(
            delivery_log_lines("chatgpt", &record),
            vec![
                "ask [chatgpt] delivered: attachment a.md (3 bytes, sha256 ab)",
                "ask [chatgpt] delivered: typed message 26 chars, sha256 cd",
                "ask [chatgpt] delivered: whole prompt typed; nothing pasted",
            ]
        );
        let pasted: DeliveryRecord = serde_json::from_value(serde_json::json!({
            "attachments": [],
            "message": {"chars": 5, "sha256": "cd"},
            "body": {"as": "pasted", "chars": 20000, "sha256": "ef"},
        }))
        .unwrap();
        let lines = delivery_log_lines("chatgpt", &pasted);
        assert_eq!(lines.len(), 2);
        assert!(
            lines[1].contains("PASTED prompt text") && lines[1].contains("20000 chars, sha256 ef")
        );
        let file: DeliveryRecord = serde_json::from_value(serde_json::json!({
            "message": {"chars": 5, "sha256": "cd"},
            "body": {"as": "review.md", "chars": 20000, "sha256": "ef"},
        }))
        .unwrap();
        assert!(delivery_log_lines("gemini", &file)[1].contains("SENT AS review.md"));
    }

    #[test]
    fn a_regular_file_is_inspected_with_its_name_size_and_digest() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "spec.md", b"hello");
        let files = inspect_uploads(&[path]).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "spec.md");
        assert_eq!(files[0].bytes, 5);
        // sha256("hello")
        assert_eq!(
            files[0].sha256,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(files[0].zip_entries, None);
        assert!(files[0].path.is_absolute());
    }

    #[test]
    fn a_directory_a_missing_path_and_an_empty_file_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let directory = inspect_uploads(&[dir.path().to_path_buf()]).unwrap_err().to_string();
        assert!(directory.contains("is a directory"), "{directory}");
        let missing = inspect_uploads(&[dir.path().join("absent.md")]).unwrap_err().to_string();
        assert!(missing.contains("cannot read the file"), "{missing}");
        let empty = write(dir.path(), "empty.md", b"");
        let empty = inspect_uploads(&[empty]).unwrap_err().to_string();
        assert!(empty.contains("is empty"), "{empty}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_attaches_the_target_bytes_under_the_name_given() {
        let dir = tempfile::tempdir().unwrap();
        let target = write(dir.path(), "real.md", b"text");
        let link = dir.path().join("link.md");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let files = inspect_uploads(&[link]).unwrap();
        // "Under its own file name": the name the caller gave, not the target's.
        assert_eq!(files[0].name, "link.md");
        assert_eq!(files[0].bytes, 4);
        // The host reads the target.
        assert_eq!(files[0].path, std::fs::canonicalize(&target).unwrap());
    }

    #[test]
    fn two_files_with_one_name_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::create_dir(dir.path().join("b")).unwrap();
        let first = write(&dir.path().join("a"), "x.md", b"1");
        let second = write(&dir.path().join("b"), "x.md", b"2");
        let error = inspect_uploads(&[first, second]).unwrap_err().to_string();
        assert!(error.contains("same file name"), "{error}");
    }

    #[test]
    fn a_zip_is_recognised_by_content_and_its_files_counted() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = zip_bytes(&[("a.md", b"A"), ("docs/", b""), ("docs/b.md", b"BB")]);
        // The extension says nothing: the content decides.
        let path = write(dir.path(), "bundle.bin", &bytes);
        let files = inspect_uploads(&[path]).unwrap();
        assert_eq!(files[0].zip_entries, Some(2));
        let plain = write(dir.path(), "notes.zip", b"not an archive");
        assert_eq!(inspect_uploads(&[plain]).unwrap()[0].zip_entries, None);
    }

    /// An archive written by a real zip writer, not by [`zip_bytes`], so the
    /// count is checked against more than this module's own reading of the
    /// format: Python 3 `zipfile` with a stored `a.md`, a `docs/` directory
    /// entry, a deflated `docs/b.md`, and an archive comment.
    const PYTHON_ZIPFILE_ARCHIVE: &[u8] = &[
        0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x72, 0x38, 0x7a, 0x5d, 0x8b,
        0x9e, 0xd9, 0xd3, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
        0x61, 0x2e, 0x6d, 0x64, 0x41, 0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x21, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x05, 0x00, 0x00, 0x00, 0x64, 0x6f, 0x63, 0x73, 0x2f, 0x50, 0x4b, 0x03, 0x04, 0x14,
        0x00, 0x00, 0x00, 0x08, 0x00, 0x72, 0x38, 0x7a, 0x5d, 0xe5, 0x6e, 0x05, 0x25, 0x06, 0x00,
        0x00, 0x00, 0x50, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x64, 0x6f, 0x63, 0x73, 0x2f,
        0x62, 0x2e, 0x6d, 0x64, 0x73, 0x72, 0xa2, 0x2e, 0x00, 0x00, 0x50, 0x4b, 0x01, 0x02, 0x14,
        0x03, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x72, 0x38, 0x7a, 0x5d, 0x8b, 0x9e, 0xd9, 0xd3,
        0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x01, 0x00, 0x00, 0x00, 0x00, 0x61, 0x2e, 0x6d, 0x64,
        0x50, 0x4b, 0x01, 0x02, 0x14, 0x03, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x01, 0x23, 0x00, 0x00,
        0x00, 0x64, 0x6f, 0x63, 0x73, 0x2f, 0x50, 0x4b, 0x01, 0x02, 0x14, 0x03, 0x14, 0x00, 0x00,
        0x00, 0x08, 0x00, 0x72, 0x38, 0x7a, 0x5d, 0xe5, 0x6e, 0x05, 0x25, 0x06, 0x00, 0x00, 0x00,
        0x50, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x80, 0x01, 0x46, 0x00, 0x00, 0x00, 0x64, 0x6f, 0x63, 0x73, 0x2f, 0x62, 0x2e, 0x6d,
        0x64, 0x50, 0x4b, 0x05, 0x06, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x03, 0x00, 0x9c, 0x00,
        0x00, 0x00, 0x73, 0x00, 0x00, 0x00, 0x19, 0x00, 0x77, 0x72, 0x69, 0x74, 0x74, 0x65, 0x6e,
        0x20, 0x62, 0x79, 0x20, 0x70, 0x79, 0x74, 0x68, 0x6f, 0x6e, 0x20, 0x7a, 0x69, 0x70, 0x66,
        0x69, 0x6c, 0x65,
    ];

    #[test]
    fn an_archive_from_a_real_zip_writer_is_counted() {
        let mut reader = Cursor::new(PYTHON_ZIPFILE_ARCHIVE.to_vec());
        assert_eq!(zip_file_entry_count(&mut reader).unwrap(), 2);
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "python.zip", PYTHON_ZIPFILE_ARCHIVE);
        assert_eq!(inspect_uploads(&[path]).unwrap()[0].zip_entries, Some(2));
    }

    #[test]
    fn a_zip64_archive_is_refused_as_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        // Saturated entry counts in the end-of-central-directory record.
        let mut saturated = zip_bytes(&[("a.md", b"A")]);
        let eocd = saturated.len() - 22;
        saturated[eocd + 8..eocd + 12].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        // A Zip64 end-of-central-directory locator right before the record.
        let mut located = zip_bytes(&[("a.md", b"A")]);
        let eocd = located.len() - 22;
        let mut locator = b"PK\x06\x07".to_vec();
        locator.extend_from_slice(&[0u8; 16]);
        located.splice(eocd..eocd, locator);
        for (name, bytes) in [("saturated.zip", saturated), ("located.zip", located)] {
            let path = write(dir.path(), name, &bytes);
            let error = format!("{:#}", inspect_uploads(&[path]).unwrap_err());
            assert!(
                error.contains("is a Zip64 archive, which --upload does not support"),
                "{error}"
            );
            assert!(!error.contains("cannot be read"), "{error}");
        }
    }

    #[test]
    fn a_truncated_zip_is_refused_rather_than_counted() {
        let mut bytes = zip_bytes(&[("a.md", b"A")]);
        bytes.truncate(bytes.len() - 10);
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "broken.zip", &bytes);
        let error = format!("{:#}", inspect_uploads(&[path]).unwrap_err());
        assert!(error.contains("directory cannot be read"), "{error}");
        assert!(zip_file_entry_count(&mut Cursor::new(b"PK\x03\x04".to_vec())).is_err());
    }

    fn upload(name: &str, bytes: u64, zip_entries: Option<usize>) -> UploadFile {
        UploadFile {
            path: PathBuf::from(format!("/tmp/{name}")),
            name: name.to_string(),
            bytes,
            sha256: "00".to_string(),
            zip_entries,
        }
    }

    #[test]
    fn files_within_the_limits_pass() {
        let files: Vec<_> = (0..10).map(|i| upload(&format!("{i}.md"), 1000, None)).collect();
        check_upload_limits("gemini", &files, &gemini()).unwrap();
        check_upload_limits("gemini", &[upload("b.zip", 10, Some(10))], &gemini()).unwrap();
    }

    #[test]
    fn one_file_over_the_count_is_refused_with_its_config_key() {
        let files: Vec<_> = (0..11).map(|i| upload(&format!("{i}.md"), 1, None)).collect();
        let error = check_upload_limits("gemini", &files, &gemini()).unwrap_err().to_string();
        assert!(error.contains("at most 10 attached files"), "{error}");
        assert!(
            error.contains("[ask.upload-limits.gemini] max-files"),
            "{error}"
        );
    }

    #[test]
    fn one_byte_over_the_file_size_is_refused() {
        let error =
            check_upload_limits("gemini", &[upload("big.md", 100_000_001, None)], &gemini())
                .unwrap_err()
                .to_string();
        assert!(error.contains("max-file-bytes"), "{error}");
        check_upload_limits("gemini", &[upload("big.md", 100_000_000, None)], &gemini()).unwrap();
    }

    #[test]
    fn the_total_is_held_to_max_total_bytes_when_configured() {
        let limits = UploadLimits {
            max_total_bytes: Some(10),
            ..gemini()
        };
        let files = [upload("a.md", 6, None), upload("b.md", 5, None)];
        let error = check_upload_limits("gemini", &files, &limits).unwrap_err().to_string();
        assert!(error.contains("total 11 bytes"), "{error}");
    }

    #[test]
    fn a_zip_is_refused_where_accept_zip_is_false_and_over_its_entry_count() {
        let error = check_upload_limits("chatgpt", &[upload("b.zip", 10, Some(1))], &chatgpt())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("[ask.upload-limits.chatgpt] accept-zip"),
            "{error}"
        );
        let error = check_upload_limits("gemini", &[upload("b.zip", 10, Some(11))], &gemini())
            .unwrap_err()
            .to_string();
        assert!(error.contains("max-zip-entries"), "{error}");
    }

    #[test]
    fn the_question_limit_counts_code_points_of_the_trimmed_text() {
        // 12,000 emoji: 24,000 UTF-16 units, 12,000 code points, plus the
        // whitespace that is trimmed off before the question is sent.
        let emoji = "\u{1F600}".repeat(MAX_UPLOAD_QUESTION_CHARS);
        check_upload_question(&format!("  {emoji}\n")).unwrap();
        let over = check_upload_question(&format!("{emoji}x")).unwrap_err().to_string();
        assert!(over.contains("it is 12001"), "{over}");
    }

    #[test]
    fn a_question_longer_than_the_paste_threshold_is_refused() {
        check_upload_question(&"q".repeat(MAX_UPLOAD_QUESTION_CHARS)).unwrap();
        let error = check_upload_question(&"q".repeat(MAX_UPLOAD_QUESTION_CHARS + 1)).unwrap_err();
        assert!(error.to_string().contains("--upload it"), "{error}");
    }

    #[test]
    fn an_attachment_report_that_differs_from_the_request_is_refused() {
        let sent = [upload("a.md", 3, None), upload("b.md", 4, None)];
        let same: Vec<AttachedFile> = sent.iter().map(AttachedFile::from).collect();
        verify_attached("gemini", &sent, &same).unwrap();
        // A dropped file, a changed size and a reordering are each refused.
        assert!(verify_attached("gemini", &sent, &same[..1]).is_err());
        let mut resized = same.clone();
        resized[1].bytes = 5;
        assert!(verify_attached("gemini", &sent, &resized).is_err());
        let reversed: Vec<_> = same.iter().rev().cloned().collect();
        assert!(verify_attached("gemini", &sent, &reversed).is_err());
    }
}
