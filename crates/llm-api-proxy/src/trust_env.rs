// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-scoped trust injection for an intercepting proxy's CA.
//!
//! An agent routed through `llm-api-proxy` must trust the proxy's CA, and
//! only that process should: Agent Harbor never touches the system trust
//! store. Each agent runtime reads its extra roots from a different place, so
//! the launch sets the variables that runtime honours
//! (`specs/LLM-Request-Capture.md` § Process-Scoped Trust Injection):
//!
//! - `NODE_EXTRA_CA_CERTS` (Node.js): the CA certificate alone. Node *adds*
//!   these to its bundled roots
//!   (<https://nodejs.org/api/cli.html#node_extra_ca_certsfile>).
//! - `SSL_CERT_FILE` / `CURL_CA_BUNDLE` (OpenSSL, curl, Go on Linux, rustls
//!   native-roots): these *replace* the default roots, so they point at an
//!   **augmented bundle** — the host's existing roots followed by the CA — so
//!   the agent's other TLS traffic keeps working
//!   (<https://docs.openssl.org/3.0/man3/SSL_CTX_load_verify_locations/>).
//! - `CODEX_CA_CERTIFICATE` (Codex CLI): the CA certificate alone.
//! - `GOOSE_CA_CERT_PATH` (Goose): the CA certificate alone. Goose adds it to
//!   its provider client's roots on every platform (Goose 1.50.1
//!   `providers/api_client.rs`, decision Q53 in
//!   `specs/3rd-Party-Agents/Goose.md`); its platform verifier ignores
//!   `SSL_CERT_FILE` on macOS, so without it Goose refuses the CA there
//!   (`specs/SSH-Remote-Sessions.md` SRS-AREQ4).
//!
//! The builder here is shared by the local `raw-tls-mitm-launch` path and the
//! remote-proxy launch (`specs/Remote-LLM-Proxy-Launch.md` § Client side, step 2),
//! which must produce exactly the same environment for a given CA.

use std::path::{Path, PathBuf};

use ah_domain_types::AgentSoftware;

/// `NODE_EXTRA_CA_CERTS`: extra roots Node.js appends to its bundled store.
pub const NODE_EXTRA_CA_CERTS: &str = "NODE_EXTRA_CA_CERTS";
/// `CURL_CA_BUNDLE`: the root bundle curl and several HTTP clients load.
pub const CURL_CA_BUNDLE: &str = "CURL_CA_BUNDLE";
/// `SSL_CERT_FILE`: OpenSSL's default root bundle location override.
pub const SSL_CERT_FILE: &str = "SSL_CERT_FILE";
/// `CODEX_CA_CERTIFICATE`: the Codex CLI's extra-CA override.
pub const CODEX_CA_CERTIFICATE: &str = "CODEX_CA_CERTIFICATE";
/// `GOOSE_CA_CERT_PATH`: Goose's extra root for its provider client.
pub const GOOSE_CA_CERT_PATH: &str = "GOOSE_CA_CERT_PATH";

/// File name of the augmented bundle written into the launch's output dir.
pub const AUGMENTED_BUNDLE_FILE_NAME: &str = "ca-bundle.pem";

/// Which trust variables a launch injects.
///
/// Mirrors the `--inject-node-extra-ca`, `--inject-curl-ca`,
/// `--inject-codex-ca` and `--inject-goose-ca` flags of
/// `llm-api-proxy raw-tls-mitm-launch`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrustEnvFlags {
    /// Set `NODE_EXTRA_CA_CERTS` to the CA certificate.
    pub node_extra_ca: bool,
    /// Set `CURL_CA_BUNDLE` and `SSL_CERT_FILE` to the augmented bundle.
    pub curl_ca: bool,
    /// Set `CODEX_CA_CERTIFICATE` to the CA certificate.
    pub codex_ca: bool,
    /// Set `GOOSE_CA_CERT_PATH` to the CA certificate.
    pub goose_ca: bool,
}

