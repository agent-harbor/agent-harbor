// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M3 and VAM-M4: the commit-identity parsers on the key material and
//! the packet layouts the crate's other tests do not reach
//! (`specs/VCS-Activity-Metrics.md` § "Features" and § "Forge import"; the
//! `identity` module documentation). Signatures and keys are parsed, never
//! verified, and no program runs.
//!
//! * `vam_ssh_key_lines_need_an_openssh_key_type`: ECDSA and security-key
//!   (`sk-`) public key lines name their `SHA256:` fingerprint as an Ed25519
//!   one does; a line of a key type OpenSSH does not read is no SSH key, even
//!   when its blob names that type.
//! * `vam_key_blocks_fingerprint_v4_and_v6_keys_in_either_header_format`: a
//!   key block as `gpg --export` writes it (Legacy Format packet headers, with
//!   two- and one-octet lengths) and the same packets under OpenPGP Format
//!   headers give the v4 fingerprints `gpg` shows; RFC 9580's sample v6
//!   certificate gives the SHA-256 fingerprints the RFC publishes.
//! * `vam_real_signatures_name_the_key_that_made_them`: an RSA signature by
//!   `gpg` (a Legacy Format header with a two-octet length) and the v6
//!   self-signature of RFC 9580's sample certificate (its Issuer Fingerprint
//!   after six other hashed subpackets) name those keys' fingerprints.
//! * `vam_issuers_are_found_wherever_a_signature_carries_them`: signature
//!   packets built byte by byte after RFC 9580 § 5.2: a v4 one under an
//!   OpenPGP Format header with a two-octet length, whose Issuer Fingerprint
//!   follows a subpacket with a two-octet length; a v6 one whose Issuer
//!   Fingerprint is in its unhashed area; a v3 one, which names its key id.
//!
//! # Mocks
//!
//! None. The keys and signatures are real where a tool writes them: made
//! with `gpg` 2.4.4 for these tests (an RSA-2048 key with a Curve25519
//! subkey and a signature by it, and a NIST P-256 key exported with `gpg
//! --export-ssh-key`), or RFC 9580's samples (Appendix A.3), with the
//! fingerprints `gpg`, `gpg-agent` and the RFC print. What no tool at hand
//! writes (security-key SSH keys, an OpenPGP Format header on a key block or
//! a signature, a long subpacket, a v3 or v6 signature) is built from the
//! documented field layout, and the expected value is the literal the bytes
//! carry, or a `SHA256:` fingerprint computed with Python's `hashlib`.

