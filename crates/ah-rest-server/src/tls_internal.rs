// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The self-hosted hub's internal TLS certificate authority
//! (`tls_mode = "internal-ca"`, `specs/One-Click-Cloud-Launchers.md` §
//! "Automatic TLS Provisioning", Mode 2).
//!
//! A hub reached by a raw IP address or a tailnet name has no public DNS name
//! to obtain a Let's Encrypt certificate for. Instead the first boot creates a
//! dedicated root CA, kept on the data volume, and a server certificate it
//! signs whose Subject Alternative Names cover every address the operator may
//! use. The root's SHA-256 SPKI fingerprint goes into the bootstrap token
//! (`bootstrap_v1_<secret>_fp_<sha256>`), so the first `ah login` can verify
//! the connection against a value that arrived out of band rather than trust
//! whatever certificate answers.
//!
//! Layout under the directory given to [`ensure_internal_tls`] (the
//! appliance's `/var/lib/ah/identity/tls-internal`, mode `0700`):
//!
//! | file               | content                                              |
//! | ------------------ | ---------------------------------------------------- |
//! | `root-ca.crt`      | the root CA certificate (public)                      |
//! | `root-ca.key`      | the root CA private key (`0600`)                      |
//! | `server-chain.crt` | the server certificate followed by the root           |
//! | `server.key`       | the server's private key (`0600`)                     |
//! | `server.sans`      | the SANs the server certificate was issued for        |
//!
//! The chain file deliberately ends with the root: a client that pins by
//! fingerprint finds the root in the chain the TLS server presents, so no
//! second request is needed to fetch it.
//!
//! The command is idempotent. The root is never replaced while its files
//! exist (replacing it would invalidate every pinned client), and the server
//! certificate is re-issued only when its SAN set changed or it is within
//! [`RENEW_BEFORE_DAYS`] of expiring, so a timer can run it regularly.
//!
//! References: RFC 5280 (X.509 profile) <https://www.rfc-editor.org/rfc/rfc5280>,
//! RFC 6125 §6.4.4 and RFC 9525 §6.4 for IP-address identities in the SAN
//! extension, `rcgen` <https://docs.rs/rcgen/0.13>.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};

/// File names inside the internal-CA directory.
pub const ROOT_CA_CERT_FILE: &str = "root-ca.crt";
/// The root CA's private key.
pub const ROOT_CA_KEY_FILE: &str = "root-ca.key";
/// The server certificate followed by the root: what the TLS terminator presents.
pub const SERVER_CHAIN_FILE: &str = "server-chain.crt";
/// The server certificate's private key.
pub const SERVER_KEY_FILE: &str = "server.key";
/// The SANs the current server certificate was issued for, one per line.
pub const SERVER_SANS_FILE: &str = "server.sans";

/// Validity of the root CA. Clients pin it for the life of the hub, so it is
/// long; the server certificate is what rotates.
pub const ROOT_VALIDITY_DAYS: i64 = 3650;
/// Validity of an issued server certificate.
pub const SERVER_VALIDITY_DAYS: i64 = 730;
/// A server certificate with fewer days left than this is re-issued.
pub const RENEW_BEFORE_DAYS: i64 = 60;
/// Certificates are valid from a day in the past, so a client whose clock runs
/// slightly behind the hub's does not reject a certificate issued moments ago.
const BACKDATE_DAYS: i64 = 1;
/// Upper bound on SANs: a runaway discovery script must not mint a certificate
/// no TLS stack will load.
const MAX_SANS: usize = 64;
const ROOT_COMMON_NAME: &str = "Agent Harbor Hub Internal CA";
const SERVER_COMMON_NAME: &str = "Agent Harbor Hub";

/// What [`ensure_internal_tls`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternalTlsReport {
    /// The root CA was created by this call.
    pub root_generated: bool,
    /// A server certificate was issued by this call.
    pub server_issued: bool,
    /// Lowercase hex SHA-256 of the root's SubjectPublicKeyInfo: the value of
    /// the bootstrap token's `_fp_` suffix.
    pub root_fingerprint: String,
    /// The SANs of the server certificate now in place, sorted.
    pub sans: Vec<String>,
}

