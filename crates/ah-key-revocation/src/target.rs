// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The target's fetcher: each authority's signed list into `sshd`'s one
//! `RevokedKeys` file.
//!
//! For every configured authority it fetches the list, checks the signature
//! against that authority's own list key, checks that the list names that
//! authority and its CA, and accepts it only with a version above the last
//! good one. The last good list of each authority is kept in the state
//! directory. Whenever one changes, the revocation file is built anew from
//! all of them, each entry applied under the CA it names (`ssh-keygen -k
//! -s`), which must be one of the configured authorities' CAs, read back by
//! `ssh-keygen`, and only then renamed over the old one.
//!
//! So a list one authority signs cannot lift the other's revocations, which
//! are rebuilt from the other's own last good list. It may revoke the other's
//! certificates too, naming them by that one's CA: a block then works while
//! the other authority can't be reached. A list with a line the target does
//! not know is refused whole, and [`Target::health`] says so until a good
//! list comes. And a damaged, empty, older or missing answer
//! changes nothing: `sshd` refuses every key when it cannot read
//! `RevokedKeys`, so the file it reads is only ever replaced whole by one
//! that reads.

use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use ah_process_output::{ReliableOutput as _, ReliableWaitWithOutput as _};
use serde::Deserialize;

use crate::list::{self, RevocationList, SIGNATURE_NAMESPACE};

/// The file of the CAs `sshd` trusts for the target's account, in the state
/// directory ([`Target::trusted_ca_file`]).
pub const TRUSTED_CA_FILE: &str = "trusted-user-ca-keys.pub";

/// Where the NixOS module puts the fetcher's configuration, for readers
/// such as `ah health`.
pub const DEFAULT_CONFIG: &str = "/etc/ah-key-broker/revocation-target.toml";

/// How old the last good list, or the last fetch that succeeded, may be
/// before [`Target::health`] warns. An authority re-issues its list every 15
/// minutes even when nothing changed, so a list older than this means the
/// published copy is stale or its authority stopped writing it, and a newer
/// list, a block included, may be hidden.
pub const STALE_AFTER_SECONDS: u64 = 60 * 60;

/// One authority whose list the target follows.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityConfig {
    /// Its name, as its list names it.
    pub name: String,
    /// Where its signed list is published: `http://`, `https://` or
    /// `file://`.
    pub url: String,
    /// Its user CA's public key file (the one `TrustedUserCAKeys` lists).
    pub ca_key: PathBuf,
    /// The public key that signs its lists and nothing else, as
    /// `<type> <base64>`; or
    #[serde(default)]
    pub list_key: Option<String>,
    /// a file holding it (an OpenSSH public key file). Exactly one of the
    /// two is given.
    #[serde(default)]
    pub list_key_file: Option<PathBuf>,
}

/// `<type> <base64>` with nothing that could change an `allowed_signers`
/// line.
fn plain_public_key(text: &str) -> Option<String> {
    let fields: Vec<&str> = text.split_whitespace().take(2).collect();
    let plain = |field: &str| {
        !field.is_empty()
            && field
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/=-@.".contains(&byte))
    };
    (fields.len() == 2 && fields.iter().all(|field| plain(field))).then(|| fields.join(" "))
}

impl AuthorityConfig {
    /// The list key, read from its file if it is given as one.
    fn list_key(&self) -> Result<String, String> {
        let text = match (&self.list_key, &self.list_key_file) {
            (Some(key), None) => key.clone(),
            (None, Some(file)) => fs::read_to_string(file)
                .map_err(|error| format!("cannot read the list key {}: {error}", file.display()))?,
            _ => {
                return Err(format!(
                    "authority {} needs list_key or list_key_file",
                    self.name
                ));
            }
        };
        plain_public_key(&text)
            .ok_or_else(|| format!("the list key of {} is not `<type> <base64>`", self.name))
    }
}

/// The fetcher's configuration.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetConfig {
    /// Where the last good list of each authority is kept.
    pub state_dir: PathBuf,
    /// The file `sshd` names as `RevokedKeys`.
    pub revoked_keys: PathBuf,
    /// The `ssh-keygen` to build and read revocation files with.
    pub ssh_keygen: PathBuf,
    /// The authorities, at least one.
    #[serde(rename = "authority")]
    pub authorities: Vec<AuthorityConfig>,
    /// The `journalctl` that shows `sshd`'s logins, for ending the
    /// connections a list names ([`crate::connections`]); `/usr/bin/journalctl`
    /// when not given.
    #[serde(default)]
    pub journalctl: Option<PathBuf>,
    /// The `systemctl` that names a unit's main process, so that a
    /// listener is never taken for a connection; `/usr/bin/systemctl` when
    /// not given.
    #[serde(default)]
    pub systemctl: Option<PathBuf>,
    /// The server's `sshd` and `sshd-session` programs: only their journal
    /// lines count. Any program of those names when empty.
    #[serde(default)]
    pub sshd_programs: Vec<PathBuf>,
    /// The bytes [`TargetConfig::load`] read, for [`TargetConfig::digest`];
    /// `None` for a configuration not read from a file.
    #[serde(skip)]
    pub file_bytes: Option<Vec<u8>>,
}

impl TargetConfig {
    /// Read a TOML configuration file, keeping its bytes for
    /// [`TargetConfig::digest`].
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes =
            fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let text =
            std::str::from_utf8(&bytes).map_err(|_| format!("{}: not UTF-8", path.display()))?;
        let mut config: Self =
            toml::from_str(text).map_err(|error| format!("{}: {error}", path.display()))?;
        config.file_bytes = Some(bytes);
        Ok(config)
    }

    /// The configuration's digest: the sha256, in lower-case hex, of the
    /// file's bytes as [`TargetConfig::load`] read them, then of each
    /// authority's CA key file and list key file (when it names one), in
    /// the file's order; each part as its length, a newline and its bytes.
    /// The key files are read at this configuration's own paths. A key
    /// rewritten under the same path is thus another configuration. A
    /// round stamps it on each list it takes or confirms
    /// ([`Target::authorities_not_taken_under`]); a configuration not read
    /// from a file has none.
    pub fn digest(&self) -> Result<String, String> {
        use sha2::{Digest as _, Sha256};
        let bytes = self
            .file_bytes
            .as_ref()
            .ok_or("the configuration was not read from a file, so it has no digest")?;
        let mut hasher = Sha256::new();
        let mut part = |bytes: &[u8]| {
            hasher.update(format!("{}\n", bytes.len()));
            hasher.update(bytes);
        };
        let read = |path: &Path| {
            fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))
        };
        part(bytes);
        for authority in &self.authorities {
            part(&read(&authority.ca_key)?);
            if let Some(file) = &authority.list_key_file {
                part(&read(file)?);
            }
        }
        Ok(format!("{:x}", hasher.finalize()))
    }
}

