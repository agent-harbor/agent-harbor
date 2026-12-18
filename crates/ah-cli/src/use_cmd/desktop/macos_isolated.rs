// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS isolated-executor-session routing (Computer-Use **M3.c**).
//!
//! # What the isolated session actually is on macOS
//!
//! M0.c Stage B measured this and the answer is narrower than the name
//! suggests. The private SkyLight create M0.c selected *does* make a session,
//! but it is a uid-0 `loginwindow` session with no `gui/<uid>` domain for
//! anybody — nothing is logged in, so nothing can be automated in it. The only
//! mechanism that yields a working Aqua session headlessly on macOS 26.5 is
//! **console auto-login for the executor account**, and a macOS guest admits
//! exactly one of those. So on macOS:
//!
//! * the isolated session is the *long-lived* Aqua session of the managed
//!   image's `agent-harbor` account, established at boot and outliving every
//!   SSH connection (Stage B proved the persistence), and
//! * isolation from the operator is provided by the **VM boundary**, not by a
//!   second session on the same machine. M3.c's requirement — "macOS isolated
//!   mode is supported only on the managed executor image family" — is a
//!   consequence of that, not a policy choice.
//!
//! # Why that requirement is enforced here rather than documented
//!
//! It is not a caveat, it is a safety property, and the failure it prevents is
//! silent. `AH_DESKTOP_SESSION_BACKEND=macos-isolated` on an operator's own Mac
//! does not fail to find an isolated session — there *is* exactly one Aqua
//! session on a Mac, and it is the operator's. A backend that engaged anyway
//! would type into the operator's windows and screenshot the operator's screen
//! while reporting that it was isolated. So [`active`] *refuses* unless the host
//! it is running on carries the managed image's own provisioned-state manifest:
//! see [`resolve`] for what the manifest has to assert, and [`refuse`] for what
//! the operator is told.
//!
//! # What the gate proves, and what it does not
//!
//! Be precise about this, because the strength of the claim is what the next
//! two sections rest on.
//!
//! Three of the gate's clauses are the manifest describing itself — image
//! family, schema version, isolation mechanism — and a document that describes
//! itself can be written. (`bundle.identifier` reads like a fourth, but it is
//! checked against `BUNDLE_IDENTIFIER`, compiled in from `image.json`, so the
//! manifest gets no say in it.) The load-bearing clause is not: the bundle
//! the manifest names has to be **really signed, with a code-signing
//! certificate, as `dev.agentharbor.ah`**, and its cdhash and designated
//! requirement have to be the ones the manifest recorded. That expectation is
//! compiled into this binary from `image.json`, not read out of the document
//! being judged, so the document cannot relax it. See
//! [`verify_installed_bundle`] for the clause-by-clause argument.
//!
//! An *ad-hoc* signature — the one anybody can make, with no certificate, no
//! keychain and no privileges — is refused, and it is worth being exact about
//! *why*, because the obvious reason is not quite the true one. Left to itself
//! an ad-hoc signature designates `cdhash H"…"`, which is not the shape. But
//! `codesign --sign -` also accepts `-r=…`, and will happily seal a sentence
//! naming a certificate leaf it does not have; that sentence then prints back
//! exactly like a real one. What an ad-hoc signature cannot do is *satisfy* it.
//! So the check does not compare the printed requirement — it rebuilds the
//! requirement from the compiled-in prefix and asks the system's own
//! code-signing machinery to evaluate it against the code. There is no
//! certificate chain behind an ad-hoc signature for that evaluation to succeed
//! against.
//!
//! Two further things a forger controls are therefore treated as hostile rather
//! than as data: `bundle.path`, which is a *filename* and so may contain
//! newlines that write extra lines into the output of the tool being asked
//! about it (see [`vetted_bundle_path`] — this was a working bypass), and
//! `bundle.executable`, which names the program that gets launched inside the
//! session and is required to stay inside the bundle the signature covers.
//!
//! So passing the gate means having done steps 2, 3 and 10 of
//! `provision-macos-executor-image.sh`: mint the identity, sign the bundle,
//! stamp the manifest. What it does **not** mean is that the host's own
//! administrator could not arrange all of that deliberately. They could, and no
//! purely local check can say otherwise — the same person can patch this file.
//! The property defended here is that isolated mode never engages by *accident*
//! and never on the strength of an *assertion*: only on a host where the
//! signing work was actually done.
//!
//! # Why there is no `AH_MACOS_ISOLATED_FORCE`
//!
//! There already is an override, and it is the honest one: [`MANIFEST_ENV`]
//! points the gate at a manifest of the operator's choosing. Somebody running a
//! hand-provisioned executor — one with the signed bundle really installed —
//! can point the gate at its manifest and be let through, because everything
//! the gate checks is true of that host. A one-word boolean would be strictly
//! weaker: its entire purpose would be to engage isolated mode on a host where
//! those things are *not* true, which is precisely the accident — a stray
//! export in a shell profile, an environment inherited from a CI job — that the
//! gate exists to stop. An escape hatch whose only use is to reproduce the
//! failure is not an escape hatch.
//!
//! # Why work is dispatched through launchd rather than just run
//!
//! TCC attributes a decision to the *responsible process*, not to the caller.
//! A process spawned from an SSH session is attributed to `sshd`, and the
//! managed image deliberately revokes the base image's blanket `sshd` grant
//! (M0.d), so an `ah` started over SSH is refused Accessibility no matter how
//! it is signed. A launchd job is its own responsible process, so TCC evaluates
//! the job's own code identity — the signed `dev.agentharbor.ah` bundle — and
//! the pre-granted row applies.
//!
//! That is why [`IsolatedSession::dispatch`] writes a per-invocation LaunchAgent
//! whose `ProgramArguments[0]` is the **signed bundle executable itself**.
//! Wrapping it in a shell script would move responsibility onto `/bin/sh` and
//! silently lose the grant, which is exactly the failure mode that is hard to
//! diagnose after the fact.
//!
//! # The two legs
//!
//! Every verb has the same shape:
//!
//! | Where the process runs | What routing means |
//! |------------------------|--------------------|
//! | already inside the session (the dispatched LaunchAgent) | call the `AXUIElement` / `CGEvent` substrate directly |
//! | anywhere else (an SSH child, the admin account) | `launchctl bootstrap gui/<uid>` a job that runs the same verb, and collect its JSON |
//!
//! [`IsolatedSession::running_inside`] tells the two apart, and the dispatched
//! job carries [`IN_SESSION_ENV`] so the inner leg can never recurse into a
//! second dispatch.
//!
//! # Why the reader is `AXUIElement` and not Appium Mac2
//!
//! [`super::provider`] routes macOS current-user reads through Appium Mac2.
//! Mac2 is XCTest: `WebDriverAgentMac` needs a **full Xcode**, and the managed
//! executor image's base ships Command Line Tools only. Inside the isolated
//! session the tree therefore comes from [`super::macos_substrate::desktop_tree`],
//! which speaks the same [`AccessibilityNode`] vocabulary — the two macOS
//! readers share [`super::macos_substrate::normalize_role`] and the
//! `/{app}/{role}[{index}]` path scheme precisely so a caller cannot tell which
//! one produced a tree.
//!
//! # Build the guest fresh; never re-provision one that has already logged in
//!
//! The image's Setup Assistant suppression works by seeding the executor
//! account's `com.apple.SetupAssistant.plist` **before that account's first
//! console login**. Build the image the documented way — with
//! `nix/vm-recipes/macos-executor/build-macos-executor-image.sh --name <fresh>`,
//! onto a guest cloned from the pinned base — and the suppression lands in time:
//! the account logs straight into Aqua, no `Setup Assistant -MiniBuddyYes`
//! process exists in the session, and every control the fixture's golden
//! contract names is reachable through `AXUIElement`.
//!
//! Re-running the provisioner against a *long-lived* guest whose executor
//! account has already reached the login window does not, and cannot: Setup
//! Assistant has already claimed a full-screen `loginwindow` window at layer
//! 2004, and from inside that session an application's `AXWindows` answers
//! `count = 1` with an element that is `CFEqual` to the *application* and
//! returns `kAXErrorAttributeUnsupported` (`-25205`) for position, size and
//! subrole. That looks exactly like "the reader is broken" or "this macOS build
//! vends no window element", and it is neither — it is a stale guest. Do not
//! debug [`super::macos_substrate`] for it; delete the guest and build a fresh
//! one.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_domain_types::desktop_artifacts::ArtifactManifest;
use ah_domain_types::desktop_protocol::AccessibilityNode;
use anyhow::{Context, Result, anyhow, bail};

use super::isolated_dispatch_files as files;
use super::macos_substrate::{MacAppSummary, WindowInfo};

/// Set in the dispatched LaunchAgent's environment. Its presence means "this
/// process *is* the in-session leg"; it is what stops a dispatch from
/// dispatching again.
pub const IN_SESSION_ENV: &str = "AH_MACOS_ISOLATED_IN_SESSION";

/// Overrides the image manifest location, for tests and for images that stage
/// the bundle somewhere else.
pub const MANIFEST_ENV: &str = "AH_MACOS_ISOLATED_MANIFEST";

/// Where `provision-macos-executor-image.sh` writes the manifest.
pub const DEFAULT_MANIFEST: &str = "/opt/agent-harbor/image-manifest.json";

/// The one image family macOS isolated mode is supported on in version 1.
///
/// Mirrors `id` in `nix/vm-recipes/macos-executor/image.json`, which is where
/// the provisioner reads it from when it stamps the manifest. The two spellings
/// are held together by the M3.c session-contract suite rather than by hand.
pub const IMAGE_FAMILY: &str = "macos-executor";

/// Manifest schema versions this build knows how to read.
///
/// Mirrors `schemaVersion` in `image.json`. A future image that changes what
/// the manifest asserts bumps it, and an `ah` that predates the change refuses
/// rather than interpreting the new document with the old rules.
const SUPPORTED_SCHEMA_VERSIONS: &[u64] = &[1];

/// The isolation mechanism M0.c Stage B measured and M3.c is scoped to.
///
/// This is the clause that makes the gate mean "isolated" rather than merely
/// "provisioned": console auto-login for the executor account is what puts the
/// single Aqua session in *its* hands instead of the operator's. A manifest
/// claiming some other mechanism describes an arrangement nobody has measured.
const SUPPORTED_MECHANISM: &str = "console-auto-login";

/// The code identity the managed image signs its bundle with, and that its TCC
/// rows are keyed to.
///
/// Mirrors `bundle.identifier` in `image.json`. Compiled in **on purpose**: it
/// is the one clause of the bundle check that is not read out of the manifest,
/// so a hand-written manifest cannot move the target to an identity its author
/// happens to be able to produce. See [`verify_installed_bundle`].
pub const BUNDLE_IDENTIFIER: &str = "dev.agentharbor.ah";

/// What the designated requirement of a bundle signed the way step 3 of
/// `provision-macos-executor-image.sh` signs it begins with.
///
/// Mirrors `bundle.designatedRequirementPrefix` in `image.json`. The
/// `certificate leaf = H"…"` clause is the load-bearing half, but note what
/// carries the weight: not that a bundle *prints* this sentence, but that it
/// **satisfies** it. A designated requirement is a sentence the signer chose,
/// and `codesign --sign - -r=…` lets an ad-hoc signature choose this one; what
/// no ad-hoc signature has is a certificate chain for the system to evaluate it
/// against. So this constant is used twice — to recognise the shape, and to
/// rebuild the requirement that [`ProvisionedHost::bundle_code_identity`] makes
/// the code prove.
const DESIGNATED_REQUIREMENT_PREFIX: &str =
    "identifier \"dev.agentharbor.ah\" and certificate leaf = H\"";

/// The tool the bundle check consults. Absolute: this runs inside a LaunchAgent
/// whose `PATH` is launchd's, not a login shell's.
const CODESIGN: &str = "/usr/bin/codesign";

/// Shared (1777) directory isolated captures are written into. Each dispatch's
/// own plist and stdout/stderr live in a private root-owned subdirectory of it
/// (see [`super::isolated_dispatch_files`]).
const DISPATCH_DIR: &str = "/var/tmp/agent-harbor/isolated";

/// How long a dispatched job may take before the dispatch is declared failed.
/// Generous: a cold AX read of a whole desktop is seconds, but a session that
/// has just come up is still starting hundreds of services.
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(180);

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// The managed executor image's long-lived Aqua session, as described by the
/// image manifest the provisioner wrote.
#[derive(Debug, Clone)]
pub struct IsolatedSession {
    /// The dedicated executor account (`agent-harbor`).
    pub account: String,
    /// Its uid — the `<uid>` in `gui/<uid>` and `launchctl asuser <uid>`.
    pub uid: u32,
    /// The bundle directory itself — what `codesign` sealed, and therefore what
    /// the gate verifies. The executable inside it is what gets *run*; the
    /// signature covers the bundle.
    pub bundle_path: PathBuf,
    /// The signed bundle executable. Dispatched jobs run *this* path, because
    /// it is the code identity TCC holds the grant for.
    pub bundle_executable: PathBuf,
    /// The bundle identifier the grants are keyed to.
    pub identifier: String,
}