use ah_vcs_activity::FeatureKind;
use ah_vcs_activity::identity::{
    openpgp_public_key_fingerprints, signing_key_of_signature, ssh_fingerprint_of_public_key,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// The Ed25519 key of the crate's other tests; `ssh-keygen -l` prints
/// [`ED25519_FINGERPRINT`].
const ED25519_LINE: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILyDkHKi1hX0nzjbRRC6zfFvYLD4wGUHRxSK5FZNwfCv vam";

const ED25519_FINGERPRINT: &str = "SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM";

/// A NIST P-256 key made with `gpg --quick-gen-key … nistp256 auth` and
/// printed by `gpg --export-ssh-key`; `gpg-connect-agent 'keyinfo
/// --ssh-fpr=sha256 <keygrip>'` prints [`ECDSA_FINGERPRINT`].
const ECDSA_LINE: &str = concat!(
    "ecdsa-sha2-nistp256 ",
    "AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBCleME+pSZo1YHrdBbaUO6BvcYO7Bs9LRMpDWkg8",
    "zfLZDT5IZWnFTTumKU3ip1MqZFSsmpg5QqDdMapFIHt9JYc= openpgp:0x7A416A30",
);

const ECDSA_FINGERPRINT: &str = "SHA256:sw5GgkjYOkkTCNH17F3Vu9QQ1zL9Vpxj+cpEIyPyKfA";

/// An RSA-2048 key with a Curve25519 encryption subkey, made with `gpg
/// --quick-gen-key … rsa2048 sign,cert` and `gpg --quick-add-key … cv25519
/// encr`, as `gpg --armor --export` writes it: Legacy Format packet headers
/// (RFC 9580 § 4.2.2), a two-octet length on each RSA packet and a one-octet
/// one on the subkey. `gpg --with-colons --import-options show-only
/// --import` shows the fingerprints [`RSA_PRIMARY`] and [`RSA_SUBKEY`].
const RSA_KEY_BLOCK: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----\n\
    \n\
    mQENBGsbbPYBCADe0jyjB+3BOTQCu9P+siNCLsOP9lxzT5E2Iw/FQY2AwSHcCH4+\n\
    IOm9l3/3vjY0Xgsrz2YTVfKZ1d+4iyZanDFJDVc2Ns9sH6YvDF/PfPj6+UQm4ix0\n\
    ZmI8xXOtAW34xd6iDVvOVhYB7WJTlgRGDGP4uxJTur21Sit4OJjEkWrvhrYoSouo\n\
    iEmV6L9NhjwalRHj3Z1dJ8KfjmgYRlW2Dm/9y95q8g8mK207769H/o9TWZPwyj5H\n\
    1XEY5fj9t43rM1qENkH57YPEDwkmJHNS6hJysBIDnmJlrxmvGCKop2KHx68gucoE\n\
    PTQwwg0iYhy2ewugaXX3YbvMm9NaFGsojexFABEBAAG0GlZBTSBUZXN0IDx2YW1A\n\
    ZXhhbXBsZS5vcmc+iQFRBBMBCgA7FiEE5p0WAB1aaZGihqC8wgLB1GRnwTAFAmsb\n\
    bPYCGwMFCwkIBwICIgIGFQoJCAsCBBYCAwECHgcCF4AACgkQwgLB1GRnwTD6AAf/\n\
    b4Y6jov21bYZyZKP3GpAoGhzwMiMdjr6rnR71eLohH73dVuleP1sso7QooK6YaQn\n\
    c0XLrvJd0n0u524RwieJO5G8Wac8L1kN848eDeECrqvqMTmx8INSIFQumi6G/1X5\n\
    xDqv4hRdxKJ2llwkWlmH0iKW8EaqtnZIDM5UpumeeDIjB34DC+gQFMSDfWuZLVZI\n\
    09A/vcWd13dnGbwbnbwdVuTIsLycC+DtC3iwZXq9/KrRkpsZpbKjAQOD1ZzMuj3R\n\
    bjEy1kO1l4ktktpAoO8v1Zh7KFvjryT9gYvOb9ZDlP/aEsRLV8o7dioVpSSDn6SP\n\
    PRkjh/2zbbaOISOKXiN4Obg4BGsbbPkSCisGAQQBl1UBBQEBB0DP0CTph3NyTRPe\n\
    FveQZtVMLq5i322w38aBl/tDUTcERAMBCAeJATYEGAEKACAWIQTmnRYAHVppkaKG\n\
    oLzCAsHUZGfBMAUCaxts+QIbDAAKCRDCAsHUZGfBMO2LCADIzLVUcE0a43+IKfbk\n\
    +sswB9UyPYWlIcbqQ6MS+v1inEADYVqVgkl5RPerluAfjbF207SAImEKU8mEiQ8J\n\
    NFIMlBFrBayh31HgTKCDyQDmPRHKEMQEvgYtLdfIPauyFAMTK//WpU1LZbVGE+jd\n\
    vhlQtuveBK5nLrxKVOIZhWBOQghP8HiI0HUADrVTGEcDlc2isYq/hUEuw826dImQ\n\
    G/vBat3hoYtarAsUXAzCXPmwMocF3+dUNabkmorAElT0kvLpnRg8mbuZRed0Oq1r\n\
    PvjnIki5laaSdxMM4A8iKeL5wk9C/BN2DJ5wGX4KwtMLSynTD8KYYFNT/EEMTXSC\n\
    x2OK\n\
    =dIfD\n\
    -----END PGP PUBLIC KEY BLOCK-----";

/// The packets of [`RSA_KEY_BLOCK`], unchanged, under OpenPGP Format headers
/// (RFC 9580 § 4.2.1, what OpenPGP.js and Sequoia write): a two-octet length
/// on each RSA packet (`0xC6 0xC0 0x4D` heads the primary key). `gpg`
/// shows the same two fingerprints for it.
const RSA_KEY_BLOCK_OPENPGP_FORMAT: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----\n\
    \n\
    xsBNBGsbbPYBCADe0jyjB+3BOTQCu9P+siNCLsOP9lxzT5E2Iw/FQY2AwSHcCH4+\n\
    IOm9l3/3vjY0Xgsrz2YTVfKZ1d+4iyZanDFJDVc2Ns9sH6YvDF/PfPj6+UQm4ix0\n\
    ZmI8xXOtAW34xd6iDVvOVhYB7WJTlgRGDGP4uxJTur21Sit4OJjEkWrvhrYoSouo\n\
    iEmV6L9NhjwalRHj3Z1dJ8KfjmgYRlW2Dm/9y95q8g8mK207769H/o9TWZPwyj5H\n\
    1XEY5fj9t43rM1qENkH57YPEDwkmJHNS6hJysBIDnmJlrxmvGCKop2KHx68gucoE\n\
    PTQwwg0iYhy2ewugaXX3YbvMm9NaFGsojexFABEBAAHNGlZBTSBUZXN0IDx2YW1A\n\
    ZXhhbXBsZS5vcmc+wsCRBBMBCgA7FiEE5p0WAB1aaZGihqC8wgLB1GRnwTAFAmsb\n\
    bPYCGwMFCwkIBwICIgIGFQoJCAsCBBYCAwECHgcCF4AACgkQwgLB1GRnwTD6AAf/\n\
    b4Y6jov21bYZyZKP3GpAoGhzwMiMdjr6rnR71eLohH73dVuleP1sso7QooK6YaQn\n\
    c0XLrvJd0n0u524RwieJO5G8Wac8L1kN848eDeECrqvqMTmx8INSIFQumi6G/1X5\n\
    xDqv4hRdxKJ2llwkWlmH0iKW8EaqtnZIDM5UpumeeDIjB34DC+gQFMSDfWuZLVZI\n\
    09A/vcWd13dnGbwbnbwdVuTIsLycC+DtC3iwZXq9/KrRkpsZpbKjAQOD1ZzMuj3R\n\
    bjEy1kO1l4ktktpAoO8v1Zh7KFvjryT9gYvOb9ZDlP/aEsRLV8o7dioVpSSDn6SP\n\
    PRkjh/2zbbaOISOKXiN4Oc44BGsbbPkSCisGAQQBl1UBBQEBB0DP0CTph3NyTRPe\n\
    FveQZtVMLq5i322w38aBl/tDUTcERAMBCAfCwHYEGAEKACAWIQTmnRYAHVppkaKG\n\
    oLzCAsHUZGfBMAUCaxts+QIbDAAKCRDCAsHUZGfBMO2LCADIzLVUcE0a43+IKfbk\n\
    +sswB9UyPYWlIcbqQ6MS+v1inEADYVqVgkl5RPerluAfjbF207SAImEKU8mEiQ8J\n\
    NFIMlBFrBayh31HgTKCDyQDmPRHKEMQEvgYtLdfIPauyFAMTK//WpU1LZbVGE+jd\n\
    vhlQtuveBK5nLrxKVOIZhWBOQghP8HiI0HUADrVTGEcDlc2isYq/hUEuw826dImQ\n\
    G/vBat3hoYtarAsUXAzCXPmwMocF3+dUNabkmorAElT0kvLpnRg8mbuZRed0Oq1r\n\
    PvjnIki5laaSdxMM4A8iKeL5wk9C/BN2DJ5wGX4KwtMLSynTD8KYYFNT/EEMTXSC\n\
    x2OK\n\
    =k5M+\n\
    -----END PGP PUBLIC KEY BLOCK-----";

const RSA_PRIMARY: &str = "E69D16001D5A6991A286A0BCC202C1D46467C130";

const RSA_SUBKEY: &str = "A3F136B611369194227AE81D15615B66B950D68C";

/// The key id of [`RSA_PRIMARY`] (its last 16 hex digits).
const RSA_KEY_ID: &str = "C202C1D46467C130";

/// A signature by [`RSA_PRIMARY`] (`gpg --detach-sign --armor`): a Legacy
/// Format header with a two-octet length (`0x89 0x01 0x33`, 307 octets);
/// `gpg --list-packets` shows its hashed Issuer Fingerprint subpacket naming
/// [`RSA_PRIMARY`].
const RSA_SIGNATURE: &str = "-----BEGIN PGP SIGNATURE-----\n\
    \n\
    iQEzBAABCgAdFiEE5p0WAB1aaZGihqC8wgLB1GRnwTAFAmsbbQIACgkQwgLB1GRn\n\
    wTCybggA3XIcKEdggmvg8Pj5oMkOi4WAANbkWovkaGeK6rKjiHw51+ShYKpddQ3Y\n\
    N/LizlWqSg3cBCaSDLXHBjG5WrpHPQ2C91NFhAk3td0SP9madKLL04Xr7QDylK13\n\
    QY9OiLZ5W5i2Y7uHAbFk+Ce9GA2HQ8C4VF2yEO+SnEbGZFriSsYU+zund4w7mizP\n\
    y19KYM5oX4Aw2wwcwgZxpphuOAM/+DS1jh59S8qYXlFMKptiq6xCIwR4Et/ONp6U\n\
    /Uqe7Bvvu8BMsygMl3jEz1nVHjNd/M8Ir54JPmrHkNLGzn5A0cBPHnTKVcVABU1C\n\
    awfW95DDBUniMvDm1/mohircNHZDLQ==\n\
    =JU3T\n\
    -----END PGP SIGNATURE-----";

/// RFC 9580's sample version 6 certificate (Appendix A.3,
/// <https://www.rfc-editor.org/rfc/rfc9580#appendix-A.3>): an Ed25519
/// primary key and an X25519 subkey, whose fingerprints the RFC gives as
/// [`V6_PRIMARY`] and [`V6_SUBKEY`].
const V6_CERTIFICATE: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----\n\
    \n\
    xioGY4d/4xsAAAAg+U2nu0jWCmHlZ3BqZYfQMxmZu52JGggkLq2EVD34laPCsQYf\n\
    GwoAAABCBYJjh3/jAwsJBwUVCg4IDAIWAAKbAwIeCSIhBssYbE8GCaaX5NUt+mxy\n\
    KwwfHifBilZwj2Ul7Ce62azJBScJAgcCAAAAAK0oIBA+LX0ifsDm185Ecds2v8lw\n\
    gyU2kCcUmKfvBXbAf6rhRYWzuQOwEn7E/aLwIwRaLsdry0+VcallHhSu4RN6HWaE\n\
    QsiPlR4zxP/TP7mhfVEe7XWPxtnMUMtf15OyA51YBM4qBmOHf+MZAAAAIIaTJINn\n\
    +eUBXbki+PSAld2nhJh/LVmFsS+60WyvXkQ1wpsGGBsKAAAALAWCY4d/4wKbDCIh\n\
    BssYbE8GCaaX5NUt+mxyKwwfHifBilZwj2Ul7Ce62azJAAAAAAQBIKbpGG2dWTX8\n\
    j+VjFM21J0hqWlEg+bdiojWnKfA5AQpWUWtnNwDEM0g12vYxoWM8Y81W+bHBw805\n\
    I8kWVkXU6vFOi+HWvv/ira7ofJu16NnoUkhclkUrk0mXubZvyl4GBg==\n\
    -----END PGP PUBLIC KEY BLOCK-----";

const V6_PRIMARY: &str = "CB186C4F0609A697E4D52DFA6C722B0C1F1E27C18A56708F6525EC27BAD9ACC9";

const V6_SUBKEY: &str = "12C83F1E706F6308FE151A417743A1F033790E93E9978488D1DB378DA9930885";

/// The direct-key self-signature of [`V6_CERTIFICATE`] (its second packet,
/// unchanged), armored as a signature: a version 6 signature whose hashed
/// area holds its creation time, three algorithm preferences, its key flags
/// and features, then the Issuer Fingerprint [`V6_PRIMARY`], then its AEAD
/// preferences.
const V6_DIRECT_KEY_SIGNATURE: &str = "-----BEGIN PGP SIGNATURE-----\n\
    \n\
    wrEGHxsKAAAAQgWCY4d/4wMLCQcFFQoOCAwCFgACmwMCHgkiIQbLGGxPBgmml+TV\n\
    LfpscisMHx4nwYpWcI9lJewnutmsyQUnCQIHAgAAAACtKCAQPi19In7A5tfORHHb\n\
    Nr/JcIMlNpAnFJin7wV2wH+q4UWFs7kDsBJ+xP2i8CMEWi7Ha8tPlXGpZR4UruET\n\
    eh1mhELIj5UeM8T/0z+5oX1RHu11j8bZzFDLX9eTsgOdWAQ=\n\
    -----END PGP SIGNATURE-----";

/// The OpenPGP key of the signature in the crate's other tests: an Ed25519
/// key whose v4 fingerprint is this, and whose key id is
/// [`ED25519_KEY_ID`].
const ED25519_PGP_FINGERPRINT: &str = "98495F57B1A58A5CEECCCA7379382D0B41C919BA";

const ED25519_KEY_ID: &str = "79382D0B41C919BA";

/// A signature creation time, 2026-12-11T03:24:50Z (four octets, RFC 9580
/// § 5.2.3.11).
const CREATED: [u8; 4] = [0x6B, 0x1B, 0x6D, 0x02];

/// The bytes a hex literal spells.
fn bytes_of_hex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex digits"))
        .collect()
}