/// Where a list comes from.
pub trait Source {
    /// The bytes at `url`, at most [`list::MAX_SIGNED_BYTES`] and one more.
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String>;
}

/// `http://`, `https://` and `file://` URLs.
#[derive(Debug, Clone)]
pub struct UrlSource {
    timeout: Duration,
}

impl Default for UrlSource {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(20),
        }
    }
}

fn read_limited(reader: impl io::Read) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(list::MAX_SIGNED_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read: {error}"))?;
    Ok(bytes)
}

impl Source for UrlSource {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        if let Some(path) = url.strip_prefix("file://") {
            let file = fs::File::open(path).map_err(|error| format!("{url}: {error}"))?;
            return read_limited(file);
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(format!("{url}: not an http, https or file URL"));
        }
        let agent = ureq::AgentBuilder::new().timeout(self.timeout).redirects(0).build();
        let response = agent.get(url).call().map_err(|error| format!("{url}: {error}"))?;
        read_limited(response.into_reader())
    }
}

/// What became of one authority's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// A newer list was accepted.
    Updated {
        /// Its version.
        version: u64,
    },
    /// The list is the one already kept.
    Unchanged {
        /// Its version.
        version: u64,
    },
    /// The answer was not a list to accept; the last good one stays.
    Refused {
        /// Why.
        reason: String,
    },
    /// No answer; the last good list stays.
    Unreachable {
        /// Why.
        reason: String,
    },
}

/// What became of the revocation file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOutcome {
    /// It was built anew and renamed into place.
    Rewritten,
    /// It was missing or did not load as a revocation list, and was built
    /// again from the last good lists (or, missing before any list was
    /// accepted, written empty) and renamed into place. `sshd` refuses every
    /// key of the account while the file is missing or a damaged list, and
    /// reads a file that is no list at all as a list of keys, which lets
    /// revoked certificates in. Why it was put back.
    PutBack(String),
    /// No list changed, and it is there.
    Kept,
    /// Building it failed; the old file stays.
    Failed(String),
}

/// What the revocation file in force is.
enum LiveFile {
    Loads,
    Missing,
    Damaged(String),
}

/// One round of the fetcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Each authority's outcome, in the configuration's order.
    pub authorities: Vec<(String, Outcome)>,
    /// The revocation file's.
    pub revoked_keys: FileOutcome,
    /// The CA file's ([`Target::trusted_ca_file`]): an error when it could
    /// not be written, or an authority's CA could not be judged (its key
    /// file does not hold exactly one key, say).
    pub ca_file: Result<(), String>,
}

/// What [`Target::health`] says of one authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityHealth {
    /// The authority.
    pub name: String,
    /// The last good list's version and issued time, if one was accepted.
    pub last_good: Option<(u64, u64)>,
    /// When a fetch of its list last succeeded (the list was accepted or
    /// was the one already kept), in seconds since the epoch.
    pub last_fetch_unix: Option<u64>,
    /// One sentence each, for a person; empty when all is well.
    pub warnings: Vec<String>,
}

fn age(seconds: u64) -> String {
    match seconds {
        0..=119 => format!("{seconds} s"),
        120..=7199 => format!("{} min", seconds / 60),
        _ => format!("{} h", seconds / 3600),
    }
}

/// What a write of the CA file found: the file itself could not be read
/// (it was written anew all the same), and which authorities' CAs are not
/// trusted, and why.
struct CaFindings {
    file: Option<String>,
    authorities: Vec<String>,
}

/// Whether an authority's CA belongs in the CA file.
enum Trust {
    /// No last good list of it yet.
    NoList,
    /// Its last good list was accepted under another CA key.
    OtherKey,
    /// Its line, when a round has taken or confirmed that list.
    Line(String),
}

/// A configured target.
#[derive(Debug)]
pub struct Target {
    config: TargetConfig,
}

impl Target {
    /// Check the configuration. Nothing it names is read yet: the
    /// installer's [`Target::init`] must work before any key is in place.
    pub fn new(config: TargetConfig) -> Result<Self, String> {
        if config.authorities.is_empty() {
            return Err("no authority is configured".into());
        }
        if !config.ssh_keygen.is_absolute() {
            return Err(format!(
                "ssh_keygen {} is not an absolute path",
                config.ssh_keygen.display()
            ));
        }
        let mut names = std::collections::BTreeSet::new();
        for authority in &config.authorities {
            if !list::valid_authority_name(&authority.name) {
                return Err(format!("{:?} is not an authority name", authority.name));
            }
            if !names.insert(authority.name.as_str()) {
                return Err(format!("authority {} is configured twice", authority.name));
            }
            match (&authority.list_key, &authority.list_key_file) {
                (Some(key), None) if plain_public_key(key).is_some() => {}
                (None, Some(file)) if file.is_absolute() => {}
                _ => {
                    return Err(format!(
                        "authority {} needs list_key (`<type> <base64>`) or an absolute list_key_file",
                        authority.name
                    ));
                }
            }
            if !authority.ca_key.is_absolute() {
                return Err(format!(
                    "the CA key of {} is not an absolute path",
                    authority.name
                ));
            }
        }
        if config.revoked_keys.parent().is_none() || config.revoked_keys.file_name().is_none() {
            return Err(format!(
                "{} names no file in a directory",
                config.revoked_keys.display()
            ));
        }
        Ok(Self { config })
    }

    /// The configuration.
    pub fn config(&self) -> &TargetConfig {
        &self.config
    }