/// Path of the image manifest this process should read.
pub fn manifest_path() -> PathBuf {
    std::env::var_os(MANIFEST_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_MANIFEST))
}

impl IsolatedSession {
    /// Read the session out of an already-vetted manifest document.
    ///
    /// Deliberately *not* the gate: [`resolve`] decides whether the document is
    /// the managed image's at all, and only then asks this for the session's
    /// coordinates. Keeping the two apart is what lets the gate be unit-tested
    /// without a provisioned image on disk.
    pub fn from_manifest_value(doc: &serde_json::Value) -> Result<Self> {
        let account = doc["account"]["name"]
            .as_str()
            .ok_or_else(|| anyhow!("manifest has no account.name"))?
            .to_string();
        // The provisioner writes the uid as a string (it comes out of `dscl`),
        // but a hand-written manifest may well use a number. Accept both rather
        // than making the caller guess.
        let uid = match &doc["account"]["uid"] {
            serde_json::Value::String(s) => s.trim().parse::<u32>().ok(),
            serde_json::Value::Number(n) => n.as_u64().map(|v| v as u32),
            _ => None,
        }
        .ok_or_else(|| anyhow!("manifest has no usable account.uid"))?;
        let bundle_path = doc["bundle"]["path"]
            .as_str()
            .ok_or_else(|| anyhow!("manifest has no bundle.path"))?;
        let identifier = doc["bundle"]["identifier"]
            .as_str()
            .ok_or_else(|| anyhow!("manifest has no bundle.identifier"))?
            .to_string();
        // The manifest records the bundle directory; the executable inside it
        // is the stable `Contents/MacOS/ah` the provisioner installs.
        //
        // The gate verifies the signature of the bundle *directory*, so the
        // program that is dispatched has to be a file that signature covers.
        // `bundle.executable` is a manifest field, and a manifest field is
        // something a forger writes: `"../../../../bin/sh"` would have the gate
        // vouch for the signed bundle and then launch a shell in the executor's
        // Aqua session. Only a plain relative path descending into the bundle
        // is accepted.
        let bundle_executable = match doc["bundle"]["executable"].as_str() {
            Some(rel) => {
                let rel = Path::new(rel);
                if rel.as_os_str().is_empty()
                    || !rel.components().all(|c| matches!(c, std::path::Component::Normal(_)))
                {
                    return Err(anyhow!(
                        "manifest bundle.executable '{}' is not a plain path inside the bundle",
                        rel.display()
                    ));
                }
                PathBuf::from(bundle_path).join(rel)
            }
            None => PathBuf::from(bundle_path).join("Contents/MacOS/ah"),
        };

        Ok(Self {
            account,
            uid,
            bundle_path: PathBuf::from(bundle_path),
            bundle_executable,
            identifier,
        })
    }

    /// Whether the `gui/<uid>` domain exists — i.e. the account actually holds
    /// an Aqua session right now.
    ///
    /// This is the one property that cannot be inferred from the image: the
    /// manifest describes what was provisioned, `gui/<uid>` describes what is
    /// logged in.
    pub fn is_live(&self) -> bool {
        std::process::Command::new("/bin/launchctl")
            .args(["print", &format!("gui/{}", self.uid)])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Whether this process is the in-session leg.
    ///
    /// Authoritative signal is [`IN_SESSION_ENV`], which [`Self::dispatch`]
    /// sets on the job it creates. The euid comparison is the fallback for a
    /// process a human started inside the session by hand, and it is checked
    /// second so an explicit `AH_MACOS_ISOLATED_IN_SESSION=0` can force the
    /// dispatching leg for testing.
    pub fn running_inside(&self) -> bool {
        match std::env::var(IN_SESSION_ENV).as_deref() {
            Ok("1") => return true,
            Ok("0") => return false,
            _ => {}
        }
        current_euid() == self.uid
    }
}

/// Whether the caller selected the macOS isolated backend.
///
/// Deliberately explicit rather than inferred from "a manifest exists": the
/// managed image also runs current-user automation during provisioning, and a
/// command must not silently change which session it drives.
pub fn selected() -> bool {
    matches!(
        std::env::var("AH_DESKTOP_SESSION_BACKEND").as_deref(),
        Ok("macos-isolated")
    )
}

// ---------------------------------------------------------------------------
// The image-family gate
// ---------------------------------------------------------------------------

/// The host facts the gate consults.
///
/// Behind a trait rather than read straight out of `std::fs`, for one reason:
/// a gate whose only proof is "run it on a guest" is a gate nobody ever sees
/// refuse, and a refusal that is never exercised is indistinguishable from a
/// `true`. With this, both directions are a unit test — see
/// `the_gate_refuses_a_host_that_is_not_the_managed_image`.
pub(crate) trait ImageEvidence {
    /// The manifest's bytes, or the io error that explains their absence.
    fn read_manifest(&self, path: &Path) -> std::io::Result<Vec<u8>>;

    /// The code identity of the bundle installed at `bundle` **on this host**,
    /// as the system's own code-signing machinery reads it — or the reason
    /// there is none.
    ///
    /// Not "does a file exist there". A manifest copied off a guest still
    /// parses and still names a path; so does a manifest somebody wrote from
    /// scratch, and `touch` will satisfy a path either way. What cannot be
    /// satisfied that cheaply is a *signature*, which is why this returns the
    /// signature rather than a boolean — [`verify_installed_bundle`] then
    /// weighs it against an expectation the manifest does not get a vote in.
    ///
    /// An implementation returns an identity only when the code at `bundle`
    /// has been made to **satisfy** whatever certificate its designated
    /// requirement names — not merely to print it. A designated requirement is
    /// a sentence the signer chose, and an ad-hoc signature can choose one that
    /// names a certificate it does not have; see
    /// [`ProvisionedHost::bundle_code_identity`] for the measurement.
    fn bundle_code_identity(&self, bundle: &Path) -> Result<BundleCodeIdentity, String>;
}

/// What `codesign` says about the bundle that is really on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BundleCodeIdentity {
    /// `CDHash=` — the hash of the code directory, i.e. of the sealed contents.
    pub cdhash: String,
    /// `designated => …` — the requirement the signature designates for itself.
    /// A certificate-signed bundle names its leaf certificate. An ad-hoc one
    /// *left to itself* names its cdhash, but `codesign --sign -` accepts
    /// `-r=`, so an ad-hoc signature can seal any sentence it likes — including
    /// one naming a leaf it holds no certificate for — and print it back
    /// uncommented. So this string is what the signature **claims**, never
    /// evidence for the claim: see [`verify_installed_bundle`], which makes the
    /// bundle *satisfy* a requirement rebuilt from the compiled-in prefix.
    pub designated_requirement: String,
}

/// The real host.
pub(crate) struct ProvisionedHost;