/// An SSH wire `string` (RFC 4251 § 5): a 32-bit big-endian length, then the
/// bytes.
fn ssh_string(bytes: &[u8]) -> Vec<u8> {
    let mut string = u32::try_from(bytes.len()).expect("a short string").to_be_bytes().to_vec();
    string.extend_from_slice(bytes);
    string
}

/// An SSH public key line of `kind` whose blob is `kind` and then `fields`,
/// each an SSH `string`.
fn key_line(kind: &str, fields: &[&[u8]]) -> String {
    let mut blob = ssh_string(kind.as_bytes());
    for field in fields {
        blob.extend(ssh_string(field));
    }
    format!("{kind} {}", STANDARD.encode(blob))
}

/// The blob of an SSH public key line (its second word, base64).
fn blob_of(line: &str) -> Vec<u8> {
    let base64 = line.split_whitespace().nth(1).expect("a key line");
    STANDARD.decode(base64).expect("base64")
}

/// A length as RFC 9580 writes it in an OpenPGP Format packet header (§ 4.2.1)
/// and in a signature subpacket (§ 5.2.3.7): one octet below 192, two up to
/// 8383 (`((first - 192) << 8) + second + 192`).
fn openpgp_length(length: usize) -> Vec<u8> {
    if length < 192 {
        vec![u8::try_from(length).expect("below 192")]
    } else {
        let over = length - 192;
        assert!(over < 8192, "a two-octet length at most: {length}");
        vec![
            u8::try_from(over >> 8).expect("below 32") + 192,
            u8::try_from(over & 0xff).expect("an octet"),
        ]
    }
}