    /// The installer's and the boot's step: write the revocation file if
    /// there is none, so that `sshd` can read one. It is built from the last
    /// good lists when there are any (a file missing at boot or at a second
    /// install is put back), and is empty only without one. A file that is
    /// there is never replaced: an empty one would lift every revocation in
    /// it. Returns whether it wrote one.
    pub fn init(&self) -> Result<bool, String> {
        if fs::symlink_metadata(&self.config.revoked_keys).is_ok() {
            return Ok(false);
        }
        let work = self.work_dir()?;
        let new = self.new_file_path();
        let built = self.build(&work, &new).and_then(|()| self.check_reads(&work, &new));
        if let Err(error) = built {
            let _ = fs::remove_file(&new);
            return Err(error);
        }
        // Never over a file that appeared meanwhile.
        fs::hard_link(&new, &self.config.revoked_keys).map_err(|error| {
            format!(
                "cannot place {}: {error}",
                self.config.revoked_keys.display()
            )
        })?;
        let _ = fs::remove_file(&new);
        sync_dir(&self.config.revoked_keys);
        Ok(true)
    }

    /// One round. First the revocation file in force: if it is missing or
    /// does not load, the last good lists are put back, before anything is
    /// fetched, so an authority that does not answer delays nothing. With
    /// no last good list a damaged file stays, as an empty one would lift
    /// every revocation it held; a missing one is written empty, as
    /// [`Target::init`] does, and a list applied in the same round makes
    /// that a plain rewrite. Then every authority's list, and the file
    /// again if a list changed.
    pub fn refresh(&self, source: &dyn Source) -> Report {
        // Read once: the stamps carry the configuration this round read.
        let digest = self.config.digest().ok();
        // Before anything is fetched, a CA the configuration no longer
        // trusts leaves the CA file.
        let pruned = self.write_trusted_cas(&[]);
        let early = match self.live_file() {
            LiveFile::Loads => None,
            damage => Some(self.put_back(damage)),
        };
        let mut authorities = Vec::new();
        let mut changed = false;
        let mut taken = Vec::new();
        for (index, authority) in self.config.authorities.iter().enumerate() {
            let outcome = self.refresh_one(index, source);
            changed |= matches!(outcome, Outcome::Updated { .. });
            taken.push(matches!(
                outcome,
                Outcome::Updated { .. } | Outcome::Unchanged { .. }
            ));
            match &outcome {
                Outcome::Updated { .. } | Outcome::Unchanged { .. } => {
                    self.stamp_fetch(index, digest.as_deref());
                    let _ = fs::remove_file(self.refusal_path(index));
                }
                Outcome::Refused { reason } => self.record_refusal(index, reason),
                Outcome::Unreachable { .. } => {}
            }
            authorities.push((authority.name.clone(), outcome));
        }
        let revoked_keys = match (changed, early) {
            (true, Some((FileOutcome::PutBack(why), true))) => match self.rebuild() {
                Ok(()) => FileOutcome::PutBack(format!("{why}; then a new list was applied")),
                Err(error) => FileOutcome::Failed(format!(
                    "it was put back ({why}), but the new list was not applied: {error}"
                )),
            },
            (true, _) => match self.rebuild() {
                Ok(()) => FileOutcome::Rewritten,
                Err(error) => FileOutcome::Failed(error),
            },
            (false, Some((outcome, _))) => outcome,
            (false, None) => self.kept_or_built_anew(),
        };
        // A CA enters the CA file only in a round whose revocation file is
        // what the last good lists give: while a build fails, a CA trusted
        // anew would let in the certificates its list revokes. A line that
        // is in already stays, as a refused newer list leaves it.
        if matches!(revoked_keys, FileOutcome::Failed(_)) {
            taken.iter_mut().for_each(|taken| *taken = false);
        }
        // The first write's finding on the file itself counts too: it read
        // the file as it was, and the second reads what the first wrote.
        let ca_file = match (pruned, self.write_trusted_cas(&taken)) {
            (Err(error), _) | (_, Err(error)) => Err(error),
            (Ok(early), Ok(late)) => {
                let problems: Vec<String> =
                    early.file.into_iter().chain(late.file).chain(late.authorities).collect();
                if problems.is_empty() {
                    Ok(())
                } else {
                    Err(problems.join("; "))
                }
            }
        };
        Report {
            authorities,
            revoked_keys,
            ca_file,
        }
    }

    /// A file in force that loads, in a round that applied no new list: kept
    /// when it is what the last good lists give, else built from them again.
    /// A list is kept before the file is built from it, so a rebuild that
    /// failed would otherwise leave the old file (the installer's empty one,
    /// say) in force for as long as the lists stay unchanged.
    fn kept_or_built_anew(&self) -> FileOutcome {
        let any = (0..self.config.authorities.len())
            .any(|index| matches!(self.last_good(index), Ok(Some(_))));
        if !any {
            return FileOutcome::Kept;
        }
        match self.is_what_the_lists_give() {
            Ok(true) => FileOutcome::Kept,
            Ok(false) => match self.rebuild() {
                Ok(()) => FileOutcome::PutBack(
                    "it was not the file the last good lists give (a rebuild failed, or another \
                     file was put in its place): it was built from them again"
                        .into(),
                ),
                Err(error) => FileOutcome::Failed(format!(
                    "it is not the file the last good lists give, and building it again failed: \
                     {error}"
                )),
            },
            Err(error) => {
                let why =
                    format!("cannot compare it with the file the last good lists give: {error}");
                let _ = self.record_file_note(&why);
                FileOutcome::Failed(why)
            }
        }
    }

    /// Whether the file in force revokes what a file built from the last
    /// good lists would: `ssh-keygen -Q -l` lists both, without the time
    /// each was built.
    fn is_what_the_lists_give(&self) -> Result<bool, String> {
        let work = self.work_dir()?;
        let candidate = work.join("candidate.krl");
        let _ = fs::remove_file(&candidate);
        let result = self.build(&work, &candidate).and_then(|()| {
            Ok(self.listing(&work, &candidate)?
                == self.listing(&work, &self.config.revoked_keys)?)
        });
        let _ = fs::remove_file(&candidate);
        result
    }