impl ImageEvidence for ProvisionedHost {
    fn read_manifest(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn bundle_code_identity(&self, bundle: &Path) -> Result<BundleCodeIdentity, String> {
        // Step 0. Everything below runs `codesign` on a path that came out of
        // `bundle.path` in the document being judged, and then reads what
        // `codesign` printed. That makes the *path* an input channel into the
        // output, and macOS filenames may contain newlines — so a path is
        // vetted before it is ever passed to the tool. See
        // [`vetted_bundle_path`] for the attack this closes.
        let bundle = vetted_bundle_path(bundle)?;
        let bundle_arg = bundle.to_string_lossy().into_owned();

        // Step 1 is a *verification* rather than a read: the seal has to be
        // intact (`--verify`), it has to cover everything in the bundle
        // (`--strict`, so extra unsealed content is not "valid"), and the code
        // has to satisfy the identity this build is compiled against (`-R`).
        // Note what is *not* in that requirement string: any value read out of
        // the manifest.
        let verify = run_codesign(&[
            "--verify".into(),
            "--strict".into(),
            format!("-R=identifier \"{BUNDLE_IDENTIFIER}\""),
            bundle_arg.clone(),
        ])?;
        if !verify.ok {
            return Err(first_line(verify.diagnostic()));
        }

        // Step 2 reads back what that now-verified signature actually is.
        // `-r-` writes the requirement to **stdout** and `-d` writes its
        // descriptive fields — including `Executable=<the path>` — to
        // **stderr**. The two are kept apart on purpose: the requirement is
        // parsed out of the stream the caller-supplied path never reaches.
        let shown = run_codesign(&[
            "-d".into(),
            "-r-".into(),
            "--verbose=4".into(),
            bundle_arg.clone(),
        ])?;
        let designated_requirement = sealed_designated_requirement(&shown.stdout)?;

        // Step 3 is the anchor, and it is a verification rather than a string
        // comparison for a reason measured on macOS 26.5: an **ad-hoc**
        // signature can *claim* any designated requirement it likes.
        // `codesign --sign - -r='designated => identifier "dev.agentharbor.ah"
        // and certificate leaf = H"<anything>"'` seals that sentence into the
        // signature, and `codesign -d -r-` then prints it with no `#` marker,
        // indistinguishable from a real one. What it cannot do is *satisfy* it:
        // there is no certificate chain behind an ad-hoc signature, so asking
        // the system to evaluate the requirement against the code fails.
        //
        // The requirement evaluated here is rebuilt by this binary out of
        // [`DESIGNATED_REQUIREMENT_PREFIX`] and the 40 or 64 hex digits
        // [`certificate_leaf_hash`] validated — never the requirement string as
        // printed, which would let a forger append `or cdhash H"<mine>"` and
        // have the system agree.
        if let Some(leaf) = certificate_leaf_hash(&designated_requirement) {
            let proof = run_codesign(&[
                "--verify".into(),
                "--strict".into(),
                format!("-R={DESIGNATED_REQUIREMENT_PREFIX}{leaf}\""),
                bundle_arg.clone(),
            ])?;
            if !proof.ok {
                return Err(format!(
                    "it designates `{designated_requirement}` and does not satisfy that \
                     requirement ({}) — a signature that names a certificate leaf it has no \
                     certificate for is an ad-hoc signature wearing the requirement as a costume",
                    first_line(proof.diagnostic()),
                ));
            }
        }

        // The cdhash is read from the descriptive stream, which is now safe to
        // scrape because step 0 established that the only caller-supplied text
        // in it is a path with no control characters in it. It is still
        // validated as hex: it is about to be compared against a manifest
        // field, and a comparison between two pieces of junk succeeds as
        // readily as one between two hashes.
        let cdhash = shown
            .stderr
            .lines()
            .find_map(|line| line.strip_prefix("CDHash="))
            .map(|v| v.trim().to_string())
            .ok_or_else(|| format!("{CODESIGN} reported no CDHash for it"))?;
        if !is_hash_literal(&cdhash) {
            return Err(format!(
                "{CODESIGN} reported `CDHash={cdhash}` for it, which is not a hash"
            ));
        }

        Ok(BundleCodeIdentity {
            cdhash,
            designated_requirement,
        })
    }
}

/// The bundle path, canonicalized, with the shapes that would let the *path*
/// speak through the output of the tool being asked about it refused.
///
/// This is the fix for a forgery that worked: `bundle.path` is a string out of
/// the manifest — the document the gate is judging — and `codesign -d` prints
/// `Executable=<that path>` on the first line of its output. A path containing
/// a newline therefore writes whatever the forger likes onto its own line of
/// that output. A bundle ad-hoc-signed at a path named
/// `X\ndesignated => identifier "…" and certificate leaf = H"…"\nY.app`
/// made the old line-scraping check read the injected sentence as the bundle's
/// designated requirement, and isolated mode engaged on an ordinary
/// workstation — returning the operator's own Aqua session.
///
/// Both halves matter. Canonicalizing means the path handed to `codesign` is
/// absolute (so it can never be read as an option) and is the one the
/// filesystem agrees exists; the control-character refusal is what keeps the
/// path from being a second channel into anything parsed downstream. The
/// canonical form is re-checked because a symlink can resolve to a name the
/// first check never saw.
fn vetted_bundle_path(bundle: &Path) -> Result<PathBuf, String> {
    reject_control_characters(bundle)?;
    let canonical = std::fs::canonicalize(bundle)
        .map_err(|e| format!("{} does not resolve on this host ({e})", bundle.display()))?;
    reject_control_characters(&canonical)?;
    Ok(canonical)
}

fn reject_control_characters(path: &Path) -> Result<(), String> {
    if path.to_string_lossy().contains(|c: char| c.is_control()) {
        return Err(format!(
            "its path contains a control character, which is not a path this image installs \
             anything at — and a name carrying a newline writes extra lines into the output of \
             the very tool being asked about it (the path is {path:?})"
        ));
    }
    Ok(())
}

/// The designated requirement `codesign` read **out of the signature**, from
/// the stdout of `codesign -d -r-`.
///
/// Rejects the comment form outright rather than stripping it. `# designated
/// => …` is precisely how `codesign` says it *derived* a requirement instead
/// of finding one sealed in, and every ad-hoc signature that was not given an
/// explicit `-r` says it. Stripping the marker throws away the one signal in
/// the output that distinguishes the two.
fn sealed_designated_requirement(stdout: &str) -> Result<String, String> {
    let mut sealed: Option<String> = None;
    for line in stdout.lines() {
        if let Some(derived) = line.strip_prefix("# designated => ") {
            return Err(format!(
                "{CODESIGN} *derived* its designated requirement (`{}`) rather than reading one \
                 out of the signature — the leading `#` is how it says so, and it says so for \
                 every ad-hoc signature. Step 3 of the provisioner seals a requirement in",
                derived.trim(),
            ));
        }
        if let Some(requirement) = line.strip_prefix("designated => ") {
            if sealed.is_some() {
                return Err(format!(
                    "{CODESIGN} printed more than one designated requirement for it"
                ));
            }
            sealed = Some(requirement.trim().to_string());
        }
    }
    sealed.ok_or_else(|| format!("{CODESIGN} reported no designated requirement for it"))
}

/// The leaf-certificate hash a designated requirement names — if the
/// requirement is *exactly* the sentence step 3 of the provisioner produces and
/// nothing else.
///
/// A whole-string match rather than a prefix test, and that is the point: a
/// requirement of the form `…certificate leaf = H"<junk>" or cdhash H"<mine>"`
/// begins with the prefix, so a prefix test accepts it, and the trailing clause
/// is one an ad-hoc signature satisfies. The returned hash is the only text
/// from the signature this module ever splices back into a requirement
/// expression, which is why its alphabet is checked here and not trusted from
/// `codesign`.
pub(crate) fn certificate_leaf_hash(requirement: &str) -> Option<&str> {
    let hash = requirement.strip_prefix(DESIGNATED_REQUIREMENT_PREFIX)?.strip_suffix('"')?;
    is_hash_literal(hash).then_some(hash)
}

/// SHA-1 or SHA-256, spelled in hex and nothing else.
fn is_hash_literal(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A `codesign` run: whether it succeeded, and what it printed on each stream.
///
/// The two streams are kept apart rather than concatenated. `codesign -d`
/// writes its descriptive fields (including the *path it was given*) to stderr
/// and `-r-` writes the requirement to stdout, so merging them puts
/// caller-supplied text into the stream the requirement is parsed from — which
/// is exactly the injection [`vetted_bundle_path`] describes.
struct CodesignRun {
    ok: bool,
    stdout: String,
    stderr: String,
}

impl CodesignRun {
    /// What to quote back to a human when the run failed. `codesign` reports
    /// failures on stderr; stdout is the fallback for the rare tool that does
    /// not.
    fn diagnostic(&self) -> &str {
        if self.stderr.trim().is_empty() {
            &self.stdout
        } else {
            &self.stderr
        }
    }
}

/// Run `codesign`, distinguishing "the tool said no" from "the tool did not
/// run".
///
/// The two must not collapse into each other. `codesign` missing is an image
/// that cannot be checked, not an image that failed the check, and a refusal
/// that says the wrong one of those sends whoever reads it to rebuild a guest
/// that was fine.
fn run_codesign(args: &[String]) -> Result<CodesignRun, String> {
    use ah_process_output::ReliableOutput;
    let output = std::process::Command::new(CODESIGN)
        .args(args)
        .reliable_output()
        .map_err(|e| format!("{CODESIGN} could not be run ({e}) — this host cannot verify it"))?;
    Ok(CodesignRun {
        ok: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// One refusal, so every way of failing the gate explains the same thing.
///
/// The `why` half is not decoration. "No manifest found" reads like a missing
/// file to go and create; what has actually happened is that isolated mode was
/// asked for on a machine where the only Aqua session belongs to the person
/// asking, and engaging would have driven *their* desktop while calling it
/// isolated.
fn refuse(what: &str) -> anyhow::Error {
    anyhow!(
        "refusing AH_DESKTOP_SESSION_BACKEND=macos-isolated: {what}.\n\
         macOS isolated mode is supported only on the managed executor image family \
         ('{IMAGE_FAMILY}') in version 1. A macOS host admits exactly one Aqua session, so \
         off that image family the session this backend would drive is the operator's own — \
         it would type into your windows and capture your screen while reporting that it was \
         isolated. Build a guest with \
         nix/vm-recipes/macos-executor/build-macos-executor-image.sh and run there, or set \
         {MANIFEST_ENV} to the provisioned-state manifest of a host that really is one \
         (the image writes it to {DEFAULT_MANIFEST})."
    )
}

/// Whether `doc` is the managed executor image's own provisioned-state manifest.
///
/// Every clause keys on something `provision-macos-executor-image.sh` actually
/// establishes and records, rather than on a hostname or a guess:
///
/// * `image.id` / `image.schemaVersion` — stamped from `image.json`'s own `id`
///   and `schemaVersion` by step 10 of the provisioner.
/// * `isolatedSession.mechanism` — the console auto-login the provisioner
///   configures in step 9, which is *why* the single session is the executor's.
///
/// All three are the document describing itself, which is why they are not the
/// whole gate: [`verify_installed_bundle`] adds the clause whose expectation
/// this binary carries rather than reads.
fn ensure_managed_executor_image(doc: &serde_json::Value, path: &Path) -> Result<()> {
    let image = &doc["image"];
    match image["id"].as_str() {
        Some(IMAGE_FAMILY) => {}
        Some(other) => {
            return Err(refuse(&format!(
                "the manifest at {} describes image family '{other}'",
                path.display()
            )));
        }
        None => {
            return Err(refuse(&format!(
                "the manifest at {} names no image family at all (no image.id) — either it is \
                 not a managed executor image's manifest, or it is a guest provisioned before \
                 the identity was stamped and needs rebuilding",
                path.display()
            )));
        }
    }

    match image["schemaVersion"].as_u64() {
        Some(version) if SUPPORTED_SCHEMA_VERSIONS.contains(&version) => {}
        Some(version) => {
            return Err(refuse(&format!(
                "the manifest at {} declares schema version {version}, which this build does \
                 not read (it understands {SUPPORTED_SCHEMA_VERSIONS:?})",
                path.display()
            )));
        }
        None => {
            return Err(refuse(&format!(
                "the manifest at {} declares no image.schemaVersion",
                path.display()
            )));
        }
    }

    match doc["isolatedSession"]["mechanism"].as_str() {
        Some(SUPPORTED_MECHANISM) => {}
        other => {
            return Err(refuse(&format!(
                "the manifest at {} says its isolated session is established by {}, not \
                 '{SUPPORTED_MECHANISM}' — which is the only mechanism measured to put the \
                 host's single Aqua session in the executor account's hands",
                path.display(),
                other.map(|m| format!("'{m}'")).unwrap_or_else(|| "nothing".to_string()),
            )));
        }
    }

    Ok(())
}

/// The gate: the isolated session this host offers, or a refusal that says why
/// it offers none.
///
/// Split from [`active`] on the [`ImageEvidence`] seam so both directions are
/// testable off a guest.
pub(crate) fn resolve(evidence: &dyn ImageEvidence, path: &Path) -> Result<IsolatedSession> {
    let bytes = evidence.read_manifest(path).map_err(|e| {
        refuse(&format!(
            "no managed executor image manifest could be read at {} ({e})",
            path.display()
        ))
    })?;
    let doc: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
        refuse(&format!(
            "the manifest at {} is not JSON ({e})",
            path.display()
        ))
    })?;

    ensure_managed_executor_image(&doc, path)?;

    let session = IsolatedSession::from_manifest_value(&doc).map_err(|e| {
        refuse(&format!(
            "the manifest at {} could not be interpreted: {e:#}",
            path.display()
        ))
    })?;

    // The last clause, and the only one that is not the manifest agreeing with
    // itself: the signed bundle it names has to be really installed, really
    // signed, and really Agent Harbor's identity.
    verify_installed_bundle(evidence, &doc, &session, path)?;

    Ok(session)
}

/// The non-declarative half of the gate: what is on the disk of *this* host.
///
/// # What the manifest is allowed to decide, and what it is not
///
/// Everything [`ensure_managed_executor_image`] weighs is a claim the manifest
/// makes about itself, so a manifest and a `touch` could satisfy all of it —
/// the file the manifest names is a path the manifest chose. The two clauses
/// below are the ones whose expectation is **compiled into this binary** from
/// `image.json` rather than read out of the document being judged:
///
/// * [`BUNDLE_IDENTIFIER`] — the code identity, passed to `codesign -R` and
///   compared against `bundle.identifier`. A manifest naming some other
///   identity is refused rather than checked against itself.
/// * [`DESIGNATED_REQUIREMENT_PREFIX`] — the shape of a signature made with a
///   code-signing *certificate*. [`certificate_leaf_hash`] requires the whole
///   requirement to be that sentence and nothing further, and
///   [`ProvisionedHost::bundle_code_identity`] has already made the code
///   *satisfy* the rebuilt requirement rather than merely print it. An ad-hoc
///   signature — the cheap way to make `codesign --verify` succeed on a bundle
///   anybody assembled — can claim a certificate leaf via `-r=…`, but has no
///   certificate chain for that evaluation to succeed against.
///
/// The manifest's own `bundle.cdhash` and `bundle.designatedRequirement` are
/// then required to match what is on disk. Those two *are* forger-chosen
/// values, and they are not load-bearing on their own — they are here so a
/// manifest cannot be paired with a bundle it does not describe (a stale
/// manifest beside a re-signed bundle, or a real manifest beside a different
/// app), which is a mismatch a real host never has.
///
/// # What this is and is not
///
/// It is proof that the bundle Agent Harbor would dispatch into the session is
/// the one the image signs — so passing the gate now requires doing steps 2, 3
/// and 10 of `provision-macos-executor-image.sh`, not writing ten lines of
/// JSON. It is **not** a boundary against the machine's own administrator:
/// somebody willing to mint a code-signing identity and make it trusted — which
/// needs their own authentication rather than root as such — can sign a bundle
/// as `dev.agentharbor.ah` and describe it truthfully, and there is no local check
/// that could say otherwise — they can also just patch this function out. The
/// property being defended is that isolated mode cannot engage by *accident* or
/// by *assertion*, only by provisioning.
fn verify_installed_bundle(
    evidence: &dyn ImageEvidence,
    doc: &serde_json::Value,
    session: &IsolatedSession,
    path: &Path,
) -> Result<()> {
    if session.identifier != BUNDLE_IDENTIFIER {
        return Err(refuse(&format!(
            "the manifest at {} names bundle identity '{}', and macOS isolated mode is only \
             defined for '{BUNDLE_IDENTIFIER}' — the identity this image signs and its TCC rows \
             are keyed to",
            path.display(),
            session.identifier,
        )));
    }

    let identity = evidence.bundle_code_identity(&session.bundle_path).map_err(|why| {
        refuse(&format!(
            "the manifest at {} describes a signed Agent Harbor bundle at {}, and this host \
                 has no such thing: {why}",
            path.display(),
            session.bundle_path.display(),
        ))
    })?;

    if certificate_leaf_hash(&identity.designated_requirement).is_none() {
        return Err(refuse(&format!(
            "the bundle at {} designates itself `{}`, which is not a signature made with a \
             code-signing certificate — such a signature designates exactly \
             `{DESIGNATED_REQUIREMENT_PREFIX}<hash>\"` and nothing further. An ad-hoc signature \
             seals whatever it is pointed at and brings no certificate with it, so it is not \
             evidence of a provisioned executor image",
            session.bundle_path.display(),
            identity.designated_requirement,
        )));
    }

    let recorded_cdhash = doc["bundle"]["cdhash"].as_str().unwrap_or_default().trim();
    if !recorded_cdhash.eq_ignore_ascii_case(&identity.cdhash) {
        return Err(refuse(&format!(
            "the manifest at {} records cdhash {} for the bundle at {}, which is really {} — the \
             manifest and the bundle on this host are not describing each other",
            path.display(),
            if recorded_cdhash.is_empty() {
                "nothing"
            } else {
                recorded_cdhash
            },
            session.bundle_path.display(),
            identity.cdhash,
        )));
    }

    let recorded_requirement =
        doc["bundle"]["designatedRequirement"].as_str().unwrap_or_default().trim();
    if recorded_requirement != identity.designated_requirement {
        return Err(refuse(&format!(
            "the manifest at {} records designated requirement `{recorded_requirement}` for the \
             bundle at {}, which really designates `{}`",
            path.display(),
            session.bundle_path.display(),
            identity.designated_requirement,
        )));
    }

    Ok(())
}

/// The isolated session to route through, or `None` when the caller did not ask
/// for one.
///
/// Errors — rather than returning `None` — when the backend *was* selected but
/// this host is not a managed executor image, because silently falling back to
/// the operator's own desktop is the one outcome an isolated-mode caller must
/// never get.
pub fn active() -> Result<Option<IsolatedSession>> {
    if !selected() {
        return Ok(None);
    }
    if !cfg!(target_os = "macos") {
        bail!("AH_DESKTOP_SESSION_BACKEND=macos-isolated is a macOS-only backend");
    }
    Ok(Some(resolve(&ProvisionedHost, &manifest_path())?))
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

impl IsolatedSession {
    /// Run `ah <args>` inside the isolated session and return its stdout.
    ///
    /// The choreography is `launchctl bootstrap gui/<uid>` — see the module
    /// docs for why a launchd job rather than a plain `launchctl asuser` exec.
    pub fn dispatch(&self, args: &[String]) -> Result<String> {
        if !self.is_live() {
            bail!(
                "the executor account '{}' holds no Aqua session (gui/{} does not exist). \
                 On the managed image the session is established by console auto-login at \
                 boot; check /Library/Preferences/com.apple.loginwindow autoLoginUser.",
                self.account,
                self.uid,
            );
        }

        let label = format!(
            "dev.agentharbor.desktop-isolated.{}",
            uuid::Uuid::new_v4().simple()
        );
        // The shared directory stays 1777 (`--output` captures land there and
        // the session's account writes them), so nothing the dispatch itself
        // needs lives in it directly: each dispatch gets a private, root-owned
        // directory inside it, and every file is created exclusively and
        // without following links, with owner and mode set on the descriptor.
        // See `isolated_dispatch_files` for what the by-path version allowed.
        let shared = files::prepare_shared_dir(Path::new(DISPATCH_DIR))
            .with_context(|| format!("prepare the dispatch directory {DISPATCH_DIR}"))?;
        let dir = files::create_private_dir(&shared, &label).with_context(|| {
            format!(
                "create the private dispatch directory {}/{label}",
                shared.display()
            )
        })?;

        // launchd creates StandardOutPath/StandardErrorPath as *root*; a job
        // running as another user then cannot open them and dies with
        // `EX_CONFIG` (78) and no message anywhere. Create them first and hand
        // them to the account. (Same trap the M0.d doctor job documents.)
        let job_output = |name: &str| {
            files::create_job_output(&dir, name, self.uid, None)
                .with_context(|| format!("create {name} for {} in {}", self.account, dir.display()))
        };
        let out_path = job_output("job.out")?;
        let err_path = job_output("job.err")?;

        let plist_path = files::write_new_file(
            &dir,
            &format!("{label}.plist"),
            self.job_plist(&label, args, &out_path, &err_path).as_bytes(),
            files::PLIST_MODE,
        )
        .with_context(|| format!("write the dispatch job into {}", dir.display()))?;

        let domain = format!("gui/{}", self.uid);
        // A previous run of the same label cannot exist (the label carries a
        // fresh uuid), but booting out first is free and keeps a retried
        // dispatch from tripping over a half-reaped job.
        let _ = launchctl(&["bootout", &format!("{domain}/{label}")]);
        let bootstrap = launchctl(&["bootstrap", &domain, &plist_path.to_string_lossy()])?;
        if !bootstrap.status.success() {
            bail!(
                "launchctl bootstrap {domain} {} failed: {}",
                plist_path.display(),
                String::from_utf8_lossy(&bootstrap.stderr).trim(),
            );
        }

        let outcome = self.await_job(&domain, &label);
        let _ = launchctl(&["bootout", &format!("{domain}/{label}")]);

        let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
        let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();

        match outcome {
            Ok(0) => {
                // Leave the plist behind only on failure; a successful dispatch
                // should not accumulate files in the guest.
                let _ = std::fs::remove_file(&plist_path);
                let _ = std::fs::remove_file(&out_path);
                let _ = std::fs::remove_file(&err_path);
                let _ = std::fs::remove_dir(&dir);
                Ok(stdout)
            }
            Ok(code) => bail!(
                "`ah {}` exited {code} inside the isolated session (gui/{}): {}",
                args.join(" "),
                self.uid,
                first_line(&stderr),
            ),
            Err(e) => bail!(
                "`ah {}` did not complete inside the isolated session (gui/{}): {e}{}",
                args.join(" "),
                self.uid,
                if stderr.trim().is_empty() {
                    String::new()
                } else {
                    format!("; stderr: {}", first_line(&stderr))
                },
            ),
        }
    }

    /// The per-invocation LaunchAgent.
    ///
    /// `ProgramArguments[0]` is the signed bundle executable *by design*: it is
    /// the code identity the image's TCC rows are keyed to, and it is what
    /// makes the job its own responsible process.
    fn job_plist(&self, label: &str, args: &[String], out: &Path, err: &Path) -> String {
        let mut program_args = String::new();
        program_args.push_str(&format!(
            "<string>{}</string>",
            xml_escape(&self.bundle_executable.to_string_lossy())
        ));
        for arg in args {
            program_args.push_str(&format!("<string>{}</string>", xml_escape(arg)));
        }
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array>{program_args}</array>
<key>RunAtLoad</key><true/>
<key>AbandonProcessGroup</key><false/>
<key>EnvironmentVariables</key><dict>
  <key>{in_session}</key><string>1</string>
  <key>AH_DESKTOP_SESSION_BACKEND</key><string>macos-isolated</string>
  <key>{manifest_env}</key><string>{manifest}</string>
</dict>
<key>StandardOutPath</key><string>{out}</string>
<key>StandardErrorPath</key><string>{err}</string>
</dict></plist>
"#,
            label = xml_escape(label),
            program_args = program_args,
            in_session = IN_SESSION_ENV,
            manifest_env = MANIFEST_ENV,
            manifest = xml_escape(&manifest_path().to_string_lossy()),
            out = xml_escape(&out.to_string_lossy()),
            err = xml_escape(&err.to_string_lossy()),
        )
    }

    /// Poll `launchctl print` until the job reports an exit code.
    ///
    /// A `RunAtLoad` one-shot stays in the domain after it exits, with
    /// `last exit code = N`, which is the only place launchd publishes the
    /// status of a job it was not asked to keep alive.
    fn await_job(&self, domain: &str, label: &str) -> Result<i32> {
        let deadline = Instant::now() + DISPATCH_TIMEOUT;
        let target = format!("{domain}/{label}");
        loop {
            let printed = launchctl(&["print", &target])?;
            let text = String::from_utf8_lossy(&printed.stdout);
            if let Some(code) = parse_last_exit_code(&text) {
                return Ok(code);
            }
            if !printed.status.success() && !text.contains("state = ") {
                // The job vanished before publishing a status. launchd reaps a
                // one-shot that was booted out from under it this way.
                bail!("the dispatched job disappeared from {domain} before reporting a status");
            }
            if Instant::now() >= deadline {
                bail!("timed out after {}s", DISPATCH_TIMEOUT.as_secs());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// `last exit code = 0`, or `last exit code = 78: EX_CONFIG`.
///
/// The parse is shared with `ah server autostart status`, which reads the same
/// line for its startup service: one reading of launchd's spelling, so the two
/// cannot disagree about a status.
pub(crate) fn parse_last_exit_code(printed: &str) -> Option<i32> {
    ah_core::resident::autostart::parse_launchctl_last_exit_code(printed)
}

fn launchctl(args: &[&str]) -> Result<std::process::Output> {
    use ah_process_output::ReliableOutput;
    std::process::Command::new("/bin/launchctl")
        .args(args)
        .reliable_output()
        .with_context(|| format!("run launchctl {}", args.join(" ")))
}

fn first_line(text: &str) -> String {
    text.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("<no output>")
        .trim()
        .to_string()
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn current_euid() -> u32 {
    // SAFETY: geteuid(2) takes no arguments and has no failure mode.
    unsafe { libc::geteuid() }
}

// ---------------------------------------------------------------------------
// The argv each verb dispatches
// ---------------------------------------------------------------------------
//
// A dispatched job's argv is the contract between the outer and inner legs, and
// a mistake in it does not surface at the call site — it surfaces as a clap
// usage error written into a log file inside a guest, minutes later. So the
// spellings live in pure functions that `argv_the_cli_accepts` re-parses
// through the real `ah` parser.

pub(crate) fn tree_argv(app: Option<&str>, max_depth: u32) -> Vec<String> {
    let mut args = vec![
        "desktop".to_string(),
        "tree".to_string(),
        "--json".to_string(),
        "--max-depth".to_string(),
        max_depth.to_string(),
    ];
    if let Some(app) = app {
        args.push("--app".to_string());
        args.push(app.to_string());
    }
    args
}

/// `ah desktop sr-start` in the M3.b2 notification mode.
///
/// `--backend notification` is spelled out rather than left to `auto` on
/// purpose: the dispatched leg re-resolves the backend on the guest, and on an
/// image where the provider path is available `auto` would send the inner leg
/// down the M3.b1 path instead — turning a fallback test into a silent retest
/// of the thing it is meant to stand in for.
pub(crate) fn sr_start_notification_argv(app: &str, seconds: u64, socket: &Path) -> Vec<String> {
    vec![
        "desktop".to_string(),
        "sr-start".to_string(),
        "--backend".to_string(),
        "notification".to_string(),
        "--app".to_string(),
        app.to_string(),
        "--duration".to_string(),
        seconds.to_string(),
        "--socket".to_string(),
        socket.to_string_lossy().to_string(),
        "--json".to_string(),
    ]
}

pub(crate) fn action_argv(path: &str, action: &str, value: Option<&str>) -> Vec<String> {
    // `ah desktop action <path> <action>` — both positional.
    let mut args = vec![
        "desktop".to_string(),
        "action".to_string(),
        path.to_string(),
        action.to_string(),
    ];
    if let Some(value) = value {
        args.push("--value".to_string());
        args.push(value.to_string());
    }
    args
}

pub(crate) fn type_argv(text: &str) -> Vec<String> {
    vec!["desktop".to_string(), "type".to_string(), text.to_string()]
}

pub(crate) fn key_argv(combo: &str) -> Vec<String> {
    vec!["desktop".to_string(), "key".to_string(), combo.to_string()]
}

pub(crate) fn click_argv(x: f64, y: f64, button: &str) -> Vec<String> {
    vec![
        "desktop".to_string(),
        "click".to_string(),
        x.to_string(),
        y.to_string(),
        "--button".to_string(),
        button.to_string(),
    ]
}

/// `ah desktop screenshot` (M3.d).
///
/// `--json` is always spelled out, whatever the outer leg was asked for: the
/// dispatch boundary carries an [`ArtifactManifest`], and the outer leg decides
/// separately how to render it. A human-formatted inner leg would make the
/// outer one scrape prose for a path.
pub(crate) fn screenshot_argv(output: &Path, region: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "desktop".to_string(),
        "screenshot".to_string(),
        "--json".to_string(),
        "--output".to_string(),
        output.to_string_lossy().into_owned(),
    ];
    if let Some(region) = region {
        args.push("--region".to_string());
        args.push(region.to_string());
    }
    args
}

/// `ah desktop record` (M3.d).
pub(crate) fn record_argv(output: &Path, duration_secs: f64) -> Vec<String> {
    vec![
        "desktop".to_string(),
        "record".to_string(),
        "--json".to_string(),
        "--duration".to_string(),
        duration_secs.to_string(),
        "--output".to_string(),
        output.to_string_lossy().into_owned(),
    ]
}

/// `ah desktop windows`.
///
/// The *filters travel with the dispatch* rather than being applied to the
/// result on the way back. Both spellings would give the same answer, but only
/// this one keeps the inner leg the single authority on what a filter means —
/// an outer leg that re-implemented `--workspace` would be a second matcher
/// that could drift from the first, and the drift would show up as a window
/// list that is subtly wrong rather than as a failure.
///
/// `--json` is spelled out whatever the outer leg was asked for, exactly as for
/// the captures: what crosses the boundary is a typed listing, and the outer
/// leg decides separately how to render it.
pub(crate) fn windows_argv(
    app: Option<&str>,
    focused: bool,
    workspace: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "desktop".to_string(),
        "windows".to_string(),
        "--json".to_string(),
    ];
    if let Some(app) = app {
        args.push("--app".to_string());
        args.push(app.to_string());
    }
    if focused {
        args.push("--focused".to_string());
    }
    if let Some(workspace) = workspace {
        args.push("--workspace".to_string());
        args.push(workspace.to_string());
    }
    args
}

/// `ah desktop list-apps`.
pub(crate) fn list_apps_argv() -> Vec<String> {
    vec![
        "desktop".to_string(),
        "list-apps".to_string(),
        "--json".to_string(),
    ]
}

// ---------------------------------------------------------------------------
// The routed verbs
// ---------------------------------------------------------------------------

impl IsolatedSession {
    /// The accessibility tree of `app` (or the whole isolated desktop).
    pub async fn fetch_tree(&self, app: Option<&str>, max_depth: u32) -> Result<AccessibilityNode> {
        if self.running_inside() {
            let app = app.map(str::to_string);
            return tokio::task::spawn_blocking(move || {
                super::macos_substrate::desktop_tree(app.as_deref(), max_depth)
            })
            .await?;
        }
        let stdout = self.dispatch(&tree_argv(app, max_depth))?;
        serde_json::from_str(&stdout).with_context(|| {
            format!(
                "parse the accessibility tree the isolated session produced ({} bytes)",
                stdout.len()
            )
        })
    }

    /// Invoke an accessibility action on the element at `path`.
    pub async fn perform_action(
        &self,
        path: &str,
        action: &str,
        value: Option<&str>,
    ) -> Result<()> {
        if self.running_inside() {
            let (path, action, value) = (
                path.to_string(),
                action.to_string(),
                value.map(str::to_string),
            );
            return tokio::task::spawn_blocking(move || {
                let element = super::macos_substrate::element_at_path(&path)?;
                match action.as_str() {
                    "set_value" => {
                        let value = value.ok_or_else(|| anyhow!("set_value needs a --value"))?;
                        element.set_string_attribute("AXValue", &value)
                    }
                    "focus" => element.set_focused(),
                    other => element.perform_action(&ax_action_name(other)),
                }
            })
            .await?;
        }
        self.dispatch(&action_argv(path, action, value)).map(|_| ())
    }

    /// Type `text` at the isolated session's keyboard focus.
    pub async fn type_text(&self, text: &str) -> Result<()> {
        if self.running_inside() {
            let text = text.to_string();
            return tokio::task::spawn_blocking(move || super::macos_substrate::type_text(&text))
                .await?;
        }
        self.dispatch(&type_argv(text)).map(|_| ())
    }

    /// Press a key combination in the isolated session.
    pub async fn press_key(&self, combo: &str) -> Result<()> {
        if self.running_inside() {
            let combo = combo.to_string();
            return tokio::task::spawn_blocking(move || super::macos_substrate::press_key(&combo))
                .await?;
        }
        self.dispatch(&key_argv(combo)).map(|_| ())
    }

    /// Click at absolute coordinates inside the isolated session.
    pub async fn click_at(&self, x: f64, y: f64, button: &str) -> Result<()> {
        if self.running_inside() {
            let button = button.to_string();
            return tokio::task::spawn_blocking(move || {
                super::macos_substrate::click_at(x, y, &button)
            })
            .await?;
        }
        self.dispatch(&click_argv(x, y, button)).map(|_| ())
    }

    /// Capture a screenshot of the isolated session's display (M3.d).
    ///
    /// Unlike the input verbs, this one has *no* in-session shortcut: it is
    /// only ever called from the dispatching leg, because the capture the
    /// in-session leg performs is the ordinary `ah desktop screenshot` code
    /// path in [`super::capture`] and routing back through here would dispatch
    /// a job from inside a job.
    pub async fn screenshot(
        &self,
        output: &Path,
        region: Option<&str>,
    ) -> Result<ArtifactManifest> {
        let stdout = self.dispatch(&screenshot_argv(output, region))?;
        parse_capture_manifest(&stdout, "screenshot")
    }

    /// List the isolated session's windows.
    ///
    /// Like the captures and unlike the input verbs, there is no in-session
    /// shortcut here: the caller ([`super::windows::WindowsArgs`]) only reaches
    /// this from the dispatching leg, because the in-session leg *is* the
    /// ordinary `ah desktop windows` code path and routing it back through here
    /// would dispatch a job from inside a job.
    pub async fn list_windows(
        &self,
        app: Option<&str>,
        focused: bool,
        workspace: Option<&str>,
    ) -> Result<Vec<WindowInfo>> {
        let stdout = self.dispatch(&windows_argv(app, focused, workspace))?;
        parse_window_listing(&stdout)
    }

    /// List the applications with a GUI presence in the isolated session.
    pub async fn list_apps(&self) -> Result<Vec<MacAppSummary>> {
        let stdout = self.dispatch(&list_apps_argv())?;
        parse_app_listing(&stdout)
    }

    /// Record the isolated session's display for `duration_secs` (M3.d).
    pub async fn record(&self, output: &Path, duration_secs: f64) -> Result<ArtifactManifest> {
        // Refuse here rather than after a 3-second round trip into the guest:
        // the inner leg would reject it too, but as an exit code and a line in
        // a log file inside a VM.
        let _ = super::macos_capture::video_argv(output, duration_secs)?;
        let stdout = self.dispatch(&record_argv(output, duration_secs))?;
        parse_capture_manifest(&stdout, "recording")
    }
}

/// Re-parse the window listing the in-session leg printed.
///
/// Same discipline as [`parse_capture_manifest`], and strictly stronger:
/// [`WindowInfo`] is a macOS-local type rather than a shared cross-platform one,
/// so it carries `deny_unknown_fields` and the boundary therefore rejects an
/// *added* field too — the one drift the capture boundary documents that it
/// cannot catch.
fn parse_window_listing(stdout: &str) -> Result<Vec<WindowInfo>> {
    serde_json::from_str(stdout.trim()).with_context(|| {
        format!(
            "parse the window listing the isolated session produced ({} bytes): {}",
            stdout.len(),
            first_line(stdout),
        )
    })
}

/// Re-parse the application listing the in-session leg printed.
fn parse_app_listing(stdout: &str) -> Result<Vec<MacAppSummary>> {
    let apps: Vec<MacAppSummary> = serde_json::from_str(stdout.trim()).with_context(|| {
        format!(
            "parse the application listing the isolated session produced ({} bytes): {}",
            stdout.len(),
            first_line(stdout),
        )
    })?;
    // Launch Services never names a process without a pid. A zero or negative
    // one means the listing was assembled from something other than the
    // enumeration this verb is defined by, and a caller that went on to address
    // that "application" would be addressing nothing.
    if let Some(bad) = apps.iter().find(|app| app.pid <= 0) {
        bail!(
            "the application listing the isolated session produced is invalid: \
             `{}` has pid {}",
            bad.name,
            bad.pid,
        );
    }
    Ok(apps)
}

/// Re-parse the manifest the in-session leg printed.
///
/// The dispatch boundary is where a schema drifts silently, so what crosses it
/// is deserialized through the shared M1.c type rather than read as JSON: an
/// inner leg that *renamed, dropped or mistyped* a field fails here, loudly,
/// instead of being handed to a caller who assumed the common one.
///
/// The one drift this does NOT catch: `ArtifactManifest`/`ArtifactEntry` carry
/// no `deny_unknown_fields`, so an inner leg that merely *added* a macOS-only
/// field would deserialize silently, the extra key being dropped. Catching that
/// needs the attribute on the shared type in `ah-domain-types`, which is a
/// cross-platform decision rather than one to make from the macOS side.
fn parse_capture_manifest(stdout: &str, what: &str) -> Result<ArtifactManifest> {
    let manifest: ArtifactManifest = serde_json::from_str(stdout.trim()).with_context(|| {
        format!(
            "parse the {what} manifest the isolated session produced ({} bytes): {}",
            stdout.len(),
            first_line(stdout),
        )
    })?;
    manifest.validate().map_err(|e| {
        anyhow!("the {what} manifest the isolated session produced is invalid: {e}")
    })?;
    Ok(manifest)
}

/// Translate the provider-neutral action vocabulary into `AXUIElement` action
/// names, so a path+action pair means the same thing through either macOS
/// reader.
fn ax_action_name(action: &str) -> String {
    match action {
        "click" | "activate" | "press" => "AXPress".to_string(),
        "increment" => "AXIncrement".to_string(),
        "decrement" => "AXDecrement".to_string(),
        "confirm" => "AXConfirm".to_string(),
        "cancel" => "AXCancel".to_string(),
        "show_menu" => "AXShowMenu".to_string(),
        other if other.starts_with("AX") => other.to_string(),
        other => format!("AX{}{}", other[..1].to_uppercase(), &other[1..]),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn manifest_uid_is_accepted_as_string_or_number() {
        // The provisioner writes it as a string because it comes out of `dscl`.
        let from_string = IsolatedSession::from_manifest_value(&serde_json::json!({
            "account": { "name": "agent-harbor", "uid": "502" },
            "bundle": { "path": "/opt/agent-harbor/AgentHarbor.app", "identifier": "dev.agentharbor.ah" }
        }))
        .unwrap();
        assert_eq!(from_string.uid, 502);
        assert_eq!(
            from_string.bundle_executable,
            PathBuf::from("/opt/agent-harbor/AgentHarbor.app/Contents/MacOS/ah")
        );

        let from_number = IsolatedSession::from_manifest_value(&serde_json::json!({
            "account": { "name": "agent-harbor", "uid": 502 },
            "bundle": { "path": "/x.app", "identifier": "dev.agentharbor.ah", "executable": "Contents/MacOS/ah" }
        }))
        .unwrap();
        assert_eq!(from_number.uid, 502);
    }

    // -----------------------------------------------------------------------
    // The image-family gate
    // -----------------------------------------------------------------------

    /// A host that is whatever the test says it is.
    struct FakeHost {
        manifest: Option<Vec<u8>>,
        /// What `codesign` would report for each bundle directory. A path that
        /// is not listed has nothing signed at it — which is what a `touch`ed
        /// file, or a path nobody ever installed anything at, looks like.
        signed: Vec<(PathBuf, BundleCodeIdentity)>,
    }

    impl ImageEvidence for FakeHost {
        fn read_manifest(&self, path: &Path) -> std::io::Result<Vec<u8>> {
            self.manifest.clone().ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("{}: No such file or directory", path.display()),
                )
            })
        }

        fn bundle_code_identity(&self, bundle: &Path) -> Result<BundleCodeIdentity, String> {
            self.signed
                .iter()
                .find(|(p, _)| p == bundle)
                .map(|(_, identity)| identity.clone())
                .ok_or_else(|| "code object is not signed at all".to_string())
        }
    }

    const MANIFEST_AT: &str = "/opt/agent-harbor/image-manifest.json";
    const BUNDLE_APP: &str = "/opt/agent-harbor/AgentHarbor.app";
    const BUNDLE_EXE: &str = "/opt/agent-harbor/AgentHarbor.app/Contents/MacOS/ah";

    /// The cdhash and designated requirement of a bundle signed the way step 3
    /// of the provisioner signs it. Both are real values, read back off a
    /// bundle signed with a freshly minted self-signed code-signing identity —
    /// the shape, including the `certificate leaf` clause, is what makes this a
    /// certificate signature rather than an ad-hoc one.
    const PROVISIONED_CDHASH: &str = "951be43ad895fd3db14f559d3deec3c9ea58e565";
    const PROVISIONED_REQUIREMENT: &str = concat!(
        "identifier \"dev.agentharbor.ah\" and certificate leaf = ",
        "H\"d96852dab44adc20235a7acaf6700b16cb2c98bd\""
    );

    /// The document `provision-macos-executor-image.sh` step 10 writes, in the
    /// shape it writes it — `uid` a string because it comes out of `dscl`, and
    /// the `image` block stamped from `image.json`'s own `id`/`schemaVersion`.
    fn provisioned_manifest() -> serde_json::Value {
        serde_json::json!({
            "image": { "id": "macos-executor", "schemaVersion": 1 },
            "provisionedAt": "2026-09-19T00:00:00Z",
            "productVersion": "26.5",
            "buildVersion": "25F71",
            "account": { "name": "agent-harbor", "uid": "502" },
            "bundle": {
                "path": BUNDLE_APP,
                "executable": "Contents/MacOS/ah",
                "identifier": "dev.agentharbor.ah",
                "designatedRequirement": PROVISIONED_REQUIREMENT,
                "cdhash": PROVISIONED_CDHASH
            },
            "isolatedSession": {
                "mechanism": "console-auto-login",
                "autoLoginUser": "agent-harbor",
                "guiDomain": "gui/502",
                "dispatchDirectory": "/var/tmp/agent-harbor/isolated",
                "runner": "/usr/local/bin/ah-isolated"
            }
        })
    }

    /// A managed executor image: it has that manifest, and the bundle the
    /// manifest describes is really signed, with the identity and cdhash it
    /// records, at the path it names.
    fn managed_image(manifest: &serde_json::Value) -> FakeHost {
        FakeHost {
            manifest: Some(serde_json::to_vec(manifest).unwrap()),
            signed: vec![(
                PathBuf::from(BUNDLE_APP),
                BundleCodeIdentity {
                    cdhash: PROVISIONED_CDHASH.to_string(),
                    designated_requirement: PROVISIONED_REQUIREMENT.to_string(),
                },
            )],
        }
    }

    /// On the managed executor image the gate *engages*, and hands back the
    /// session's real coordinates.
    ///
    /// This half is what keeps the refusals below from being vacuous: a gate
    /// that said no to everything would pass every one of them.
    #[test]
    #[serial_test::parallel(env)]
    fn the_gate_engages_on_the_managed_executor_image() {
        let session = resolve(
            &managed_image(&provisioned_manifest()),
            Path::new(MANIFEST_AT),
        )
        .expect("the managed image's own manifest must be accepted");

        assert_eq!(session.account, "agent-harbor");
        assert_eq!(session.uid, 502);
        assert_eq!(session.identifier, "dev.agentharbor.ah");
        assert_eq!(session.bundle_executable, PathBuf::from(BUNDLE_EXE));
    }

    /// Every *document* the gate refuses, as `(what it is, the manifest, the
    /// fragment of the refusal that has to name it)`.
    ///
    /// Shared by the two tests below, and that is the point: the second one
    /// claims to cover *every* refused manifest, and the only way that claim
    /// survives a case being added here is for both to read the same list.
    fn refused_manifests() -> Vec<(&'static str, serde_json::Value, &'static str)> {
        // A guest built before the identity was stamped, or any other JSON
        // document that happens to sit at the manifest path. It parses, it has
        // an account and a bundle, and it is still not this image family.
        let mut unstamped = provisioned_manifest();
        unstamped.as_object_mut().unwrap().remove("image");

        // Some other image recipe's manifest.
        let mut other_family = provisioned_manifest();
        other_family["image"]["id"] = serde_json::json!("macos-ci-runner");

        // A future image whose manifest asserts things this build does not know
        // how to read. Refusing beats interpreting it with the old rules.
        let mut future_schema = provisioned_manifest();
        future_schema["image"]["schemaVersion"] = serde_json::json!(2);

        // The clause that makes the gate mean "isolated" and not merely
        // "provisioned". M0.c Stage B measured this method: it yields a uid-0
        // `loginwindow` session with no `gui/<uid>` for anybody, so an image
        // built on it has no session to dispatch into.
        let mut unmeasured_mechanism = provisioned_manifest();
        unmeasured_mechanism["isolatedSession"]["mechanism"] =
            serde_json::json!("skylight-private-api");

        // The bundle on disk is the one the manifest names, but the requirement
        // the manifest recorded for it is not the one it really carries, so the
        // two were not made from each other.
        let mut rewritten_requirement = provisioned_manifest();
        rewritten_requirement["bundle"]["designatedRequirement"] =
            serde_json::json!("identifier \"dev.agentharbor.ah\" and certificate leaf = H\"aaaa\"");

        // An identity this build is not defined for. The gate does not check
        // the manifest against itself here: `dev.agentharbor.ah` reaches it
        // from `image.json` by way of BUNDLE_IDENTIFIER, so renaming both
        // halves of the manifest in step does not help.
        let mut other_identity = provisioned_manifest();
        other_identity["bundle"]["identifier"] = serde_json::json!("com.example.notah");

        // The manifest with no bundle evidence in it at all: the shape a forger
        // reaches for, because every clause above it is a sentence anybody can
        // type. Recording no cdhash is not a lenient case to be waved through —
        // it is a manifest that declines to say which bundle it describes.
        let mut no_bundle_evidence = provisioned_manifest();
        no_bundle_evidence["bundle"].as_object_mut().unwrap().remove("cdhash");

        vec![
            (
                "a manifest carrying no image-family identity",
                unstamped,
                "names no image family at all",
            ),
            (
                "another image family's manifest",
                other_family,
                "describes image family 'macos-ci-runner'",
            ),
            (
                "a manifest schema this build cannot read",
                future_schema,
                "declares schema version 2",
            ),
            (
                "an isolation mechanism nothing has measured",
                unmeasured_mechanism,
                "'skylight-private-api', not 'console-auto-login'",
            ),
            (
                "a manifest whose recorded requirement is not the bundle's",
                rewritten_requirement,
                "which really designates",
            ),
            (
                "a manifest naming an identity this build is not defined for",
                other_identity,
                "macOS isolated mode is only defined for 'dev.agentharbor.ah'",
            ),
            (
                "a manifest that records no cdhash for the bundle it names",
                no_bundle_evidence,
                "records cdhash nothing",
            ),
        ]
    }

    /// Everything that is *not* the managed executor image is refused, and the
    /// refusal says why and what to do about it.
    ///
    /// The case that matters most is the first: an operator's own Mac, where
    /// `AH_DESKTOP_SESSION_BACKEND=macos-isolated` does not fail to find a
    /// session — there is exactly one Aqua session on a Mac, and it is theirs.
    /// Without this gate the backend engages and drives it while reporting that
    /// it is isolated.
    #[test]
    #[serial_test::parallel(env)]
    fn the_gate_refuses_a_host_that_is_not_the_managed_image() {
        // An operator's laptop: no manifest at all.
        let mut no_image = managed_image(&provisioned_manifest());
        no_image.manifest = None;

        // Not JSON at all.
        let mut corrupt = managed_image(&provisioned_manifest());
        corrupt.manifest = Some(b"<!DOCTYPE html>\n".to_vec());

        // A manifest lifted off a guest and dropped onto a machine that is not
        // one. Every declarative clause passes; the bundle it describes is not
        // there, because a file does not follow the JSON that names it.
        let mut copied_off_a_guest = managed_image(&provisioned_manifest());
        copied_off_a_guest.signed = vec![];

        // The escalation from that: the bundle path is not merely present, it
        // is *sealed* — with an ad-hoc signature, which is the cheapest way to
        // make `codesign --verify` succeed on a directory anybody assembled. It
        // needs no certificate, no keychain and no privileges. What it cannot
        // do is *satisfy* a certificate-leaf requirement — it can seal one, via
        // `codesign --sign - -r=`, and print it back uncommented, which is why
        // this refusal keys on the anchor evaluation rather than on the text.
        // The prefix that evaluation rebuilds from is compiled in from
        // `image.json`, not read from the manifest, so the manifest cannot
        // relax it.
        let mut ad_hoc = managed_image(&provisioned_manifest());
        ad_hoc.signed[0].1.designated_requirement = format!("cdhash H\"{PROVISIONED_CDHASH}\"");

        // A real manifest sitting beside a bundle it does not describe: a
        // manifest kept while the bundle was re-signed, or a genuine manifest
        // copied onto a host that has some other Agent Harbor build installed.
        let mut different_bundle = managed_image(&provisioned_manifest());
        different_bundle.signed[0].1.cdhash = "0".repeat(40);

        let mut cases: Vec<(&str, FakeHost, &str)> = vec![
            (
                "an operator's Mac with no managed image on it",
                no_image,
                "no managed executor image manifest could be read",
            ),
            (
                "a manifest path holding something that is not JSON",
                corrupt,
                "is not JSON",
            ),
            (
                "a manifest copied off a guest onto a machine that is not one",
                copied_off_a_guest,
                "code object is not signed at all",
            ),
            (
                "a bundle assembled by hand and sealed with an ad-hoc signature",
                ad_hoc,
                "is not a signature made with a code-signing certificate",
            ),
            (
                "a manifest sitting beside a bundle it does not describe",
                different_bundle,
                "are not describing each other",
            ),
        ];
        // ... plus every document-level refusal, on a host that is otherwise a
        // perfectly good managed image. Those are the cases where the *only*
        // thing wrong is what the manifest says.
        for (what, manifest, expected) in refused_manifests() {
            cases.push((what, managed_image(&manifest), expected));
        }

        for (what, host, expected) in cases {
            let err = resolve(&host, Path::new(MANIFEST_AT))
                .expect_err(&format!("isolated mode engaged on {what}"));
            let text = format!("{err:#}");
            assert!(
                text.contains(expected),
                "the refusal for {what} does not say why:\n{text}"
            );
            // A bare "no" is not an acceptable refusal. Every one of them has
            // to carry the reason the rule exists and the way out of it,
            // because the operator reading this is looking at a backend that
            // "should" work on any Mac.
            for clause in [
                "macOS isolated mode is supported only on the managed executor image family",
                "the session this backend would drive is the operator's own",
                "build-macos-executor-image.sh",
                MANIFEST_ENV,
            ] {
                assert!(
                    text.contains(clause),
                    "the refusal for {what} is missing `{clause}`:\n{text}"
                );
            }
        }
    }

    /// The gate is the *only* way into the route, so a caller cannot reach a
    /// session by going round it.
    ///
    /// `active()` itself cannot be unit-tested without setting process
    /// environment, but what it delegates to can be, and the one thing that
    /// must never regress is that it delegates at all — that the manifest is
    /// read through [`resolve`] rather than straight into
    /// [`IsolatedSession::from_manifest_value`], which knows nothing about
    /// image families and would accept every document above.
    #[test]
    #[serial_test::parallel(env)]
    fn the_unvetted_parse_would_have_accepted_every_refused_manifest() {
        let refused = refused_manifests();
        assert!(
            refused.len() >= 7,
            "the shared refusal list has shrunk to {} cases; this test is only as \
             strong as that list",
            refused.len()
        );
        for (what, manifest, _) in refused {
            // The parser on its own is perfectly happy with every one of them —
            // which is the point: it is not, and must not be mistaken for, the
            // gate.
            assert!(
                IsolatedSession::from_manifest_value(&manifest).is_ok(),
                "{what} is not a document from_manifest_value accepts, so it does not \
                 demonstrate anything about the difference between the two"
            );
            assert!(
                resolve(&managed_image(&manifest), Path::new(MANIFEST_AT)).is_err(),
                "resolve() must be strictly stronger than from_manifest_value(), and is not \
                 for {what}"
            );
        }
    }

    /// The forgery this gate was rewritten for: ten lines of JSON, a `touch`ed
    /// file at the path they name, and `account.uid` set to the caller's own.
    ///
    /// Before the bundle check became a *signature* check this passed — on an
    /// operator's own Mac it returned that operator's own running applications,
    /// out of that operator's own Aqua session, while reporting that it was
    /// isolated. Nothing in the document is false about the file it names; the
    /// document simply chose the file.
    #[test]
    #[serial_test::parallel(env)]
    fn the_hand_written_manifest_and_a_touched_file_are_refused() {
        // Exactly the shape a forger writes: every declarative clause correct,
        // because every one of them is a sentence anybody can type.
        let forged = serde_json::json!({
            "image": { "id": IMAGE_FAMILY, "schemaVersion": 1 },
            "account": { "name": "operator", "uid": 501 },
            "bundle": {
                "path": "/tmp/forge/AgentHarbor.app",
                "executable": "Contents/MacOS/ah",
                "identifier": BUNDLE_IDENTIFIER
            },
            "isolatedSession": { "mechanism": SUPPORTED_MECHANISM }
        });

        // A `touch`ed file is not a signed bundle, and that is the whole of the
        // difference: `codesign` has nothing to report for the path.
        let touched = FakeHost {
            manifest: Some(serde_json::to_vec(&forged).unwrap()),
            signed: vec![],
        };
        let err = format!(
            "{:#}",
            resolve(&touched, Path::new("/tmp/forge/manifest2.json"))
                .expect_err("the forged manifest engaged isolated mode")
        );
        assert!(err.contains("code object is not signed at all"), "{err}");

        // The next thing a forger tries, and the reason the check is not merely
        // "does codesign verify": ad-hoc signing needs no certificate, no
        // keychain and no privileges, so it would otherwise turn the forgery
        // back into a pass. It can *designate* a certificate leaf — `-r=` seals
        // whatever sentence it is handed — but it cannot satisfy one.
        let ad_hoc_forgery = FakeHost {
            manifest: Some(serde_json::to_vec(&forged).unwrap()),
            signed: vec![(
                PathBuf::from("/tmp/forge/AgentHarbor.app"),
                BundleCodeIdentity {
                    cdhash: PROVISIONED_CDHASH.to_string(),
                    designated_requirement: format!("cdhash H\"{PROVISIONED_CDHASH}\""),
                },
            )],
        };
        let err = format!(
            "{:#}",
            resolve(&ad_hoc_forgery, Path::new("/tmp/forge/manifest2.json"))
                .expect_err("an ad-hoc signature engaged isolated mode")
        );
        assert!(
            err.contains("is not a signature made with a code-signing certificate"),
            "{err}"
        );

        // And even a certificate signature does not rescue a manifest that
        // declines to say which bundle it describes: the forged document above
        // records no cdhash, so there is nothing for the on-disk one to match.
        let certificate_signed = FakeHost {
            manifest: Some(serde_json::to_vec(&forged).unwrap()),
            signed: vec![(
                PathBuf::from("/tmp/forge/AgentHarbor.app"),
                BundleCodeIdentity {
                    cdhash: PROVISIONED_CDHASH.to_string(),
                    designated_requirement: PROVISIONED_REQUIREMENT.to_string(),
                },
            )],
        };
        let err = format!(
            "{:#}",
            resolve(&certificate_signed, Path::new("/tmp/forge/manifest2.json"))
                .expect_err("a manifest recording no cdhash engaged isolated mode")
        );
        assert!(err.contains("records cdhash nothing"), "{err}");

        // And the shape a *prefix* test would let through: the sentence the
        // provisioner produces, with one more clause bolted on that an ad-hoc
        // signature satisfies. The requirement has to be that sentence and
        // nothing further.
        let widened = FakeHost {
            manifest: Some(serde_json::to_vec(&forged).unwrap()),
            signed: vec![(
                PathBuf::from("/tmp/forge/AgentHarbor.app"),
                BundleCodeIdentity {
                    cdhash: PROVISIONED_CDHASH.to_string(),
                    designated_requirement: format!(
                        "{PROVISIONED_REQUIREMENT} or cdhash H\"{PROVISIONED_CDHASH}\""
                    ),
                },
            )],
        };
        let err = format!(
            "{:#}",
            resolve(&widened, Path::new("/tmp/forge/manifest2.json"))
                .expect_err("a widened designated requirement engaged isolated mode")
        );
        assert!(
            err.contains("and nothing further")
                && err.contains(&format!("or cdhash H\"{PROVISIONED_CDHASH}\"")),
            "the refusal should quote the extra clause it objects to:\n{err}"
        );
    }

    /// The requirement parser, at the two boundaries that matter.
    ///
    /// The hash it returns is the only text out of a signature that is ever
    /// spliced back into a requirement expression, so "exactly this sentence"
    /// and "hex, of a hash's length" are both load-bearing.
    #[test]
    #[serial_test::parallel(env)]
    fn only_the_provisioners_own_requirement_names_a_certificate_leaf() {
        assert_eq!(
            certificate_leaf_hash(PROVISIONED_REQUIREMENT),
            Some("d96852dab44adc20235a7acaf6700b16cb2c98bd")
        );
        for rejected in [
            // An ad-hoc signature left to itself.
            "cdhash H\"951be43ad895fd3db14f559d3deec3c9ea58e565\"",
            // The sentence with a clause an ad-hoc signature satisfies.
            concat!(
                "identifier \"dev.agentharbor.ah\" and certificate leaf = ",
                "H\"d96852dab44adc20235a7acaf6700b16cb2c98bd\" or cdhash H\"aa\""
            ),
            // Some other identity's certificate.
            "identifier \"com.example.app\" and certificate leaf = H\"d96852da\"",
            // Not hex, and not a hash's length.
            "identifier \"dev.agentharbor.ah\" and certificate leaf = H\"zzzz\"",
            "identifier \"dev.agentharbor.ah\" and certificate leaf = H\"\"",
        ] {
            assert_eq!(
                certificate_leaf_hash(rejected),
                None,
                "accepted {rejected:?}"
            );
        }
    }

    /// `codesign` comments out a requirement it derived rather than read out of
    /// the signature, and every ad-hoc signature that was not handed an
    /// explicit `-r` gets one. That marker is the signal, not noise.
    #[test]
    #[serial_test::parallel(env)]
    fn a_derived_designated_requirement_is_refused_rather_than_uncommented() {
        let sealed = sealed_designated_requirement(&format!(
            "host => identifier \"com.apple.sh\" and anchor apple\n\
             designated => {PROVISIONED_REQUIREMENT}\n"
        ))
        .expect("a sealed requirement beside a host requirement");
        assert_eq!(sealed, PROVISIONED_REQUIREMENT);

        let why = sealed_designated_requirement(&format!(
            "# designated => cdhash H\"{PROVISIONED_CDHASH}\"\n"
        ))
        .expect_err("a derived requirement was read as if it had been sealed");
        assert!(
            why.contains("rather than reading one out of the signature"),
            "{why}"
        );

        let why = sealed_designated_requirement(&format!(
            "designated => {PROVISIONED_REQUIREMENT}\ndesignated => cdhash H\"aa\"\n"
        ))
        .expect_err("two designated requirements were read as one");
        assert!(
            why.contains("more than one designated requirement"),
            "{why}"
        );

        let why = sealed_designated_requirement("Executable=/opt/agent-harbor/AgentHarbor.app\n")
            .expect_err("a stream with no requirement in it produced one");
        assert!(why.contains("no designated requirement"), "{why}");
    }

    /// `bundle.executable` names the program that is launched *inside* the
    /// executor's Aqua session, and it is a manifest field like any other. The
    /// gate vouches for the signature of the bundle directory, so the program
    /// has to be a file that signature covers.
    #[test]
    #[serial_test::parallel(env)]
    fn the_dispatched_program_cannot_be_pointed_outside_the_signed_bundle() {
        for escape in ["../../../../bin/sh", "/bin/sh", "Contents/../../../sh", ""] {
            let err = IsolatedSession::from_manifest_value(&serde_json::json!({
                "account": { "name": "agent-harbor", "uid": 502 },
                "bundle": {
                    "path": BUNDLE_APP,
                    "executable": escape,
                    "identifier": BUNDLE_IDENTIFIER
                }
            }))
            .map(|s| s.bundle_executable)
            .expect_err(&format!("bundle.executable {escape:?} was accepted"));
            assert!(
                format!("{err:#}").contains("not a plain path inside the bundle"),
                "{err:#}"
            );
        }

        // The shape the provisioner records still works, and still resolves to
        // the signed executable.
        let session = IsolatedSession::from_manifest_value(&provisioned_manifest()).unwrap();
        assert_eq!(session.bundle_executable, PathBuf::from(BUNDLE_EXE));
    }

    // -----------------------------------------------------------------------
    // The same gate, against the real host rather than a fake one
    //
    // The tests above are about the *policy*: given what codesign reports, what
    // does `resolve` do. They would all still pass if `ProvisionedHost` reported
    // the same thing for every path — which is precisely the bug the policy was
    // rewritten for, one layer down. These two close that: they build real
    // bundles on disk and ask the real implementation.
    // -----------------------------------------------------------------------

    /// A directory laid out like a bundle, with a `touch`ed executable in it,
    /// is not a signed bundle — and the real host says so rather than saying
    /// "yes, a file is there".
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn the_real_host_does_not_mistake_a_touched_file_for_a_signed_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = stage_unsigned_bundle(dir.path());

        let why = ProvisionedHost
            .bundle_code_identity(&bundle)
            .expect_err("an unsigned directory was accepted as a signed bundle");
        assert!(
            why.contains("not signed"),
            "the refusal should say the bundle is unsigned, not {why:?}"
        );

        // And the file the old check looked at is really there, so this is the
        // check having changed rather than the fixture being wrong.
        assert!(bundle.join("Contents/MacOS/ah").is_file());
    }

    /// An ad-hoc signature — `codesign --sign -`, which needs no certificate,
    /// no keychain and no privileges — verifies, and is still refused.
    ///
    /// Left to itself it designates its own cdhash, and `codesign` prints that
    /// requirement **commented out** because it derived it rather than reading
    /// it out of the signature. The comment marker is the signal, so the check
    /// rejects the comment form outright instead of stripping it.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn the_real_host_refuses_a_plain_ad_hoc_signature() {
        use ah_process_output::ReliableOutput;
        let dir = tempfile::tempdir().unwrap();
        let bundle = stage_unsigned_bundle(dir.path());
        ad_hoc_sign(&bundle, None);

        // It really is a valid signature of the right identifier — this is the
        // check having a reason to refuse it, not the bundle being broken.
        let verified = std::process::Command::new(CODESIGN)
            .args(["--verify", "--strict"])
            .arg(format!("-R=identifier \"{BUNDLE_IDENTIFIER}\""))
            .arg(&bundle)
            .reliable_output()
            .expect("run codesign");
        assert!(
            verified.status.success(),
            "the ad-hoc fixture does not even verify: {}",
            String::from_utf8_lossy(&verified.stderr)
        );

        let why = ProvisionedHost
            .bundle_code_identity(&bundle)
            .expect_err("an ad-hoc signature was accepted as a provisioned bundle");
        assert!(
            why.contains("rather than reading one out of the signature") && why.contains("cdhash"),
            "the refusal should name the derived requirement, not {why:?}"
        );
    }

    /// The forgery the `# ` marker alone does not stop: `codesign --sign -`
    /// also takes `-r=…`, so an ad-hoc signature can **seal** a designated
    /// requirement naming a certificate leaf it has no certificate for.
    /// `codesign -d -r-` then prints it with no marker, indistinguishable from
    /// a real one — so the check makes the code *satisfy* the requirement
    /// rather than merely print it.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn the_real_host_refuses_an_ad_hoc_signature_that_claims_a_certificate_leaf() {
        use ah_process_output::ReliableOutput;
        let dir = tempfile::tempdir().unwrap();
        let bundle = stage_unsigned_bundle(dir.path());
        let claimed = format!("{DESIGNATED_REQUIREMENT_PREFIX}{PROVISIONED_CDHASH}\"");
        ad_hoc_sign(&bundle, Some(&format!("designated => {claimed}")));

        // The premise: the claim really is sealed in and really does print
        // back uncommented, in exactly the shape a certificate signature has.
        let shown = std::process::Command::new(CODESIGN)
            .args(["-d", "-r-", "--verbose=4"])
            .arg(&bundle)
            .reliable_output()
            .expect("run codesign");
        let printed = String::from_utf8_lossy(&shown.stdout).into_owned();
        assert!(
            printed.lines().any(|l| l == format!("designated => {claimed}")),
            "the ad-hoc bundle did not seal the claimed requirement; stdout was {printed:?}"
        );
        assert_eq!(
            certificate_leaf_hash(&claimed),
            Some(PROVISIONED_CDHASH),
            "the claimed requirement is meant to be the exact certificate shape"
        );

        let why = ProvisionedHost
            .bundle_code_identity(&bundle)
            .expect_err("an ad-hoc signature claiming a certificate leaf was accepted");
        assert!(
            why.contains("does not satisfy that requirement"),
            "the refusal should say the code cannot satisfy its own claim, not {why:?}"
        );
    }

    /// The bypass this check was rewritten for, as a regression test.
    ///
    /// `bundle.path` comes out of the manifest — the document being judged —
    /// and macOS filenames may contain newlines. `codesign -d` prints
    /// `Executable=<that path>` among its output, so a bundle staged at a path
    /// whose *name* contains `\ndesignated => …\n` used to have the check read
    /// the forger's sentence as the bundle's own requirement. With nothing but
    /// an ad-hoc signature — no certificate, no keychain, no privileges — that
    /// engaged isolated mode on an ordinary workstation and returned the
    /// operator's own Aqua session.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn the_real_host_refuses_a_bundle_whose_path_writes_its_own_requirement() {
        let dir = tempfile::tempdir().unwrap();
        let injection =
            format!("X\ndesignated => {DESIGNATED_REQUIREMENT_PREFIX}{PROVISIONED_CDHASH}\"\nY");
        let nest = dir.path().join(&injection);
        std::fs::create_dir_all(&nest).unwrap();
        let bundle = stage_unsigned_bundle(&nest);
        ad_hoc_sign(&bundle, None);

        // The fixture is the attack: the path really does carry the sentence.
        assert!(bundle.to_string_lossy().contains("\ndesignated => "));

        let why = ProvisionedHost
            .bundle_code_identity(&bundle)
            .expect_err("a bundle path carrying a newline was accepted");
        assert!(
            why.contains("control character"),
            "the refusal should name the path, not {why:?}"
        );
    }