/// A signature subpacket (RFC 9580 § 5.2.3.7): the length of its type and
/// body, its type, its body.
fn subpacket(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut subpacket = openpgp_length(body.len() + 1);
    subpacket.push(kind);
    subpacket.extend_from_slice(body);
    subpacket
}

/// The body of a human-readable Notation Data subpacket (RFC 9580
/// § 5.2.3.24): four flag octets, the two-octet name and value lengths, the
/// name, the value.
fn notation(name: &str, value: &str) -> Vec<u8> {
    let mut body = vec![0x80, 0, 0, 0];
    for part in [name, value] {
        body.extend(u16::try_from(part.len()).expect("short").to_be_bytes());
    }
    body.extend_from_slice(name.as_bytes());
    body.extend_from_slice(value.as_bytes());
    body
}

/// A signature packet (tag 2) under an OpenPGP Format header (RFC 9580
/// § 4.2.1): `0xC2`, the body's length, the body.
fn openpgp_format_signature(body: &[u8]) -> Vec<u8> {
    let mut packet = vec![0xC2];
    packet.extend(openpgp_length(body.len()));
    packet.extend_from_slice(body);
    packet
}

/// `packet` in the ASCII armor of a signature (RFC 9580 § 6.2), as a
/// commit's `gpgsig` header carries it: base64 in lines of 64.
fn armored_signature(packet: &[u8]) -> String {
    let base64 = STANDARD.encode(packet);
    let lines: Vec<&str> = base64
        .as_bytes()
        .chunks(64)
        .map(|line| std::str::from_utf8(line).expect("base64 is ASCII"))
        .collect();
    format!(
        "-----BEGIN PGP SIGNATURE-----\n\n{}\n-----END PGP SIGNATURE-----",
        lines.join("\n")
    )
}