    /// What `ssh-keygen -Q -l` lists of a revocation file, without the line
    /// that gives the time it was built.
    fn listing(&self, work: &Path, file: &Path) -> Result<String, String> {
        let output = self
            .command(work)
            .args(["-Q", "-l", "-f"])
            .arg(file)
            .reliable_output()
            .map_err(|error| format!("cannot run {}: {error}", self.config.ssh_keygen.display()))?;
        if output.status.code() != Some(0) {
            return Err(format!(
                "ssh-keygen does not load {}: {}",
                file.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.starts_with("# Generated at"))
            .collect::<Vec<_>>()
            .join("\n"))
    }

    fn refresh_one(&self, index: usize, source: &dyn Source) -> Outcome {
        let authority = &self.config.authorities[index];
        let refused = |reason: String| Outcome::Refused { reason };
        let file = match source.fetch(&authority.url) {
            Ok(file) => file,
            Err(reason) => return Outcome::Unreachable { reason },
        };
        let signed = match list::split_signed(&file) {
            Ok(signed) => signed,
            Err(error) => return refused(format!("not a signed list: {error}")),
        };
        let fingerprint = match self.fingerprint(&authority.ca_key) {
            Ok(fingerprint) => fingerprint,
            Err(reason) => return refused(reason),
        };
        if let Err(reason) = self.verify(authority, signed.body, signed.signature) {
            return refused(reason);
        }
        let list = match std::str::from_utf8(signed.body)
            .map_err(|_| list::ParseError {
                line: 0,
                reason: "not UTF-8".into(),
            })
            .and_then(RevocationList::parse)
        {
            Ok(list) => list,
            Err(error) => return refused(format!("signed, but not a list: {error}")),
        };
        if list.authority != authority.name {
            return refused(format!(
                "the list names authority {}, not {}",
                list.authority, authority.name
            ));
        }
        if list.ca_fingerprint != fingerprint {
            return refused(format!(
                "the list is for CA {}, and {} is configured with CA {fingerprint}",
                list.ca_fingerprint, authority.name
            ));
        }
        let other_cas = list.other_cas();
        if !other_cas.is_empty() {
            let configured = match self.ca_keys() {
                Ok(configured) => configured,
                Err(reason) => return refused(reason),
            };
            if let Some(unknown) = other_cas.iter().find(|ca| !configured.contains_key(**ca)) {
                return refused(format!(
                    "the list names CA {unknown}, which is no configured authority's"
                ));
            }
        }
        match self.last_good(index) {
            Err(reason) => return refused(reason),
            Ok(Some((kept, kept_file))) => {
                if list.version < kept.version {
                    return refused(format!(
                        "version {} is older than the last good version {}",
                        list.version, kept.version
                    ));
                }
                if list.version == kept.version {
                    return if kept_file == file {
                        Outcome::Unchanged {
                            version: list.version,
                        }
                    } else {
                        refused(format!(
                            "version {} again, with other content than the last good list",
                            list.version
                        ))
                    };
                }
            }
            Ok(None) => {}
        }
        match self.keep(index, &file) {
            Ok(()) => Outcome::Updated {
                version: list.version,
            },
            Err(reason) => refused(format!("cannot keep the list: {reason}")),
        }
    }

    /// Whether each authority's list is fresh: a warning when no list was
    /// accepted yet, when the last good one was issued more than
    /// [`STALE_AFTER_SECONDS`] before `now_unix`, or when no fetch succeeded
    /// for that long. Reads only the state directory, whose files anyone may
    /// read: the lists are public, and signed.
    pub fn health(&self, now_unix: u64) -> Vec<AuthorityHealth> {
        self.config
            .authorities
            .iter()
            .enumerate()
            .map(|(index, authority)| {
                let name = &authority.name;
                let mut warnings = Vec::new();
                let last_good = match self.last_good(index) {
                    Ok(Some((list, _))) => Some((list.version, list.issued_unix)),
                    Ok(None) => {
                        warnings.push(format!(
                            "no revocation list of authority {name} has been accepted yet"
                        ));
                        None
                    }
                    Err(reason) => {
                        warnings.push(format!("authority {name}: {reason}"));
                        None
                    }
                };
                if let Some((version, issued)) = last_good {
                    let old = now_unix.saturating_sub(issued);
                    if old > STALE_AFTER_SECONDS {
                        warnings.push(format!(
                            "the last good revocation list of authority {name} (version \
                             {version}) was issued {} ago: its published copy may be stale, \
                             and a newer list may be hidden",
                            age(old)
                        ));
                    }
                }
                // Only with every CA key read: a key that cannot be read is
                // no CA left out (the round that builds the file fails).
                if let (Some((list, _)), Ok(configured)) =
                    (self.last_good(index).ok().flatten(), self.ca_keys())
                {
                    let left_out =
                        list.krl_specs().into_keys().filter(|ca| !configured.contains_key(ca));
                    for ca in left_out {
                        warnings.push(format!(
                            "the last good revocation list of authority {name} names CA {ca}, \
                             which no configured authority has: its entries are left out of the \
                             revocation file, so if sshd still trusts that CA, the certificates \
                             they name log in"
                        ));
                    }
                }
                if let Some((when, reason)) = self.last_refusal(index) {
                    let kept = match last_good {
                        Some((version, _)) => {
                            format!("the last good one, version {version}, stays")
                        }
                        None => "no list of it is in force".to_string(),
                    };
                    warnings.push(format!(
                        "the newest revocation list of authority {name} was refused {} ago, and \
                         {kept}: {reason}",
                        age(now_unix.saturating_sub(when))
                    ));
                }
                let last_fetch_unix = self.stamp(index).map(|(when, _)| when);
                match last_fetch_unix {
                    Some(fetched) if now_unix.saturating_sub(fetched) > STALE_AFTER_SECONDS => {
                        warnings.push(format!(
                            "no fetch of authority {name}'s revocation list from {} has \
                             succeeded for {}",
                            authority.url,
                            age(now_unix.saturating_sub(fetched))
                        ));
                    }
                    Some(_) => {}
                    None => warnings.push(format!(
                        "no fetch of authority {name}'s revocation list from {} has succeeded yet",
                        authority.url
                    )),
                }
                AuthorityHealth {
                    name: name.clone(),
                    last_good,
                    last_fetch_unix,
                    warnings,
                }
            })
            .collect()
    }

    fn fetch_stamp_path(&self, index: usize) -> PathBuf {
        self.lists_dir()
            .join(format!("{}.fetched", self.config.authorities[index].name))
    }

    /// When this authority's list was last taken or confirmed, and the
    /// digest of the configuration that round read, if it had one.
    fn stamp(&self, index: usize) -> Option<(u64, Option<String>)> {
        let text = fs::read_to_string(self.fetch_stamp_path(index)).ok()?;
        let mut fields = text.split_whitespace();
        let when = fields.next()?.parse().ok()?;
        Some((when, fields.next().map(str::to_string)))
    }

    /// Record that a fetch of this authority's list succeeded now, under the
    /// configuration whose digest is given: one line, the time and the
    /// digest. A failure to record it only makes [`Target::health`] warn.
    fn stamp_fetch(&self, index: usize, digest: Option<&str>) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        let path = self.fetch_stamp_path(index);
        let new = self.lists_dir().join(format!(
            ".{}.fetched.new",
            self.config.authorities[index].name
        ));
        let line = match digest {
            Some(digest) => format!("{now} {digest}\n"),
            None => format!("{now}\n"),
        };
        // Should it not be written, an older stamp stays only for a list it
        // was written for: keeping a new list removes it first.
        if write_synced(&new, line.as_bytes(), 0o644).is_ok() {
            let _ = fs::rename(&new, &path);
        }
    }