/// Lowercase hex SHA-256 of the DER SubjectPublicKeyInfo of `certificate_der`
/// (the "SPKI fingerprint": it survives re-issuing the same CA key and is what
/// HTTP Public Key Pinning, RFC 7469 §2.4, hashed).
pub fn spki_sha256_hex(certificate_der: &[u8]) -> Result<String> {
    let (_, parsed) = x509_parser::parse_x509_certificate(certificate_der)
        .map_err(|error| anyhow::anyhow!("parse the certificate: {error}"))?;
    Ok(hex::encode(Sha256::digest(parsed.subject_pki.raw)))
}

/// [`spki_sha256_hex`] of the first certificate in `pem`.
pub fn spki_sha256_hex_of_pem(pem: &[u8]) -> Result<String> {
    let der = rustls_pemfile::certs(&mut &*pem)
        .next()
        .transpose()
        .context("decode the certificate PEM")?
        .context("the PEM holds no certificate")?;
    spki_sha256_hex(der.as_ref())
}

/// The fingerprint of the root CA certificate at `path`.
pub fn root_fingerprint_of_file(path: &Path) -> Result<String> {
    let pem = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    spki_sha256_hex_of_pem(&pem).with_context(|| format!("fingerprint {}", path.display()))
}

/// Normalise and validate a SAN list: trimmed, de-duplicated, sorted, each
/// entry an IP address or a DNS name, never empty.
pub fn normalise_sans(sans: &[String]) -> Result<Vec<String>> {
    let mut set = BTreeSet::new();
    for raw in sans {
        let san = raw.trim().trim_end_matches('.').to_ascii_lowercase();
        if san.is_empty() {
            continue;
        }
        // An IP literal goes in unchanged (IPv6 in canonical text form); the
        // rest must be a plausible host name. rcgen rejects what is not
        // IA5String; this rejects what would merely be useless.
        if let Ok(ip) = san.parse::<IpAddr>() {
            set.insert(ip.to_string());
        } else {
            ensure!(
                san.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '*' | '_'))
                    && !san.starts_with('-')
                    && san.len() <= 253,
                "'{raw}' is neither an IP address nor a valid host name"
            );
            set.insert(san);
        }
    }
    ensure!(
        !set.is_empty(),
        "no subject alternative name: pass the hub's IP address or host name (--tls-san)"
    );
    ensure!(
        set.len() <= MAX_SANS,
        "{} subject alternative names exceed the limit of {MAX_SANS}",
        set.len()
    );
    Ok(set.into_iter().collect())
}