    /// `codesign --sign -`, optionally with a designated requirement of the
    /// caller's choosing. Needs no certificate, no keychain and no privileges —
    /// which is the whole reason the three tests above exist.
    #[cfg(target_os = "macos")]
    fn ad_hoc_sign(bundle: &Path, requirement: Option<&str>) {
        use ah_process_output::ReliableOutput;
        let mut cmd = std::process::Command::new(CODESIGN);
        cmd.args(["--force", "--sign", "-", "--identifier", BUNDLE_IDENTIFIER])
            .arg("--timestamp=none");
        if let Some(requirement) = requirement {
            cmd.arg(format!("-r={requirement}"));
        }
        let signed = cmd.arg(bundle).reliable_output().expect("run codesign");
        assert!(
            signed.status.success(),
            "ad-hoc signing failed: {}",
            String::from_utf8_lossy(&signed.stderr)
        );
    }

    /// A minimal `.app` with an unsigned executable in it.
    #[cfg(target_os = "macos")]
    fn stage_unsigned_bundle(root: &Path) -> PathBuf {
        let bundle = root.join("AgentHarbor.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(bundle.join("Contents/MacOS/ah"), b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(
            bundle.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{BUNDLE_IDENTIFIER}</string>
<key>CFBundleName</key><string>AgentHarbor</string>
<key>CFBundleExecutable</key><string>ah</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>
"#
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            bundle.join("Contents/MacOS/ah"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        bundle
    }

    #[test]
    #[serial_test::parallel(env)]
    fn manifest_without_an_account_is_an_error_not_a_default() {
        let err = IsolatedSession::from_manifest_value(&serde_json::json!({
            "bundle": { "path": "/x.app", "identifier": "dev.agentharbor.ah" }
        }))
        .unwrap_err();
        assert!(format!("{err:#}").contains("account.name"), "{err:#}");
    }

    fn session() -> IsolatedSession {
        IsolatedSession {
            account: "agent-harbor".into(),
            uid: 502,
            bundle_path: PathBuf::from(BUNDLE_APP),
            bundle_executable: PathBuf::from(BUNDLE_EXE),
            identifier: "dev.agentharbor.ah".into(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_dispatched_job_runs_the_signed_bundle_itself() {
        // This is the assertion that keeps the TCC grant applying: if
        // ProgramArguments[0] ever becomes a shell or a wrapper, the job's
        // responsible process stops being the signed bundle and the grant is
        // silently lost.
        let plist = session().job_plist(
            "dev.agentharbor.desktop-isolated.test",
            &["desktop".into(), "tree".into(), "--json".into()],
            Path::new("/var/tmp/o"),
            Path::new("/var/tmp/e"),
        );
        let args_start = plist.find("<key>ProgramArguments</key>").expect("no ProgramArguments");
        let first = plist[args_start..].find("<string>").expect("no argv[0]") + args_start;
        assert!(
            plist[first..].starts_with(
                "<string>/opt/agent-harbor/AgentHarbor.app/Contents/MacOS/ah</string>"
            ),
            "argv[0] must be the signed bundle executable:\n{}",
            &plist[first..first + 120.min(plist.len() - first)]
        );
        assert!(plist.contains("<string>desktop</string><string>tree</string>"));
        // And the inner leg must know it is the inner leg.
        assert!(plist.contains(&format!("<key>{IN_SESSION_ENV}</key><string>1</string>")));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn plist_escapes_arguments_that_would_break_the_xml() {
        let plist = session().job_plist(
            "l",
            &[
                "desktop".into(),
                "type".into(),
                "--text".into(),
                "a<b&c\"d".into(),
            ],
            Path::new("/var/tmp/o"),
            Path::new("/var/tmp/e"),
        );
        assert!(
            plist.contains("<string>a&lt;b&amp;c&quot;d</string>"),
            "{plist}"
        );
    }

    /// An abridged but faithfully shaped `launchctl print gui/<uid>/<label>`.
    ///
    /// The status line is deliberately *not* first: the real output is about a
    /// hundred lines and this one sits in the middle, so a parser that stops
    /// scanning at the first line it does not recognise reads every finished
    /// job as "still running" and polls until the dispatch times out. That is
    /// not hypothetical — it is the bug this fixture was written for.
    const LAUNCHCTL_PRINT: &str = "\
gui/502/dev.agentharbor.desktop-isolated.abc = {
\tactive count = 0
\tpath = /var/tmp/agent-harbor/isolated/dev.agentharbor.desktop-isolated.abc.plist
\tstate = not running
\tprogram = /opt/agent-harbor/AgentHarbor.app/Contents/MacOS/ah
\tlast exit code = 0
\tenvironment = {
\t\tAH_MACOS_ISOLATED_IN_SESSION => 1
\t}
}";

    #[test]
    #[serial_test::parallel(env)]
    fn exit_code_is_read_from_the_middle_of_launchctl_print() {
        assert_eq!(parse_last_exit_code(LAUNCHCTL_PRINT), Some(0));
        assert_eq!(
            parse_last_exit_code(
                &LAUNCHCTL_PRINT.replace("last exit code = 0", "last exit code = 78: EX_CONFIG")
            ),
            Some(78)
        );
        // A job that has not run yet must not be read as success.
        assert_eq!(
            parse_last_exit_code(
                &LAUNCHCTL_PRINT.replace("last exit code = 0", "last exit code = (never exited)")
            ),
            None
        );
        // ... and one that is still running publishes no status line at all.
        assert_eq!(
            parse_last_exit_code(
                &LAUNCHCTL_PRINT
                    .replace("\tlast exit code = 0\n", "")
                    .replace("state = not running", "state = running")
            ),
            None
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn every_argv_the_dispatcher_builds_is_one_the_cli_accepts() {
        // The outer leg hands these to a LaunchAgent inside a guest. A flag that
        // does not exist surfaces there as a clap usage error in a log file
        // minutes later, with the dispatch reported only as a non-zero exit —
        // so the spellings are re-parsed here through the real `ah` parser.
        use clap::Parser;

        for argv in [
            tree_argv(None, 10),
            tree_argv(Some("Fixture"), 3),
            action_argv("/Fixture/window[0]/push button[2]", "click", None),
            action_argv("/Fixture/window[0]/text[0]", "set_value", Some("hello")),
            type_argv("hello world"),
            key_argv("cmd+c"),
            click_argv(12.0, 34.5, "left"),
            screenshot_argv(Path::new("/var/tmp/agent-harbor/isolated/shot.png"), None),
            screenshot_argv(
                Path::new("/var/tmp/agent-harbor/isolated/shot.png"),
                Some("0,0,320,240"),
            ),
            record_argv(Path::new("/var/tmp/agent-harbor/isolated/clip.mov"), 3.0),
            windows_argv(None, false, None),
            windows_argv(Some("Fixture"), true, Some("/Users/agent-harbor/work")),
            list_apps_argv(),
        ] {
            let mut command = vec!["ah".to_string()];
            command.extend(argv.iter().cloned());
            crate::Cli::try_parse_from(&command)
                .unwrap_or_else(|e| panic!("`ah {}` is not valid: {e}", argv.join(" ")));
        }
    }

    /// The dispatched capture must always ask the inner leg for JSON,
    /// regardless of how the outer leg was invoked. If it ever stopped, the
    /// outer leg would be parsing "Screenshot saved to ..." as a manifest.
    #[test]
    #[serial_test::parallel(env)]
    fn a_dispatched_capture_always_asks_for_json() {
        for argv in [
            screenshot_argv(Path::new("/var/tmp/shot.png"), None),
            record_argv(Path::new("/var/tmp/clip.mov"), 3.0),
        ] {
            assert!(
                argv.contains(&"--json".to_string()),
                "{} must carry --json",
                argv.join(" ")
            );
            // And the output path must survive verbatim: the outer leg tells
            // the caller where the file is, and it learns that from here.
            assert!(
                argv.iter().any(|a| a.starts_with("/var/tmp/")),
                "{} lost its --output",
                argv.join(" ")
            );
        }
    }

    /// A manifest that does not satisfy the shared M1.c schema must not cross
    /// the dispatch boundary. This is the check that keeps `ah desktop
    /// screenshot` on macOS describing its artifacts in the same vocabulary
    /// Linux does.
    #[test]
    #[serial_test::parallel(env)]
    fn a_manifest_that_is_not_the_shared_schema_does_not_cross_the_boundary() {
        let good = r#"{
          "sessionId": "macos-isolated-agent-harbor",
          "hostId": "guest",
          "artifactsDir": "/var/tmp/agent-harbor/isolated",
          "artifacts": [{
            "type": "screenshot",
            "path": "/var/tmp/agent-harbor/isolated/shot.png",
            "mimeType": "image/png",
            "createdAt": "2026-09-19T00:00:00Z",
            "dimensions": [1024, 768],
            "sizeBytes": 65536
          }]
        }"#;
        let manifest = parse_capture_manifest(good, "screenshot").unwrap();
        assert_eq!(manifest.artifacts[0].dimensions, Some([1024, 768]));

        // A screenshot with no dimensions is exactly what a capture that never
        // decoded would report, and the schema says it is not a screenshot.
        let dimensionless = good.replace("\"dimensions\": [1024, 768],", "");
        let err = parse_capture_manifest(&dimensionless, "screenshot").unwrap_err().to_string();
        assert!(err.contains("must have dimensions"), "{err}");

        // Prose instead of JSON — what a dispatched leg that stopped honouring
        // `--json` would print.
        let err = parse_capture_manifest("Screenshot saved to /var/tmp/shot.png\n", "screenshot")
            .unwrap_err()
            .to_string();
        assert!(err.contains("parse the screenshot manifest"), "{err}");
    }

    /// The dispatched listings must ask for JSON and must carry their filters
    /// into the guest. Either omission is silent: without `--json` the outer leg
    /// parses "3 window(s) found." as a listing, and without the filters it
    /// reports the *whole* session's windows to a caller who asked for one
    /// application's focused window — an answer that is wrong rather than
    /// missing, which is the failure shape this route exists to prevent.
    #[test]
    #[serial_test::parallel(env)]
    fn a_dispatched_listing_always_asks_for_json_and_carries_its_filters() {
        for argv in [windows_argv(None, false, None), list_apps_argv()] {
            assert!(
                argv.contains(&"--json".to_string()),
                "{} must carry --json",
                argv.join(" ")
            );
        }

        let filtered = windows_argv(Some("Fixture"), true, Some("/work/branch-a"));
        for expected in [
            "--app",
            "Fixture",
            "--focused",
            "--workspace",
            "/work/branch-a",
        ] {
            assert!(
                filtered.contains(&expected.to_string()),
                "{} lost {expected}",
                filtered.join(" ")
            );
        }
        // ... and a flag that was not asked for must not appear: `--focused`
        // takes no value, so a dispatcher that always passed it would narrow
        // every listing to one window and look like an empty desktop.
        assert!(
            !windows_argv(Some("Fixture"), false, None).contains(&"--focused".to_string()),
            "--focused was invented"
        );
    }

    /// A window listing that is not [`WindowInfo`] must not cross the dispatch
    /// boundary. The `deny_unknown_fields` clause is the half the capture
    /// boundary cannot have: `ArtifactManifest` is shared cross-platform, so an
    /// inner leg that merely *added* a field deserializes there silently. These
    /// types are macOS-local, so an added field fails here.
    #[test]
    #[serial_test::parallel(env)]
    fn a_window_listing_that_is_not_the_shared_shape_does_not_cross_the_boundary() {
        let good = r#"[{
          "app": "Fixture",
          "title": "Agent Harbor Fixture",
          "document": null,
          "focused": true,
          "bounds": [0.0, 0.0, 480.0, 320.0]
        }]"#;
        let windows = parse_window_listing(good).unwrap();
        assert_eq!(windows[0].app, "Fixture");
        assert!(windows[0].focused);
        assert_eq!(windows[0].bounds, Some([0.0, 0.0, 480.0, 320.0]));

        // Prose instead of JSON — what an inner leg that stopped honouring
        // `--json` prints. This is the same shape as the human rendering the
        // verb emits without the flag, so it is not a hypothetical.
        let err = parse_window_listing(
            "Fixture: \"Agent Harbor Fixture\" *focused*\n\n1 window(s) found.\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("parse the window listing"), "{err}");

        // A renamed field: `app` is not optional, so this cannot pass as an
        // entry with a default.
        let renamed = good.replace("\"app\"", "\"application\"");
        assert!(
            parse_window_listing(&renamed).is_err(),
            "a renamed field crossed"
        );

        // A mistyped field: bounds as strings is what a leg that stringified
        // its geometry would emit, and the numbers would then be unusable.
        let mistyped = good.replace(
            "[0.0, 0.0, 480.0, 320.0]",
            "[\"0\", \"0\", \"480\", \"320\"]",
        );
        assert!(
            parse_window_listing(&mistyped).is_err(),
            "a mistyped field crossed"
        );

        // An added field: caught here, unlike at the capture boundary.
        let extended = good.replace(
            "\"focused\": true",
            "\"focused\": true, \"axSubrole\": \"AXStandardWindow\"",
        );
        assert!(
            parse_window_listing(&extended).is_err(),
            "an added field crossed"
        );
    }

    /// The same, for `list-apps`, plus the one semantic clause: Launch Services
    /// never names a process without a pid, so a listing that carries one is
    /// not the enumeration this verb is defined by.
    #[test]
    #[serial_test::parallel(env)]
    fn an_application_listing_that_is_not_the_shared_shape_does_not_cross_the_boundary() {
        let good = r#"[{ "name": "Fixture", "pid": 1234 }]"#;
        let apps = parse_app_listing(good).unwrap();
        assert_eq!(
            apps,
            vec![MacAppSummary {
                name: "Fixture".into(),
                pid: 1234
            }]
        );

        let err = parse_app_listing("Fixture (pid 1234)\n\n1 application(s).\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("parse the application listing"), "{err}");

        let err = parse_app_listing(r#"[{ "name": "Fixture", "pid": 0 }]"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("has pid 0"), "{err}");

        // The Linux `AppInfo` shape, which is what a leg that reached for the
        // cross-platform-looking type would print. There is no shared schema
        // here, and silently accepting the other one would invent the claim
        // that there is.
        let linux_shape =
            r#"[{ "name": "Fixture", "role": "application", "states": [], "childCount": 1 }]"#;
        assert!(
            parse_app_listing(linux_shape).is_err(),
            "the Linux shape crossed"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn action_vocabulary_maps_onto_ax_action_names() {
        assert_eq!(ax_action_name("click"), "AXPress");
        assert_eq!(ax_action_name("activate"), "AXPress");
        assert_eq!(ax_action_name("AXRaise"), "AXRaise");
        assert_eq!(ax_action_name("show_menu"), "AXShowMenu");
    }
}