impl TrustEnvFlags {
    /// The trust variables each agent's runtime needs.
    ///
    /// Node-based agents (Claude Code, Gemini CLI) read only
    /// `NODE_EXTRA_CA_CERTS`; Codex additionally honours its own variable and
    /// shells out to OpenSSL-based tools; Goose and Grok are native binaries
    /// that load an OpenSSL-style bundle, and Goose additionally its own
    /// variable, the one its macOS verifier honours. Unknown agents get the
    /// Node and bundle variables, which cover the common runtimes.
    pub fn for_agent(agent: AgentSoftware) -> Self {
        let (node_extra_ca, curl_ca, codex_ca, goose_ca) = match agent {
            AgentSoftware::Claude | AgentSoftware::Gemini => (true, false, false, false),
            AgentSoftware::Codex | AgentSoftware::CloudCodex => (true, true, true, false),
            AgentSoftware::CursorCli | AgentSoftware::Opencode | AgentSoftware::Qwen => {
                (true, true, false, false)
            }
            AgentSoftware::Goose => (false, true, false, true),
            AgentSoftware::Grok => (false, true, false, false),
            _ => (true, true, false, false),
        };
        Self {
            node_extra_ca,
            curl_ca,
            codex_ca,
            goose_ca,
        }
    }

    /// Every variable either set of flags injects.
    ///
    /// A generic launcher (an ACP client) that knows which agent it starts
    /// adds that agent's variables to its own, so the agent behind it trusts
    /// the CA exactly as its own launch would make it.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            node_extra_ca: self.node_extra_ca || other.node_extra_ca,
            curl_ca: self.curl_ca || other.curl_ca,
            codex_ca: self.codex_ca || other.codex_ca,
            goose_ca: self.goose_ca || other.goose_ca,
        }
    }
}

/// The trust environment for one launch: the variable assignments, in the
/// order they are applied, and the augmented bundle they may reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustEnv {
    assignments: Vec<(&'static str, PathBuf)>,
    augmented_bundle: Option<PathBuf>,
}

impl TrustEnv {
    /// Build the trust environment for `ca_cert_path`, writing the augmented
    /// bundle (when `flags.curl_ca` is set) into `out_dir`.
    ///
    /// The host roots come from [`default_root_ca_bundle_candidates`], which
    /// reads this process's environment.
    pub fn build(
        ca_cert_path: &Path,
        out_dir: &Path,
        flags: TrustEnvFlags,
    ) -> std::io::Result<Self> {
        Self::build_with_root_candidates(
            ca_cert_path,
            out_dir,
            flags,
            default_root_ca_bundle_candidates(ca_cert_path),
        )
    }

    /// [`TrustEnv::build`] with an explicit list of host root bundles, for
    /// callers (and tests) that must not depend on the process environment.
    pub fn build_with_root_candidates(
        ca_cert_path: &Path,
        out_dir: &Path,
        flags: TrustEnvFlags,
        root_candidates: impl IntoIterator<Item = PathBuf>,
    ) -> std::io::Result<Self> {
        let mut assignments = Vec::new();
        let mut augmented_bundle = None;
        if flags.node_extra_ca {
            assignments.push((NODE_EXTRA_CA_CERTS, ca_cert_path.to_path_buf()));
        }
        if flags.curl_ca {
            // The bundle is only written when something points at it, exactly
            // as the pre-extraction launch path did.
            let bundle =
                write_augmented_ca_bundle_from_candidates(ca_cert_path, out_dir, root_candidates)?;
            assignments.push((CURL_CA_BUNDLE, bundle.clone()));
            assignments.push((SSL_CERT_FILE, bundle.clone()));
            augmented_bundle = Some(bundle);
        }
        if flags.codex_ca {
            assignments.push((CODEX_CA_CERTIFICATE, ca_cert_path.to_path_buf()));
        }
        if flags.goose_ca {
            assignments.push((GOOSE_CA_CERT_PATH, ca_cert_path.to_path_buf()));
        }
        Ok(Self {
            assignments,
            augmented_bundle,
        })
    }