/// Create the root CA under `dir` when absent and (re-)issue the server
/// certificate when it is missing, was issued for other SANs, or is close to
/// expiry. Never replaces an existing root.
pub fn ensure_internal_tls(dir: &Path, sans: &[String]) -> Result<InternalTlsReport> {
    let sans = normalise_sans(sans)?;
    create_private_dir(dir)?;

    let root_cert_path = dir.join(ROOT_CA_CERT_FILE);
    let root_key_path = dir.join(ROOT_CA_KEY_FILE);
    let (root_generated, root_cert_pem, root_key) =
        match (root_cert_path.exists(), root_key_path.exists()) {
            (true, true) => {
                let cert = fs::read_to_string(&root_cert_path)
                    .with_context(|| format!("read {}", root_cert_path.display()))?;
                let key_pem = zeroize::Zeroizing::new(
                    fs::read_to_string(&root_key_path)
                        .with_context(|| format!("read {}", root_key_path.display()))?,
                );
                let key = KeyPair::from_pem(&key_pem)
                    .with_context(|| format!("parse {}", root_key_path.display()))?;
                (false, cert, key)
            }
            (false, false) => {
                let key = KeyPair::generate().context("generate the root CA key")?;
                let cert = root_params()?.self_signed(&key).context("self-sign the root CA")?;
                // The key first: a crash between the two files leaves a
                // key-only directory, which the next run refuses loudly rather
                // than silently minting a second root.
                write_private(&root_key_path, key.serialize_pem().as_bytes(), 0o600)?;
                write_private(&root_cert_path, cert.pem().as_bytes(), 0o644)?;
                (true, cert.pem(), key)
            }
            (true, false) => bail!(
                "{} exists but {} is missing: refusing to create a new root, which would \
                 invalidate every pinned client. Restore the key, or remove the certificate to \
                 start over",
                root_cert_path.display(),
                root_key_path.display()
            ),
            (false, true) => bail!(
                "{} exists but {} is missing: remove the key to start over with a new root",
                root_key_path.display(),
                root_cert_path.display()
            ),
        };

    let root_fingerprint = spki_sha256_hex_of_pem(root_cert_pem.as_bytes())?;
    // The key must be the certificate's: a mismatched pair would sign servers
    // no client pinned to this root accepts.
    let root_der = rustls_pemfile::certs(&mut root_cert_pem.as_bytes())
        .next()
        .transpose()
        .context("decode the root CA certificate")?
        .context("the root CA file holds no certificate")?;
    {
        let (_, parsed) = x509_parser::parse_x509_certificate(root_der.as_ref())
            .map_err(|error| anyhow::anyhow!("parse the root CA certificate: {error}"))?;
        ensure!(
            parsed.subject_pki.raw == root_key.public_key_der().as_slice(),
            "{} does not match {}",
            root_cert_path.display(),
            root_key_path.display()
        );
    }

    let chain_path = dir.join(SERVER_CHAIN_FILE);
    let server_key_path = dir.join(SERVER_KEY_FILE);
    let sans_path = dir.join(SERVER_SANS_FILE);
    let current = server_certificate_is_current(&chain_path, &server_key_path, &sans_path, &sans)?;
    if current && !root_generated {
        return Ok(InternalTlsReport {
            root_generated,
            server_issued: false,
            root_fingerprint,
            sans,
        });
    }

    // The issuer is rebuilt from the stored certificate's parameters and key,
    // as the executor SVID CA is (`enrollment::svid`); the leaf chains to the
    // stored root because subject name and key are the same.
    let issuer = CertificateParams::from_ca_cert_pem(&root_cert_pem)
        .context("read the root CA's parameters")?
        .self_signed(&root_key)
        .context("rebuild the root CA as an issuer")?;
    let server_key = KeyPair::generate().context("generate the server key")?;
    let server = server_params(&sans)?
        .signed_by(&server_key, &issuer, &root_key)
        .context("sign the server certificate")?;

    let mut chain = server.pem();
    if !chain.ends_with('\n') {
        chain.push('\n');
    }
    chain.push_str(&root_cert_pem);
    // Key, then SAN record, then the chain last: the chain's presence is what
    // marks the set complete, and a crash earlier re-issues on the next run.
    write_private(
        &server_key_path,
        server_key.serialize_pem().as_bytes(),
        0o600,
    )?;
    write_private(
        &sans_path,
        format!("{}\n", sans.join("\n")).as_bytes(),
        0o644,
    )?;
    write_private(&chain_path, chain.as_bytes(), 0o644)?;
    Ok(InternalTlsReport {
        root_generated,
        server_issued: true,
        root_fingerprint,
        sans,
    })
}

fn root_params() -> Result<CertificateParams> {
    let mut params = CertificateParams::new(Vec::<String>::new()).context("root CA parameters")?;
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, ROOT_COMMON_NAME);
    // Path length 0: this root signs the hub's server certificate and nothing
    // that could itself sign.
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Duration::days(BACKDATE_DAYS);
    params.not_after = now + Duration::days(ROOT_VALIDITY_DAYS);
    Ok(params)
}

fn server_params(sans: &[String]) -> Result<CertificateParams> {
    // `CertificateParams::new` turns each name that parses as an IP address
    // into an iPAddress SAN and the rest into dNSName SANs.
    let mut params = CertificateParams::new(sans.to_vec()).context("server certificate SANs")?;
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, SERVER_COMMON_NAME);
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Duration::days(BACKDATE_DAYS);
    params.not_after = now + Duration::days(SERVER_VALIDITY_DAYS);
    Ok(params)
}