/// The OpenPGP feature a signature names.
fn openpgp_key(key: &str) -> Option<(FeatureKind, String)> {
    Some((FeatureKind::OpenpgpKey, key.to_string()))
}

/// Every key type OpenSSH reads (sshd(8) § "AUTHORIZED_KEYS FILE FORMAT",
/// <https://man.openbsd.org/sshd#AUTHORIZED_KEYS_FILE_FORMAT>), the forms
/// `ssh-keygen -Y sign` can sign a commit with, names its `SHA256:`
/// fingerprint (the unpadded base64 of the SHA-256 of the blob); a line of
/// another type names no key, even when its blob is well formed and names
/// that same type.
#[test]
fn vam_ssh_key_lines_need_an_openssh_key_type() {
    assert_eq!(
        ssh_fingerprint_of_public_key(ED25519_LINE).as_deref(),
        Some(ED25519_FINGERPRINT)
    );
    assert_eq!(
        ssh_fingerprint_of_public_key(ECDSA_LINE).as_deref(),
        Some(ECDSA_FINGERPRINT)
    );

    // The same two keys as FIDO security keys, after OpenSSH's PROTOCOL.u2f
    // (<https://github.com/openssh/openssh-portable/blob/master/PROTOCOL.u2f>):
    // the type, the key (and the curve), and the application, `ssh:`.
    let ed25519 = blob_of(ED25519_LINE);
    let ed25519_key = &ed25519[ed25519.len() - 32..];
    let ecdsa = blob_of(ECDSA_LINE);
    let ecdsa_point = &ecdsa[ecdsa.len() - 65..];
    let security_keys = [
        (
            key_line("sk-ssh-ed25519@openssh.com", &[ed25519_key, b"ssh:"]),
            "SHA256:+k8xOoCI1FfyPrpmzONgW1k/0jUTZJo+o46I36e3LNs",
        ),
        (
            key_line(
                "sk-ecdsa-sha2-nistp256@openssh.com",
                &[b"nistp256", ecdsa_point, b"ssh:"],
            ),
            "SHA256:YkCUH7D9tFFJVtYLUNJdJa/JRRN5A0R50gVC2Tb3Fkg",
        ),
    ];
    for (line, fingerprint) in &security_keys {
        assert_eq!(
            ssh_fingerprint_of_public_key(line).as_deref(),
            Some(*fingerprint),
            "{line}"
        );
    }

    // RFC 6187's X.509 key type is an SSH public key algorithm OpenSSH does
    // not read, so `git` cannot sign with it: no fingerprint, though the
    // blob decodes and names the line's type.
    let x509 = key_line("x509v3-ssh-rsa", &[ed25519_key]);
    assert_eq!(ssh_fingerprint_of_public_key(&x509), None, "{x509}");
}