    /// The `(variable, path)` assignments in application order.
    pub fn assignments(&self) -> &[(&'static str, PathBuf)] {
        &self.assignments
    }

    /// The augmented bundle written for this launch, if any.
    pub fn augmented_bundle(&self) -> Option<&Path> {
        self.augmented_bundle.as_deref()
    }

    /// Apply the assignments to a child command.
    pub fn apply_to(&self, command: &mut tokio::process::Command) {
        for (key, value) in &self.assignments {
            command.env(key, value);
        }
    }
}

/// Write `out_dir/ca-bundle.pem`: the host's root bundles, then the CA.
pub fn write_augmented_ca_bundle(ca_cert_path: &Path, out_dir: &Path) -> std::io::Result<PathBuf> {
    write_augmented_ca_bundle_from_candidates(
        ca_cert_path,
        out_dir,
        default_root_ca_bundle_candidates(ca_cert_path),
    )
}

/// Write `out_dir/ca-bundle.pem` from explicit host root bundle candidates.
///
/// Unreadable, missing and empty candidates are skipped; a file reached
/// through several candidates (for example `SSL_CERT_FILE` and the
/// distribution default resolving to the same inode) is appended once. The
/// CA is appended last.
pub fn write_augmented_ca_bundle_from_candidates(
    ca_cert_path: &Path,
    out_dir: &Path,
    candidates: impl IntoIterator<Item = PathBuf>,
) -> std::io::Result<PathBuf> {
    let bundle_path = out_dir.join(AUGMENTED_BUNDLE_FILE_NAME);
    let mut output = Vec::new();
    let mut appended_paths = Vec::new();

    for candidate in candidates {
        append_ca_bundle_if_readable(&mut output, &mut appended_paths, &candidate)?;
    }
    append_ca_bundle_if_readable(&mut output, &mut appended_paths, ca_cert_path)?;

    std::fs::write(&bundle_path, output)?;
    Ok(bundle_path)
}

/// The host root bundles an augmented bundle starts from: whatever the
/// current environment already points OpenSSL-style clients at, then the
/// common distribution and Nix locations.
pub fn default_root_ca_bundle_candidates(ca_cert_path: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for key in [
        CURL_CA_BUNDLE,
        SSL_CERT_FILE,
        "NIX_SSL_CERT_FILE",
        "REQUESTS_CA_BUNDLE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            let path = PathBuf::from(value);
            if !path.as_os_str().is_empty() && path != ca_cert_path {
                candidates.push(path);
            }
        }
    }

    candidates.extend([
        PathBuf::from("/etc/ssl/certs/ca-certificates.crt"),
        PathBuf::from("/etc/ssl/cert.pem"),
        PathBuf::from("/etc/pki/tls/certs/ca-bundle.crt"),
        PathBuf::from("/nix/var/nix/profiles/default/etc/ssl/certs/ca-bundle.crt"),
    ]);
    candidates
}

fn append_ca_bundle_if_readable(
    output: &mut Vec<u8>,
    appended_paths: &mut Vec<PathBuf>,
    path: &Path,
) -> std::io::Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if appended_paths.iter().any(|appended| appended == &canonical) {
        return Ok(());
    }
    let content = std::fs::read(path)?;
    if content.is_empty() {
        return Ok(());
    }
    if !output.is_empty() && !output.ends_with(b"\n") {
        output.push(b'\n');
    }
    output.extend_from_slice(&content);
    if !output.ends_with(b"\n") {
        output.push(b'\n');
    }
    appended_paths.push(canonical);
    Ok(())
}

#[cfg(test)]
mod tests {
    //! No mocks: the tests run the real builder against real files in a
    //! temporary directory and compare with the pre-extraction launch logic.

    use super::*;
    use crate::mitm::generate_ca;
    use std::collections::BTreeMap;
    use std::ffi::OsString;

    /// The pre-extraction `raw-tls-mitm-launch` trust injection, kept verbatim
    /// (modulo taking the bundle writer as a parameter so it runs against the
    /// same root candidates) as the oracle the extracted builder must match.
    /// It is the block that `run_raw_tls_mitm_launch` in `main.rs` contained
    /// before `trust_env.rs` existed.
    fn legacy_launch_env(
        child: &mut tokio::process::Command,
        ca_cert_path: &Path,
        out_dir: &Path,
        (inject_node_extra_ca, inject_curl_ca, inject_codex_ca): (bool, bool, bool),
        legacy_write_augmented_ca_bundle: impl Fn(&Path, &Path) -> std::io::Result<PathBuf>,
    ) -> std::io::Result<()> {
        if inject_node_extra_ca {
            child.env("NODE_EXTRA_CA_CERTS", ca_cert_path);
        }
        if inject_curl_ca {
            let ca_bundle_path = legacy_write_augmented_ca_bundle(ca_cert_path, out_dir)?;
            child
                .env("CURL_CA_BUNDLE", &ca_bundle_path)
                .env("SSL_CERT_FILE", &ca_bundle_path);
        }
        if inject_codex_ca {
            child.env("CODEX_CA_CERTIFICATE", ca_cert_path);
        }
        Ok(())
    }