/// Whether the server certificate in place covers exactly `sans` and is not
/// close to expiry. Any file missing, unreadable or unparsable counts as not
/// current, so a damaged certificate is replaced rather than served.
fn server_certificate_is_current(
    chain: &Path,
    key: &Path,
    sans_record: &Path,
    sans: &[String],
) -> Result<bool> {
    let (Ok(chain_pem), Ok(recorded), true) = (
        fs::read(chain),
        fs::read_to_string(sans_record),
        key.exists(),
    ) else {
        return Ok(false);
    };
    if recorded.lines().map(str::to_string).collect::<Vec<_>>() != sans {
        return Ok(false);
    }
    let Some(Ok(leaf)) = rustls_pemfile::certs(&mut chain_pem.as_slice()).next() else {
        return Ok(false);
    };
    let Ok((_, parsed)) = x509_parser::parse_x509_certificate(leaf.as_ref()) else {
        return Ok(false);
    };
    let remaining =
        parsed.validity().not_after.timestamp() - OffsetDateTime::now_utc().unix_timestamp();
    Ok(remaining > Duration::days(RENEW_BEFORE_DAYS).whole_seconds())
}

fn create_private_dir(dir: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir).with_context(|| format!("create {}", dir.display()))
}

/// Replace `path` with `contents` atomically (temp file in the same
/// directory, `fsync`, `rename`), created with `mode`, so a reader (the TLS
/// terminator) never sees a torn file.
fn write_private(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
    let write = || -> std::io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        let mut file = options.open(&tmp)?;
        // `OpenOptionsExt::mode` is filtered by the process umask, and the
        // appliance's unit runs with `UMask=0077`, which would turn the
        // certificates (meant to be world-readable: the root is handed to
        // clients) into 0600 files. `fchmod` is not filtered.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    };
    write().map_err(|error| {
        let _ = fs::remove_file(&tmp);
        anyhow::Error::new(error).context(format!("write {}", path.display()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use x509_parser::extensions::GeneralName;

    fn sans(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn leaf_of(dir: &Path) -> Vec<u8> {
        let pem = fs::read(dir.join(SERVER_CHAIN_FILE)).unwrap();
        // Bind the result: the iterator temporary borrows `pem` and would
        // otherwise outlive it at the end of the block.
        let leaf = rustls_pemfile::certs(&mut pem.as_slice())
            .next()
            .unwrap()
            .unwrap()
            .as_ref()
            .to_vec();
        leaf
    }

    #[test]
    fn first_run_creates_root_and_a_server_certificate_with_ip_and_dns_sans() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("tls-internal");
        let report =
            ensure_internal_tls(&dir, &sans(&["203.0.113.7", "Hub.Example.Test", "::1"])).unwrap();
        assert!(report.root_generated && report.server_issued);
        assert_eq!(report.root_fingerprint.len(), 64);
        assert_eq!(
            report.root_fingerprint,
            root_fingerprint_of_file(&dir.join(ROOT_CA_CERT_FILE)).unwrap()
        );

        let der = leaf_of(&dir);
        let (_, leaf) = x509_parser::parse_x509_certificate(&der).unwrap();
        let san = leaf.subject_alternative_name().unwrap().unwrap().value;
        let mut ips = 0;
        let mut dns = Vec::new();
        for name in &san.general_names {
            match name {
                GeneralName::IPAddress(_) => ips += 1,
                GeneralName::DNSName(n) => dns.push(n.to_string()),
                other => panic!("unexpected SAN {other:?}"),
            }
        }
        assert_eq!(
            ips, 2,
            "both IP addresses are iPAddress SANs, not DNS names"
        );
        assert_eq!(
            dns,
            vec!["hub.example.test".to_string()],
            "names are lowercased"
        );
        assert!(!leaf.is_ca());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for key in [ROOT_CA_KEY_FILE, SERVER_KEY_FILE] {
                let mode = fs::metadata(dir.join(key)).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{key} is private");
            }
            for cert in [ROOT_CA_CERT_FILE, SERVER_CHAIN_FILE] {
                let mode = fs::metadata(dir.join(cert)).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o644, "{cert} is public");
            }
            let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
        }
    }

    #[test]
    fn the_chain_ends_with_the_root_the_fingerprint_names() {
        let tmp = tempfile::tempdir().unwrap();
        let report = ensure_internal_tls(tmp.path(), &sans(&["198.51.100.1"])).unwrap();
        let chain = fs::read(tmp.path().join(SERVER_CHAIN_FILE)).unwrap();
        let certs: Vec<_> =
            rustls_pemfile::certs(&mut chain.as_slice()).collect::<Result<_, _>>().unwrap();
        assert_eq!(certs.len(), 2, "server certificate, then the root");
        assert_eq!(
            spki_sha256_hex(certs[1].as_ref()).unwrap(),
            report.root_fingerprint
        );
        assert_ne!(
            spki_sha256_hex(certs[0].as_ref()).unwrap(),
            report.root_fingerprint
        );
    }

    #[test]
    fn a_rerun_with_the_same_sans_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let first = ensure_internal_tls(tmp.path(), &sans(&["198.51.100.1"])).unwrap();
        let chain_before = fs::read(tmp.path().join(SERVER_CHAIN_FILE)).unwrap();
        let again =
            ensure_internal_tls(tmp.path(), &sans(&["198.51.100.1", "198.51.100.1 "])).unwrap();
        assert!(!again.root_generated && !again.server_issued);
        assert_eq!(again.root_fingerprint, first.root_fingerprint);
        assert_eq!(
            fs::read(tmp.path().join(SERVER_CHAIN_FILE)).unwrap(),
            chain_before
        );
    }

    #[test]
    fn new_sans_reissue_the_server_certificate_under_the_same_root() {
        let tmp = tempfile::tempdir().unwrap();
        let first = ensure_internal_tls(tmp.path(), &sans(&["198.51.100.1"])).unwrap();
        let second = ensure_internal_tls(tmp.path(), &sans(&["198.51.100.1", "10.0.0.9"])).unwrap();
        assert!(!second.root_generated && second.server_issued);
        assert_eq!(
            second.root_fingerprint, first.root_fingerprint,
            "re-issuing must keep every pinned client working"
        );
    }

    #[test]
    fn a_certificate_close_to_expiry_is_reissued() {
        let tmp = tempfile::tempdir().unwrap();
        ensure_internal_tls(tmp.path(), &sans(&["198.51.100.1"])).unwrap();
        // Replace the leaf with one expiring in 10 days, signed by nobody that
        // matters: only its validity is read.
        let key = KeyPair::generate().unwrap();
        let mut params = server_params(&sans(&["198.51.100.1"])).unwrap();
        params.not_after = OffsetDateTime::now_utc() + Duration::days(10);
        let soon = params.self_signed(&key).unwrap();
        fs::write(tmp.path().join(SERVER_CHAIN_FILE), soon.pem()).unwrap();
        let report = ensure_internal_tls(tmp.path(), &sans(&["198.51.100.1"])).unwrap();
        assert!(report.server_issued, "a leaf with 10 days left is renewed");
        assert!(!report.root_generated);
    }

    #[test]
    fn a_root_without_its_key_is_refused_not_regenerated() {
        let tmp = tempfile::tempdir().unwrap();
        let first = ensure_internal_tls(tmp.path(), &sans(&["198.51.100.1"])).unwrap();
        fs::remove_file(tmp.path().join(ROOT_CA_KEY_FILE)).unwrap();
        let error = ensure_internal_tls(tmp.path(), &sans(&["198.51.100.1"])).unwrap_err();
        assert!(format!("{error:#}").contains("refusing"), "{error:#}");
        assert_eq!(
            root_fingerprint_of_file(&tmp.path().join(ROOT_CA_CERT_FILE)).unwrap(),
            first.root_fingerprint,
            "the root is untouched"
        );
    }

    #[test]
    fn a_root_certificate_paired_with_another_key_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        ensure_internal_tls(tmp.path(), &sans(&["198.51.100.1"])).unwrap();
        fs::write(
            tmp.path().join(ROOT_CA_KEY_FILE),
            KeyPair::generate().unwrap().serialize_pem(),
        )
        .unwrap();
        let error = ensure_internal_tls(tmp.path(), &sans(&["198.51.100.1"])).unwrap_err();
        assert!(format!("{error:#}").contains("does not match"), "{error:#}");
    }

    #[test]
    fn invalid_sans_are_refused_before_anything_is_written() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("t");
        for bad in [
            vec![],
            sans(&["", "  "]),
            sans(&["bad name"]),
            sans(&["-x.example"]),
        ] {
            assert!(ensure_internal_tls(&dir, &bad).is_err(), "{bad:?}");
        }
        assert!(!dir.exists());
    }
}