    fn refusal_path(&self, index: usize) -> PathBuf {
        self.lists_dir()
            .join(format!("{}.refused", self.config.authorities[index].name))
    }

    /// Record that this authority's newest list was refused, and why, for
    /// [`Target::health`]. One line: the time, then the reason.
    fn record_refusal(&self, index: usize, reason: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        let dir = self.lists_dir();
        if fs::create_dir_all(&dir).is_err() {
            return;
        }
        let line = reason.replace(['\n', '\r'], " ");
        let new = dir.join(format!(
            ".{}.refused.new",
            self.config.authorities[index].name
        ));
        if write_synced(&new, format!("{now} {line}\n").as_bytes(), 0o644).is_ok() {
            let _ = fs::rename(&new, self.refusal_path(index));
        }
    }

    fn last_refusal(&self, index: usize) -> Option<(u64, String)> {
        let text = fs::read_to_string(self.refusal_path(index)).ok()?;
        let (when, reason) = text.trim_end().split_once(' ')?;
        Some((when.parse().ok()?, reason.to_string()))
    }

    /// Each configured authority's CA key, by its fingerprint.
    fn ca_keys(&self) -> Result<std::collections::BTreeMap<String, PathBuf>, String> {
        self.config
            .authorities
            .iter()
            .map(|authority| {
                self.fingerprint(&authority.ca_key)
                    .map(|fingerprint| (fingerprint, authority.ca_key.clone()))
            })
            .collect()
    }

    /// The certificates whose open connections end, from every last good
    /// list: (CA fingerprint, first serial, last serial). A kept list that
    /// does not read costs only its own entries, named in the errors.
    pub fn disconnects(&self) -> (Vec<(String, u64, u64)>, Vec<String>) {
        let mut all = Vec::new();
        let mut errors = Vec::new();
        for index in 0..self.config.authorities.len() {
            match self.last_good(index) {
                Ok(Some((list, _))) => all.extend(list.disconnects()),
                Ok(None) => {}
                Err(error) => errors.push(error),
            }
        }
        (all, errors)
    }

    /// Record one round of ending connections: the named connections that
    /// could not be confirmed as closed, which [`Target::disconnect_warning`]
    /// reports until a round leaves none.
    pub fn record_disconnect_round(&self, unconfirmed: &[String]) -> Result<(), String> {
        self.record_round(&self.unconfirmed_path(), unconfirmed)
    }

    /// Record one round's open connections whether a `disconnect` entry
    /// names cannot be told (no login line that counts accounts for them),
    /// which [`Target::untold_info`] counts until a round leaves none. The
    /// walk that finds them runs only while an entry is in force.
    pub fn record_untold_round(&self, untold: &[String]) -> Result<(), String> {
        self.record_round(&self.untold_path(), untold)
    }