/// A key block yields the fingerprint of its primary key and of each subkey
/// (RFC 9580 § 5.5.4: the SHA-1 of a v4 key packet, the SHA-256 of a v6 one),
/// whichever header format frames its packets: the forge import records the
/// fingerprints GitLab's armored blocks carry, so they must be the ones
/// `gpg` and the RFC print.
#[test]
fn vam_key_blocks_fingerprint_v4_and_v6_keys_in_either_header_format() {
    let rsa = vec![RSA_PRIMARY.to_string(), RSA_SUBKEY.to_string()];
    assert_eq!(openpgp_public_key_fingerprints(RSA_KEY_BLOCK), rsa);
    assert_eq!(
        openpgp_public_key_fingerprints(RSA_KEY_BLOCK_OPENPGP_FORMAT),
        rsa
    );
    assert_eq!(
        openpgp_public_key_fingerprints(V6_CERTIFICATE),
        vec![V6_PRIMARY.to_string(), V6_SUBKEY.to_string()]
    );
}

/// A real signature names the fingerprint of the key that made it, the one
/// its key block yields: an RSA signature as `gpg` writes it (a two-octet
/// Legacy Format length) and a version 6 signature whose Issuer Fingerprint
/// follows six other subpackets.
#[test]
fn vam_real_signatures_name_the_key_that_made_them() {
    assert_eq!(
        signing_key_of_signature(RSA_SIGNATURE),
        openpgp_key(RSA_PRIMARY)
    );
    assert_eq!(
        signing_key_of_signature(V6_DIRECT_KEY_SIGNATURE),
        openpgp_key(V6_PRIMARY)
    );
}