    /// The pre-extraction `write_augmented_ca_bundle_from_candidates`, verbatim.
    fn legacy_write_bundle(
        ca_cert_path: &Path,
        out_dir: &Path,
        candidates: &[PathBuf],
    ) -> std::io::Result<PathBuf> {
        let bundle_path = out_dir.join("ca-bundle.pem");
        let mut output: Vec<u8> = Vec::new();
        let mut appended_paths: Vec<PathBuf> = Vec::new();
        let mut append = |path: &Path| -> std::io::Result<()> {
            if !path.is_file() {
                return Ok(());
            }
            let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            if appended_paths.iter().any(|appended| appended == &canonical) {
                return Ok(());
            }
            let content = std::fs::read(path)?;
            if content.is_empty() {
                return Ok(());
            }
            if !output.is_empty() && !output.ends_with(b"\n") {
                output.push(b'\n');
            }
            output.extend_from_slice(&content);
            if !output.ends_with(b"\n") {
                output.push(b'\n');
            }
            appended_paths.push(canonical);
            Ok(())
        };
        for candidate in candidates {
            append(candidate)?;
        }
        append(ca_cert_path)?;
        std::fs::write(&bundle_path, output)?;
        Ok(bundle_path)
    }

    fn command_env(command: &tokio::process::Command) -> BTreeMap<OsString, OsString> {
        command
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| Some((key.to_os_string(), value?.to_os_string())))
            .collect()
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root_bundle: PathBuf,
        root_pem: String,
        ca_path: PathBuf,
        ca_pem: String,
        legacy_out: PathBuf,
        new_out: PathBuf,
    }

    fn fixture(ca_common_name: &str) -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        // A real certificate stands in for the host's system roots, so the
        // bundle check can find it by content.
        let root = generate_ca("trust-env-test-system-root-marker").expect("root marker");
        let root_bundle = dir.path().join("system-roots.pem");
        std::fs::write(&root_bundle, &root.cert_pem).expect("write root marker");
        let ca = generate_ca(ca_common_name).expect("throwaway CA");
        let ca_path = dir.path().join("ca.pem");
        std::fs::write(&ca_path, &ca.cert_pem).expect("write CA");
        let legacy_out = dir.path().join("legacy");
        let new_out = dir.path().join("extracted");
        std::fs::create_dir_all(&legacy_out).expect("legacy out dir");
        std::fs::create_dir_all(&new_out).expect("new out dir");
        Fixture {
            root_bundle,
            root_pem: root.cert_pem,
            ca_path,
            ca_pem: ca.cert_pem,
            legacy_out,
            new_out,
            _dir: dir,
        }
    }

    struct BothRuns {
        legacy_env: BTreeMap<OsString, OsString>,
        new_env: BTreeMap<OsString, OsString>,
        legacy_bundle: Option<Vec<u8>>,
        new_bundle: Option<Vec<u8>>,
        trust_env: TrustEnv,
    }

    /// Both paths' env and bundle bytes, with each out-dir rewritten to a
    /// placeholder so the two runs (which must use different directories to
    /// not overwrite each other's bundle) are comparable.
    fn run_both(fixture: &Fixture, flags: TrustEnvFlags) -> BothRuns {
        let candidates = vec![fixture.root_bundle.clone(), fixture.root_bundle.clone()];

        let mut legacy = tokio::process::Command::new("true");
        legacy_launch_env(
            &mut legacy,
            &fixture.ca_path,
            &fixture.legacy_out,
            (flags.node_extra_ca, flags.curl_ca, flags.codex_ca),
            |ca, out| legacy_write_bundle(ca, out, &candidates),
        )
        .expect("legacy launch env");

        let trust_env = TrustEnv::build_with_root_candidates(
            &fixture.ca_path,
            &fixture.new_out,
            flags,
            candidates.clone(),
        )
        .expect("extracted trust env");
        let mut extracted = tokio::process::Command::new("true");
        trust_env.apply_to(&mut extracted);

        let normalise = |env: BTreeMap<OsString, OsString>, out: &Path| {
            env.into_iter()
                .map(|(key, value)| {
                    let value = PathBuf::from(&value);
                    let value = match value.strip_prefix(out) {
                        Ok(rest) => Path::new("<out>").join(rest).into_os_string(),
                        Err(_) => value.into_os_string(),
                    };
                    (key, value)
                })
                .collect::<BTreeMap<_, _>>()
        };
        let read_bundle = |out: &Path| std::fs::read(out.join(AUGMENTED_BUNDLE_FILE_NAME)).ok();
        BothRuns {
            legacy_env: normalise(command_env(&legacy), &fixture.legacy_out),
            new_env: normalise(command_env(&extracted), &fixture.new_out),
            legacy_bundle: read_bundle(&fixture.legacy_out),
            new_bundle: read_bundle(&fixture.new_out),
            trust_env,
        }
    }

    fn all_flag_combinations() -> Vec<TrustEnvFlags> {
        let mut out = Vec::new();
        for node_extra_ca in [false, true] {
            for curl_ca in [false, true] {
                for codex_ca in [false, true] {
                    for goose_ca in [false, true] {
                        out.push(TrustEnvFlags {
                            node_extra_ca,
                            curl_ca,
                            codex_ca,
                            goose_ca,
                        });
                    }
                }
            }
        }
        out
    }

    #[test]
    fn trust_env_assignments_match_legacy_launch_flags() {
        let fixture_a = fixture("trust-env-test-ca-a");

        // Every agent kind's flags, plus every flag combination (the flags
        // are also reachable directly through the launch CLI).
        let mut cases: Vec<(String, TrustEnvFlags)> = AgentSoftware::all()
            .iter()
            .map(|agent| (format!("{agent:?}"), TrustEnvFlags::for_agent(*agent)))
            .collect();
        cases
            .extend(all_flag_combinations().into_iter().map(|flags| (format!("{flags:?}"), flags)));

        let mut saw_codex = false;
        let mut saw_goose = false;
        for (label, flags) in &cases {
            let BothRuns {
                legacy_env,
                mut new_env,
                legacy_bundle,
                new_bundle,
                trust_env,
            } = run_both(&fixture_a, *flags);
            // `GOOSE_CA_CERT_PATH` postdates the legacy oracle: it is the CA
            // exactly when its flag is set, and the rest must match the oracle.
            let goose = new_env.remove(&OsString::from(GOOSE_CA_CERT_PATH));
            assert_eq!(
                goose,
                flags.goose_ca.then(|| fixture_a.ca_path.clone().into_os_string()),
                "{label}: {GOOSE_CA_CERT_PATH}"
            );
            saw_goose |= goose.is_some();
            assert_eq!(new_env, legacy_env, "{label}: env assignments differ");
            assert_eq!(
                new_bundle, legacy_bundle,
                "{label}: augmented bundle differs"
            );
            assert_eq!(
                trust_env.augmented_bundle().is_some(),
                flags.curl_ca,
                "{label}: bundle presence"
            );
            saw_codex |= new_env.contains_key(&OsString::from(CODEX_CA_CERTIFICATE));
            // Clean between cases so a bundle left by one case cannot satisfy
            // the next case's comparison.
            for out in [&fixture_a.legacy_out, &fixture_a.new_out] {
                let _ = std::fs::remove_file(out.join(AUGMENTED_BUNDLE_FILE_NAME));
            }
        }
        assert!(
            saw_codex,
            "at least one case must exercise CODEX_CA_CERTIFICATE"
        );
        assert!(
            saw_goose,
            "at least one case must exercise GOOSE_CA_CERT_PATH"
        );
        assert!(
            TrustEnvFlags::for_agent(AgentSoftware::Goose).goose_ca,
            "Goose's own launch sets its CA variable"
        );

        // Vacuity guard: the full set is non-empty and the bundle holds the
        // root marker (once, despite the duplicate candidate) and the CA.
        let full = TrustEnvFlags {
            node_extra_ca: true,
            curl_ca: true,
            codex_ca: true,
            goose_ca: false,
        };
        let BothRuns {
            new_env: env_a,
            new_bundle: bundle_a,
            ..
        } = run_both(&fixture_a, full);
        assert_eq!(
            env_a.keys().cloned().collect::<Vec<_>>(),
            [
                CODEX_CA_CERTIFICATE,
                CURL_CA_BUNDLE,
                NODE_EXTRA_CA_CERTS,
                SSL_CERT_FILE
            ]
            .map(OsString::from)
            .to_vec()
        );
        let bundle_a = String::from_utf8(bundle_a.expect("bundle written")).expect("utf8 bundle");
        assert_eq!(bundle_a.matches(fixture_a.root_pem.trim()).count(), 1);
        assert!(bundle_a.contains(fixture_a.ca_pem.trim()));
        assert!(
            bundle_a.find(fixture_a.root_pem.trim()) < bundle_a.find(fixture_a.ca_pem.trim()),
            "host roots precede the CA"
        );

        // Negative control: a different CA changes only the CA-dependent
        // values. Paths differ only by the fixture root; the bundle's root
        // portion is unchanged and only the CA portion differs.
        let fixture_b = fixture("trust-env-test-ca-b");
        let BothRuns {
            new_env: env_b,
            new_bundle: bundle_b,
            ..
        } = run_both(&fixture_b, full);
        let bundle_b = String::from_utf8(bundle_b.expect("bundle written")).expect("utf8 bundle");
        assert_ne!(fixture_a.ca_pem, fixture_b.ca_pem);
        assert_eq!(
            env_b.get(&OsString::from(CURL_CA_BUNDLE)),
            env_a.get(&OsString::from(CURL_CA_BUNDLE)),
            "bundle location does not depend on the CA"
        );
        for key in [NODE_EXTRA_CA_CERTS, CODEX_CA_CERTIFICATE] {
            assert_eq!(
                env_b.get(&OsString::from(key)),
                Some(&fixture_b.ca_path.clone().into_os_string()),
                "{key} follows the CA"
            );
        }
        assert_eq!(
            bundle_b
                .replace(fixture_b.ca_pem.trim(), "<CA>")
                .replace(fixture_b.root_pem.trim(), "<ROOT>"),
            bundle_a
                .replace(fixture_a.ca_pem.trim(), "<CA>")
                .replace(fixture_a.root_pem.trim(), "<ROOT>"),
            "only the CA (and the fixture's own root marker) differ"
        );
    }

    #[test]
    fn augmented_ca_bundle_preserves_existing_roots() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root_ca = dir.path().join("root.pem");
        let mitm_ca = dir.path().join("mitm.pem");
        std::fs::write(
            &root_ca,
            b"-----BEGIN CERTIFICATE-----\nROOT\n-----END CERTIFICATE-----\n",
        )
        .expect("root cert");
        std::fs::write(
            &mitm_ca,
            b"-----BEGIN CERTIFICATE-----\nMITM\n-----END CERTIFICATE-----\n",
        )
        .expect("mitm cert");

        let bundle = write_augmented_ca_bundle_from_candidates(
            &mitm_ca,
            dir.path(),
            [root_ca.clone(), root_ca],
        )
        .expect("write augmented CA bundle");
        let content = std::fs::read_to_string(bundle).expect("read bundle");

        assert!(content.contains("ROOT"));
        assert!(content.contains("MITM"));
        assert_eq!(content.matches("ROOT").count(), 1);
    }

    /// `union` sets each variable either side sets, and drops none: a generic
    /// launcher adding an agent's flags never loses one of its own.
    #[test]
    fn union_keeps_every_variable_of_both_sides() {
        for left in all_flag_combinations() {
            for right in all_flag_combinations() {
                let both = left.union(right);
                assert_eq!(
                    both.node_extra_ca,
                    left.node_extra_ca || right.node_extra_ca
                );
                assert_eq!(both.curl_ca, left.curl_ca || right.curl_ca);
                assert_eq!(both.codex_ca, left.codex_ca || right.codex_ca);
                assert_eq!(both.goose_ca, left.goose_ca || right.goose_ca);
            }
        }
    }
}