    /// `path` holds the time and one line each, or is gone when there are
    /// none.
    fn record_round(&self, path: &Path, lines: &[String]) -> Result<(), String> {
        if lines.is_empty() {
            return match fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    Err(format!("{}: {error}", path.display()))
                }
                _ => Ok(()),
            };
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        let mut text = format!("{now}\n");
        for line in lines {
            text.push_str(&line.replace(['\n', '\r'], " "));
            text.push('\n');
        }
        self.write_state(path, &text)
    }

    /// Write a file of the state directory by rename, readable by anyone.
    fn write_state(&self, path: &Path, text: &str) -> Result<(), String> {
        fs::create_dir_all(&self.config.state_dir)
            .map_err(|error| format!("{}: {error}", self.config.state_dir.display()))?;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let new = self.config.state_dir.join(format!(".{name}.new"));
        write_synced(&new, text.as_bytes(), 0o644)?;
        fs::rename(&new, path).map_err(|error| format!("{}: {error}", path.display()))
    }

    /// How many open connections whether a `disconnect` entry names could
    /// not be told at the last round, and which: information, never a
    /// fault, as such a connection may be named by no entry at all. `None`
    /// when there were none.
    pub fn untold_info(&self, now_unix: u64) -> Option<String> {
        let text = fs::read_to_string(self.untold_path()).ok()?;
        let mut lines = text.lines();
        let when: u64 = lines.next()?.trim().parse().ok()?;
        let which: Vec<&str> = lines.filter(|line| !line.is_empty()).collect();
        let one = which.len() == 1;
        Some(format!(
            "{} open connection{} {} ago: whether a disconnect entry names {} cannot be told, as \
             no login line that counts accounts for {}, and {} open: {}",
            which.len(),
            if one { "" } else { "s" },
            age(now_unix.saturating_sub(when)),
            if one { "it" } else { "them" },
            if one { "it" } else { "them" },
            if one { "it stays" } else { "they stay" },
            which.join("; ")
        ))
    }

    /// The configured authorities that have no last good list yet, by name:
    /// none once every one has had a list accepted (what an installer's
    /// first fetch waits for). Reads only the state directory; a kept list
    /// that cannot be read is an error.
    pub fn authorities_without_a_last_good_list(&self) -> Result<Vec<String>, String> {
        let mut without = Vec::new();
        for (index, authority) in self.config.authorities.iter().enumerate() {
            if self.last_good(index)?.is_none() {
                without.push(authority.name.clone());
            }
        }
        Ok(without)
    }

    /// The configured authorities whose list was not taken at or after
    /// `since` (to the second): none taken or confirmed by a round since
    /// then (Updated or Unchanged, each checked against the configuration in
    /// force), or no readable last good list. What an installer's first
    /// fetch waits for: a list kept from an earlier configuration does not
    /// count. Reads only the state directory; a kept list that cannot be
    /// read is an error.
    pub fn authorities_not_taken_since(
        &self,
        since: std::time::SystemTime,
    ) -> Result<Vec<String>, String> {
        let since = since
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        let mut not_taken = Vec::new();
        for (index, authority) in self.config.authorities.iter().enumerate() {
            let taken = self.last_good(index)?.is_some()
                && self.stamp(index).is_some_and(|(stamp, _)| stamp >= since);
            if !taken {
                not_taken.push(authority.name.clone());
            }
        }
        Ok(not_taken)
    }

    /// The configured authorities whose list no round took or confirmed
    /// under the configuration with this digest ([`TargetConfig::digest`]),
    /// or that have no readable last good list. What an installer waits for
    /// after writing a configuration: a round that read an older one does
    /// not count, nor does a stamp without a digest. Reads only the state
    /// directory, so it answers after a round that failed too; a kept list
    /// that cannot be read is an error.
    pub fn authorities_not_taken_under(&self, digest: &str) -> Result<Vec<String>, String> {
        let mut not_taken = Vec::new();
        for (index, authority) in self.config.authorities.iter().enumerate() {
            let taken = self.last_good(index)?.is_some()
                && self.stamp(index).is_some_and(|(_, stamped)| stamped.as_deref() == Some(digest));
            if !taken {
                not_taken.push(authority.name.clone());
            }
        }
        Ok(not_taken)
    }

    /// The file of the CAs `sshd` trusts for the target's account: one
    /// `<type> <base64> <authority>` line per CA, in the configuration's
    /// order, replaced
    /// only by rename. A CA is in it only while the configuration names its
    /// authority and that authority's last good list was accepted under that
    /// same key, and enters only at a round that takes or confirms that list.
    /// Missing or empty, `sshd` accepts no certificate.
    pub fn trusted_ca_file(&self) -> PathBuf {
        self.config.state_dir.join(TRUSTED_CA_FILE)
    }

    /// The boot's step, and each round's first: the CA file keeps only the
    /// CAs still trusted, and is written empty when there is none. Nothing
    /// enters. Returns a sentence for each authority with a last good list
    /// whose CA is not trusted, and why (also for a CA file that could not
    /// be read); an error when the file cannot be written.
    pub fn prune_trusted_cas(&self) -> Result<Vec<String>, String> {
        let found = self.write_trusted_cas(&[])?;
        Ok(found.file.into_iter().chain(found.authorities).collect())
    }

    /// Write the CA file: an authority's line is in it when its last good
    /// list was accepted under the configured key, and the line was in it
    /// already or `taken` says this round took or confirmed the list. Each
    /// line names its authority, so a line one authority brought in never
    /// counts for another with the same CA. A file that cannot be read as
    /// a plain file counts as empty: it is written anew all the same, and
    /// the round fails. The sentences say which CA is not trusted and why,
    /// for every authority with a last good list whose line is not in it.
    fn write_trusted_cas(&self, taken: &[bool]) -> Result<CaFindings, String> {
        use std::os::unix::fs::PermissionsExt as _;
        let path = self.trusted_ca_file();
        let mut file_problem = None;
        let unread = |why: String| {
            format!(
                "{} {why}: it is written anew, with only the CAs of lists this round took",
                path.display()
            )
        };
        // Never opened unless it is a plain file: a FIFO would block.
        let before = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                file_problem = Some(unread(format!("cannot be examined ({error})")));
                String::new()
            }
            Ok(meta) if !meta.is_file() => {
                file_problem = Some(unread("is not a plain file".into()));
                String::new()
            }
            Ok(_) => fs::read_to_string(&path).unwrap_or_else(|error| {
                file_problem = Some(unread(format!("cannot be read ({error})")));
                String::new()
            }),
        };
        let mut problems = Vec::new();
        let before: std::collections::BTreeSet<&str> = before.lines().map(str::trim).collect();
        let mut text = String::new();
        for (index, authority) in self.config.authorities.iter().enumerate() {
            let name = &authority.name;
            match self.trusted_line(index) {
                Ok(Trust::Line(line))
                    if before.contains(line.as_str())
                        || taken.get(index).copied().unwrap_or(false) =>
                {
                    text.push_str(&line);
                    text.push('\n');
                }
                Ok(Trust::Line(_)) => problems.push(format!(
                    "no round under this configuration has taken or confirmed the last good list \
                     of {name} yet, so sshd accepts no certificate of its CA"
                )),
                Ok(Trust::OtherKey) => problems.push(format!(
                    "the last good list of {name} was accepted under another CA key than the one \
                     configured, so sshd accepts no certificate of its CA until a list under that \
                     key is accepted"
                )),
                // Named by the round as an authority without a list.
                Ok(Trust::NoList) => {}
                Err(problem) => problems.push(problem),
            }
        }
        let unchanged = fs::symlink_metadata(&path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o7777 == 0o644)
            && fs::read_to_string(&path).is_ok_and(|old| old == text);
        if !unchanged {
            fs::create_dir_all(&self.config.state_dir)
                .map_err(|error| format!("{}: {error}", self.config.state_dir.display()))?;
            let new = self.config.state_dir.join(format!(".{TRUSTED_CA_FILE}.new"));
            write_synced(&new, text.as_bytes(), 0o644)?;
            set_mode(&new, 0o644)?;
            fs::rename(&new, &path).map_err(|error| format!("{}: {error}", path.display()))?;
            sync_dir(&path);
        }
        Ok(CaFindings {
            file: file_problem,
            authorities: problems,
        })
    }

    /// An authority's CA line, `<type> <base64> <authority>`, when its last
    /// good list was accepted under the configured key. An error when the
    /// key file does not hold exactly one key, or the list cannot be read.
    fn trusted_line(&self, index: usize) -> Result<Trust, String> {
        let authority = &self.config.authorities[index];
        let text = fs::read_to_string(&authority.ca_key).map_err(|error| {
            format!(
                "cannot read the CA key {} of {}: {error}",
                authority.ca_key.display(),
                authority.name
            )
        })?;
        let keys: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        let key = match keys.as_slice() {
            [key] => plain_public_key(key),
            _ => None,
        }
        .ok_or_else(|| {
            format!(
                "the CA key file {} of {} does not hold exactly one key, so its CA is not trusted",
                authority.ca_key.display(),
                authority.name
            )
        })?;
        let Some((list, _)) = self.last_good(index)? else {
            return Ok(Trust::NoList);
        };
        // The fingerprint of the very key written, not of the file.
        let work = self.work_dir()?;
        let file = work.join(format!("{}.ca.pub", authority.name));
        write_synced(&file, format!("{key}\n").as_bytes(), 0o600)?;
        let fingerprint = self.fingerprint(&file);
        let _ = fs::remove_file(&file);
        Ok(if fingerprint? == list.ca_fingerprint {
            Trust::Line(format!("{key} {}", authority.name))
        } else {
            Trust::OtherKey
        })
    }

    /// The revocation file as the last rounds left it, when it is not built
    /// from the last good lists: missing (an empty one stands in) or damaged
    /// (it stays) while no list has been fetched, or a build from the lists
    /// that failed. `None` once a build from the lists succeeded, as that
    /// removes the note. Reads only the state directory.
    pub fn file_health(&self) -> Option<String> {
        let note = fs::read_to_string(self.file_note_path()).ok()?;
        Some(format!(
            "the revocation file {}: {} (a round found it so; it stays so until the file has been \
             built from a fetched list)",
            self.config.revoked_keys.display(),
            note.trim()
        ))
    }

    fn record_file_note(&self, why: &str) -> Result<(), String> {
        self.write_state(&self.file_note_path(), &why.replace(['\n', '\r'], " "))
    }

    fn untold_path(&self) -> PathBuf {
        self.config.state_dir.join("undetermined-connections")
    }

    fn file_note_path(&self) -> PathBuf {
        self.config.state_dir.join("revocation-file-note")
    }

    /// How many connections a `disconnect` entry names could not be
    /// confirmed as closed at the last round, and why; `None` when none.
    pub fn disconnect_warning(&self, now_unix: u64) -> Option<String> {
        let text = fs::read_to_string(self.unconfirmed_path()).ok()?;
        let mut lines = text.lines();
        let when: u64 = lines.next()?.trim().parse().ok()?;
        let reasons: Vec<&str> = lines.filter(|line| !line.is_empty()).collect();
        Some(format!(
            "{} connection{} that a disconnect entry names could not be confirmed as closed {} \
             ago, and stay{} open: {}",
            reasons.len(),
            if reasons.len() == 1 { "" } else { "s" },
            age(now_unix.saturating_sub(when)),
            if reasons.len() == 1 { "s" } else { "" },
            reasons.join("; ")
        ))
    }

    fn unconfirmed_path(&self) -> PathBuf {
        self.config.state_dir.join("unconfirmed-disconnects")
    }

    fn lists_dir(&self) -> PathBuf {
        self.config.state_dir.join("lists")
    }

    fn kept_path(&self, index: usize) -> PathBuf {
        self.lists_dir().join(format!("{}.signed", self.config.authorities[index].name))
    }

    /// The last good list of an authority, or none yet. A kept list that
    /// cannot be read refuses every new one, so a damaged state never lets
    /// an older list in: a person has to look.
    fn last_good(&self, index: usize) -> Result<Option<(RevocationList, Vec<u8>)>, String> {
        let path = self.kept_path(index);
        let file = match fs::read(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "cannot read the last good list {}: {error}",
                    path.display()
                ));
            }
        };
        let list = list::split_signed(&file)
            .ok()
            .and_then(|signed| std::str::from_utf8(signed.body).ok())
            .and_then(|body| RevocationList::parse(body).ok())
            .ok_or_else(|| format!("the last good list {} does not read", path.display()))?;
        Ok(Some((list, file)))
    }

    fn keep(&self, index: usize, file: &[u8]) -> Result<(), String> {
        let dir = self.lists_dir();
        fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let path = self.kept_path(index);
        // The stamp vouches for the list it was written for: gone before
        // another is kept, so a stamp that is not written anew never
        // stands for this one.
        let stamp = self.fetch_stamp_path(index);
        match fs::remove_file(&stamp) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(format!("{}: {error}", stamp.display()));
            }
            _ => {}
        }
        let new = dir.join(format!(".{}.new", self.config.authorities[index].name));
        write_synced(&new, file, 0o644)?;
        fs::rename(&new, &path).map_err(|error| format!("{}: {error}", path.display()))?;
        sync_dir(&path);
        Ok(())
    }

    /// Whether the revocation file in force is there and loads.
    fn live_file(&self) -> LiveFile {
        let file = &self.config.revoked_keys;
        match fs::symlink_metadata(file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return LiveFile::Missing,
            Err(error) => return LiveFile::Damaged(format!("it cannot be examined: {error}")),
            Ok(meta) if !meta.is_file() => {
                return LiveFile::Damaged("it is not a plain file".into());
            }
            Ok(_) => {}
        }
        match self.work_dir().and_then(|work| self.check_reads(&work, file)) {
            Ok(()) => LiveFile::Loads,
            Err(error) => LiveFile::Damaged(error),
        }
    }

    /// Put the last good lists back in place of a revocation file that is
    /// missing or does not load; and whether they were (an empty file
    /// standing in for no list is not that).
    fn put_back(&self, damage: LiveFile) -> (FileOutcome, bool) {
        let why = match &damage {
            LiveFile::Loads => return (FileOutcome::Kept, false),
            LiveFile::Missing => "it was missing".to_string(),
            LiveFile::Damaged(error) => format!("it did not load ({error})"),
        };
        let mut any = false;
        for index in 0..self.config.authorities.len() {
            match self.last_good(index) {
                Ok(Some(_)) => any = true,
                Ok(None) => {}
                Err(error) => return (FileOutcome::Failed(format!("{why}, and {error}")), false),
            }
        }
        if !any {
            // A file missing before any list was accepted held none of
            // them: the installer's empty one stands in. A damaged one may
            // have held lists whose copies are gone, so it stays.
            let outcome = match damage {
                LiveFile::Missing => match self.init() {
                    Ok(_) => FileOutcome::PutBack(format!(
                        "{why}, and no list was accepted yet: an empty one stands in its place"
                    )),
                    Err(error) => FileOutcome::Failed(format!("{why}, and {error}")),
                },
                _ => FileOutcome::Failed(format!(
                    "{why}, and no authority's list was accepted yet: nothing is put in its place"
                )),
            };
            if let FileOutcome::PutBack(why) | FileOutcome::Failed(why) = &outcome {
                // For health only: should it not be written, the round's
                // own lines still say so.
                let _ = self.record_file_note(why);
            }
            return (outcome, false);
        }
        match self.rebuild() {
            Ok(()) => (FileOutcome::PutBack(why), true),
            Err(error) => (
                FileOutcome::Failed(format!("{why}, and putting it back failed: {error}")),
                false,
            ),
        }
    }

    /// Build the revocation file from every last good list, check that it
    /// reads, and rename it over the old one.
    fn rebuild(&self) -> Result<(), String> {
        let work = self.work_dir()?;
        let new = self.new_file_path();
        let _ = fs::remove_file(&new);
        let result = self.build(&work, &new).and_then(|()| self.check_reads(&work, &new));
        let result = result.and_then(|()| {
            set_mode(&new, 0o644)?;
            fs::File::open(&new)
                .and_then(|file| file.sync_all())
                .map_err(|error| format!("{}: {error}", new.display()))?;
            fs::rename(&new, &self.config.revoked_keys)
                .map_err(|error| format!("{}: {error}", self.config.revoked_keys.display()))
        });
        if let Err(error) = &result {
            let _ = fs::remove_file(&new);
            // An error of the round, which health names until a build
            // succeeds: the kept lists are not all in force.
            let _ = self.record_file_note(&format!(
                "building it from the last good lists failed ({error}); the file in force stays"
            ));
        } else {
            sync_dir(&self.config.revoked_keys);
            let _ = fs::remove_file(self.file_note_path());
        }
        result
    }

    fn build(&self, work: &Path, new: &Path) -> Result<(), String> {
        self.ssh_keygen(work, &["-k", "-f"], &[new.as_os_str()])?;
        let ca_keys = self.ca_keys()?;
        for (index, authority) in self.config.authorities.iter().enumerate() {
            let Some((list, _)) = self.last_good(index)? else {
                continue;
            };
            for (number, (ca, spec_text)) in list.krl_specs().into_iter().enumerate() {
                // A CA no configured authority has any more: without its key
                // its entries cannot be written, but the rest still is, and
                // health names what was left out (Target::health).
                let Some(ca_key) = ca_keys.get(&ca) else {
                    continue;
                };
                let spec = work.join(format!("{}.{number}.spec", authority.name));
                write_synced(&spec, spec_text.as_bytes(), 0o600)?;
                self.ssh_keygen(
                    work,
                    &["-k", "-u", "-f"],
                    &[
                        new.as_os_str(),
                        std::ffi::OsStr::new("-s"),
                        ca_key.as_os_str(),
                        spec.as_os_str(),
                    ],
                )?;
            }
        }
        Ok(())
    }

    /// `ssh-keygen -Q -l` loads the file and lists it; if it cannot, `sshd`
    /// could not either.
    fn check_reads(&self, work: &Path, file: &Path) -> Result<(), String> {
        let output = self
            .command(work)
            .args(["-Q", "-l", "-f"])
            .arg(file)
            .reliable_output()
            .map_err(|error| format!("cannot run {}: {error}", self.config.ssh_keygen.display()))?;
        match output.status.code() {
            Some(0) => Ok(()),
            _ => Err(format!(
                "ssh-keygen does not load {}: {}",
                file.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            )),
        }
    }

    fn verify(
        &self,
        authority: &AuthorityConfig,
        body: &[u8],
        signature: &[u8],
    ) -> Result<(), String> {
        let list_key = authority.list_key()?;
        let work = self.work_dir()?;
        let allowed = work.join(format!("{}.allowed", authority.name));
        let line = format!(
            "{} namespaces=\"{SIGNATURE_NAMESPACE}\" {list_key}\n",
            authority.name
        );
        write_synced(&allowed, line.as_bytes(), 0o600)?;
        let signature_file = work.join(format!("{}.sig", authority.name));
        write_synced(&signature_file, signature, 0o600)?;
        let mut child = self
            .command(&work)
            .args(["-Y", "verify", "-f"])
            .arg(&allowed)
            .args([
                "-I",
                authority.name.as_str(),
                "-n",
                SIGNATURE_NAMESPACE,
                "-s",
            ])
            .arg(&signature_file)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("cannot run {}: {error}", self.config.ssh_keygen.display()))?;
        let written = child.stdin.take().map(|mut stdin| stdin.write_all(body));
        let output = child
            .reliable_wait_with_output()
            .map_err(|error| format!("ssh-keygen: {error}"))?;
        if matches!(written, Some(Err(_))) || !output.status.success() {
            return Err(format!(
                "the signature is not {}'s list key's: {}",
                authority.name,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    }

    fn fingerprint(&self, key: &Path) -> Result<String, String> {
        let work = self.work_dir()?;
        let output = self
            .command(&work)
            .args(["-l", "-E", "sha256", "-f"])
            .arg(key)
            .reliable_output()
            .map_err(|error| format!("cannot run {}: {error}", self.config.ssh_keygen.display()))?;
        let text = String::from_utf8_lossy(&output.stdout);
        let fingerprint = text.split_whitespace().nth(1).unwrap_or_default();
        if !output.status.success() || !list::valid_fingerprint(fingerprint) {
            return Err(format!(
                "{} is not a public key: {}",
                key.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(fingerprint.to_string())
    }

    fn ssh_keygen(
        &self,
        work: &Path,
        args: &[&str],
        rest: &[&std::ffi::OsStr],
    ) -> Result<(), String> {
        let output =
            self.command(work).args(args).args(rest).reliable_output().map_err(|error| {
                format!("cannot run {}: {error}", self.config.ssh_keygen.display())
            })?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "ssh-keygen {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }

    /// `ssh-keygen` with nothing of the caller's environment, its home in
    /// the fetcher's own work directory.
    fn command(&self, work: &Path) -> Command {
        let mut command = Command::new(&self.config.ssh_keygen);
        command.env_clear().env("HOME", work).current_dir(work).stdin(Stdio::null());
        command
    }

    fn work_dir(&self) -> Result<PathBuf, String> {
        let work = self.config.state_dir.join("work");
        fs::create_dir_all(&work).map_err(|error| format!("{}: {error}", work.display()))?;
        set_mode(&work, 0o700)?;
        Ok(work)
    }

    /// The new file is written beside the old one, so the rename replaces
    /// it in one step.
    fn new_file_path(&self) -> PathBuf {
        let name = self
            .config
            .revoked_keys
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.config.revoked_keys.with_file_name(format!(".{name}.new"))
    }
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn write_synced(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let _ = fs::remove_file(path);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn sync_dir(file: &Path) {
    if let Some(dir) = file.parent() {
        let _ = fs::File::open(dir).and_then(|dir| dir.sync_all());
    }
}