/// The issuer is read wherever RFC 9580 § 5.2 lets a signature carry it: an
/// Issuer Fingerprint after other subpackets, one of them longer than 191
/// octets, in a packet longer than 191 octets under an OpenPGP Format
/// header (and it outranks the unhashed Issuer Key ID); a version 6
/// signature's Issuer Fingerprint in its unhashed area; and a version 3
/// signature's key id.
#[test]
fn vam_issuers_are_found_wherever_a_signature_carries_them() {
    // Version 4 (§ 5.2.3): version, type (a binary document), public-key
    // algorithm (EdDSALegacy), hash algorithm (SHA2-512), the hashed and
    // unhashed subpacket areas after their two-octet lengths, the hash's
    // left 16 bits, and the two MPIs of an EdDSA signature (never verified).
    let review = "reviewed-by: alice@example.org; ".repeat(6);
    let long_notation = subpacket(20, &notation("vam@example.org", &review));
    assert_eq!(long_notation[..3], [0xC0, 24, 20], "a two-octet length");
    let mut issuer = vec![4];
    issuer.extend(bytes_of_hex(ED25519_PGP_FINGERPRINT));
    let mut hashed = subpacket(2, &CREATED);
    hashed.extend(long_notation);
    hashed.extend(subpacket(33, &issuer));
    let unhashed = subpacket(16, &bytes_of_hex(ED25519_KEY_ID));
    let mut body = vec![4, 0x00, 22, 10];
    for area in [&hashed, &unhashed] {
        body.extend(u16::try_from(area.len()).expect("short").to_be_bytes());
        body.extend_from_slice(area);
    }
    body.extend([0xB2, 0x6E]);
    for _ in 0..2 {
        body.extend([0x00, 0xFF]);
        body.extend([0x5A; 32]);
    }
    let packet = openpgp_format_signature(&body);
    assert_eq!(packet[..3], [0xC2, 0xC0, 0x8F], "a two-octet length");
    assert_eq!(
        signing_key_of_signature(&armored_signature(&packet)),
        openpgp_key(ED25519_PGP_FINGERPRINT)
    );

    // Version 6 (§ 5.2.3): four-octet area lengths, then the salt's size and
    // the salt (32 octets for SHA2-512) and a native Ed25519 signature. The
    // hashed area holds a critical creation time and a notation; the Issuer
    // Fingerprint (a version octet, then 32) is unhashed.
    let mut issuer = vec![6];
    issuer.extend(bytes_of_hex(V6_PRIMARY));
    let mut hashed = subpacket(0x80 | 2, &CREATED);
    hashed.extend(subpacket(
        20,
        &notation("vam@example.org", "signed by the release pipeline"),
    ));
    let unhashed = subpacket(33, &issuer);
    let mut body = vec![6, 0x00, 27, 10];
    for area in [&hashed, &unhashed] {
        body.extend(u32::try_from(area.len()).expect("short").to_be_bytes());
        body.extend_from_slice(area);
    }
    body.extend([0xB2, 0x6E, 32]);
    body.extend([0x11; 32]);
    body.extend([0xA5; 64]);
    assert_eq!(
        signing_key_of_signature(&armored_signature(&openpgp_format_signature(&body))),
        openpgp_key(V6_PRIMARY)
    );

    // Version 3 (§ 5.2.2): version, the hashed material's length (5), type,
    // creation time, the signer's key id, public-key algorithm (RSA), hash
    // algorithm (SHA2-256), the left 16 bits and one 2048-bit MPI, under a
    // Legacy Format header with a two-octet length (`0x89`).
    let mut body = vec![3, 5, 0x00];
    body.extend(CREATED);
    body.extend(bytes_of_hex(RSA_KEY_ID));
    body.extend([1, 8, 0xB2, 0x6E, 0x08, 0x00]);
    body.extend([0xC5; 256]);
    let mut packet = vec![0x89];
    packet.extend(u16::try_from(body.len()).expect("short").to_be_bytes());
    packet.extend(body);
    assert_eq!(
        signing_key_of_signature(&armored_signature(&packet)),
        openpgp_key(RSA_KEY_ID)
    );
}
