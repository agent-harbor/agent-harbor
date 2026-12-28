// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The revocation list an authority signs, the same parser on both sides.
//!
//! One UTF-8 file with LF line ends: the body, then an armored SSH signature
//! (`ssh-keygen -Y sign -n` [`SIGNATURE_NAMESPACE`]) over the body's exact
//! bytes. The body is
//!
//! ```text
//! ah-key-revocations 1
//! authority <name>
//! ca SHA256:<fingerprint of the authority's user CA>
//! version <u64>
//! issued <unix seconds>
//! serial <n>            or  serial <first>-<last>          [ca SHA256:<fingerprint>]
//! id <certificate key ID, the rest of the line>
//! disconnect <n>        or  disconnect <first>-<last>      [ca SHA256:<fingerprint>]
//! ```
//!
//! with the header lines in this order, then any number of entries and no
//! other line: a target refuses a list with a line it does not know.
//!
//! * A `serial` or `id` entry revokes certificates of the CA the header
//!   names. With a `ca` suffix, a `serial` entry revokes certificates of
//!   that CA instead, another authority's: so a block works while that
//!   authority can't be reached. The target applies each entry under the
//!   CA it names, which must be one of its configured authorities' CAs.
//! * A `disconnect` entry names revoked certificates whose open connections
//!   end: each of its serials must be revoked by a `serial` entry of the
//!   same CA in the same list.
//!
//! Entries only refuse: no list can lift what another one refuses.

use std::collections::{BTreeMap, BTreeSet};

/// The namespace of the list's SSH signature: a signature made for any
/// other purpose does not verify as a list.
pub const SIGNATURE_NAMESPACE: &str = "ah-key-revocations@agent-harbor";

/// The first line of every list of this format.
pub const FORMAT_LINE: &str = "ah-key-revocations 1";

/// The largest signed file a target accepts.
pub const MAX_SIGNED_BYTES: usize = 16 * 1024 * 1024;

const SIGNATURE_BEGIN: &str = "-----BEGIN SSH SIGNATURE-----\n";
const SIGNATURE_END: &str = "-----END SSH SIGNATURE-----";

/// One entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Entry {
    /// Certificates with a serial from `first` to `last`, both included, are
    /// revoked.
    Serials {
        /// The first serial.
        first: u64,
        /// The last serial.
        last: u64,
        /// Their CA's fingerprint when it is not the list's own CA.
        ca: Option<String>,
    },
    /// Certificates with this key ID are revoked.
    KeyId(String),
    /// Open connections that logged in with a certificate with a serial from
    /// `first` to `last`, all revoked by this list, end.
    Disconnect {
        /// The first serial.
        first: u64,
        /// The last serial.
        last: u64,
        /// Their CA's fingerprint when it is not the list's own CA.
        ca: Option<String>,
    },
}

/// What one authority revoked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationList {
    /// The authority's name, as targets and brokers configure it.
    pub authority: String,
    /// `SHA256:` and the base64 fingerprint of the authority's user CA, as
    /// `ssh-keygen -l -E sha256` prints it.
    pub ca_fingerprint: String,
    /// Rises with every change: a target refuses a lower one.
    pub version: u64,
    /// When the authority wrote it, in seconds since the epoch.
    pub issued_unix: u64,
    /// The revocations, in the file's order.
    pub entries: Vec<Entry>,
}

/// Why a file is not a list.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {reason}")]
pub struct ParseError {
    /// The line it stopped at, counted from 1 (0: the file as a whole).
    pub line: usize,
    /// What is wrong.
    pub reason: String,
}

fn error(line: usize, reason: impl Into<String>) -> ParseError {
    ParseError {
        line,
        reason: reason.into(),
    }
}

/// An authority name: 1 to 64 of `A-Z a-z 0-9 . _ -`.
pub fn valid_authority_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// A fingerprint as `ssh-keygen -l -E sha256` prints it: `SHA256:` and 43
/// characters of unpadded base64.
pub fn valid_fingerprint(fingerprint: &str) -> bool {
    fingerprint.strip_prefix("SHA256:").is_some_and(|digest| {
        digest.len() == 43
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/')
    })
}

/// A decimal number as the format writes it: digits only, no sign and no
/// leading zero.
fn number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if text.len() > 1 && text.starts_with('0') {
        return None;
    }
    text.parse().ok()
}

fn header<'a>(lines: &[&'a str], index: usize, key: &str) -> Result<&'a str, ParseError> {
    let line = lines.get(index).ok_or_else(|| error(index + 1, format!("no {key} line")))?;
    line.strip_prefix(key)
        .and_then(|rest| rest.strip_prefix(' '))
        .ok_or_else(|| error(index + 1, format!("expected `{key} ...`, found {line:?}")))
}

impl RevocationList {
    /// Parse a body (the signed part of the file), refusing anything the
    /// format does not allow.
    pub fn parse(body: &str) -> Result<Self, ParseError> {
        if body.is_empty() {
            return Err(error(0, "the list is empty"));
        }
        let text = body
            .strip_suffix('\n')
            .ok_or_else(|| error(0, "the list does not end with a line end"))?;
        if text.contains('\r') {
            return Err(error(0, "the list has a carriage return"));
        }
        let lines: Vec<&str> = text.split('\n').collect();
        if lines[0] != FORMAT_LINE {
            return Err(error(
                1,
                format!("expected {FORMAT_LINE:?}, found {:?}", lines[0]),
            ));
        }
        let authority = header(&lines, 1, "authority")?;
        if !valid_authority_name(authority) {
            return Err(error(2, format!("{authority:?} is not an authority name")));
        }
        let ca_fingerprint = header(&lines, 2, "ca")?;
        if !valid_fingerprint(ca_fingerprint) {
            return Err(error(
                3,
                format!("{ca_fingerprint:?} is not a SHA256 fingerprint"),
            ));
        }
        let version = header(&lines, 3, "version").and_then(|value| {
            number(value).ok_or_else(|| error(4, format!("version {value:?}")))
        })?;
        let issued_unix = header(&lines, 4, "issued")
            .and_then(|value| number(value).ok_or_else(|| error(5, format!("issued {value:?}"))))?;
        let mut entries = Vec::new();
        let mut seen = BTreeSet::new();
        for (index, line) in lines.iter().enumerate().skip(5) {
            let line_number = index + 1;
            let entry = if let Some(rest) = line.strip_prefix("serial ") {
                let (first, last, ca) = serials(line_number, "serial", rest, ca_fingerprint)?;
                Entry::Serials { first, last, ca }
            } else if let Some(rest) = line.strip_prefix("disconnect ") {
                let (first, last, ca) = serials(line_number, "disconnect", rest, ca_fingerprint)?;
                Entry::Disconnect { first, last, ca }
            } else if let Some(id) = line.strip_prefix("id ") {
                // ssh-keygen's specification cuts a line at '#' and trims
                // spaces around it: such a key ID would revoke another one.
                if id.is_empty()
                    || id.chars().any(char::is_control)
                    || id.contains('#')
                    || id.trim() != id
                {
                    return Err(error(
                        line_number,
                        "an id line needs a key ID without control characters, '#', or \
                         spaces at either end",
                    ));
                }
                Entry::KeyId(id.to_string())
            } else {
                return Err(error(line_number, format!("not an entry: {line:?}")));
            };
            if !seen.insert(entry.clone()) {
                return Err(error(line_number, "the entry appears twice"));
            }
            entries.push((line_number, entry));
        }
        for (line_number, entry) in &entries {
            if let Entry::Disconnect { first, last, ca } = entry {
                if !revoked(&entries, ca.as_deref(), *first, *last) {
                    return Err(error(
                        *line_number,
                        format!(
                            "disconnect {first}-{last}: a serial no serial entry of the same CA \
                             revokes"
                        ),
                    ));
                }
            }
        }
        let entries = entries.into_iter().map(|(_, entry)| entry).collect();
        Ok(Self {
            authority: authority.to_string(),
            ca_fingerprint: ca_fingerprint.to_string(),
            version,
            issued_unix,
            entries,
        })
    }

    /// The body for the authority to sign. Refuses a list that would not
    /// parse, so a written list always reads back the same.
    pub fn encode(&self) -> Result<String, ParseError> {
        let mut text = format!(
            "{FORMAT_LINE}\nauthority {}\nca {}\nversion {}\nissued {}\n",
            self.authority, self.ca_fingerprint, self.version, self.issued_unix
        );
        for entry in &self.entries {
            match entry {
                Entry::Serials { first, last, ca } => {
                    text.push_str(&format!("serial {}\n", range_text(*first, *last, ca)))
                }
                Entry::Disconnect { first, last, ca } => {
                    text.push_str(&format!("disconnect {}\n", range_text(*first, *last, ca)))
                }
                Entry::KeyId(id) => text.push_str(&format!("id {id}\n")),
            }
        }
        let parsed = Self::parse(&text)?;
        if parsed != *self {
            return Err(error(0, "the list does not read back as written"));
        }
        Ok(text)
    }

    /// The revocations in `ssh-keygen -k`'s specification format, by the
    /// fingerprint of the CA each is to be applied under (`-s`): the
    /// header's CA for its own entries, another for entries that name it.
    pub fn krl_specs(&self) -> BTreeMap<String, String> {
        let mut specs: BTreeMap<String, String> = BTreeMap::new();
        for entry in &self.entries {
            let (ca, line) = match entry {
                // ssh-keygen refuses a range whose ends are equal
                // ("invalid serial range 7:7").
                Entry::Serials { first, last, ca } if first == last => {
                    (ca, format!("serial: {first}\n"))
                }
                Entry::Serials { first, last, ca } => (ca, format!("serial: {first}-{last}\n")),
                Entry::KeyId(id) => (&None, format!("id: {id}\n")),
                Entry::Disconnect { .. } => continue,
            };
            let ca = ca.as_deref().unwrap_or(&self.ca_fingerprint);
            specs.entry(ca.to_string()).or_default().push_str(&line);
        }
        specs
    }

    /// The certificates whose open connections end, as (CA fingerprint,
    /// first serial, last serial).
    pub fn disconnects(&self) -> Vec<(String, u64, u64)> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Disconnect { first, last, ca } => Some((
                    ca.clone().unwrap_or_else(|| self.ca_fingerprint.clone()),
                    *first,
                    *last,
                )),
                _ => None,
            })
            .collect()
    }

    /// The CAs other than its own that the list names.
    pub fn other_cas(&self) -> BTreeSet<&str> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Serials { ca, .. } | Entry::Disconnect { ca, .. } => ca.as_deref(),
                Entry::KeyId(_) => None,
            })
            .collect()
    }
}

/// `<n>` or `<first>-<last>`, then ` ca <fingerprint>` for another CA.
fn range_text(first: u64, last: u64, ca: &Option<String>) -> String {
    let range = if first == last {
        first.to_string()
    } else {
        format!("{first}-{last}")
    };
    match ca {
        Some(ca) => format!("{range} ca {ca}"),
        None => range,
    }
}

/// The serials and CA of a `serial` or `disconnect` line's rest. A suffix
/// that names the list's own CA is refused, so each entry has one form.
fn serials(
    line_number: usize,
    kind: &str,
    rest: &str,
    own_ca: &str,
) -> Result<(u64, u64, Option<String>), ParseError> {
    let (range, ca) = match rest.split_once(' ') {
        Some((range, suffix)) => {
            let ca = suffix.strip_prefix("ca ").filter(|ca| valid_fingerprint(ca));
            match ca {
                Some(ca) if ca == own_ca => {
                    return Err(error(
                        line_number,
                        format!("{kind} {rest:?}: the list's own CA is named by no suffix"),
                    ));
                }
                Some(ca) => (range, Some(ca.to_string())),
                None => {
                    return Err(error(
                        line_number,
                        format!(
                            "{kind} {rest:?}: after the serials only `ca SHA256:<fingerprint>`"
                        ),
                    ));
                }
            }
        }
        None => (rest, None),
    };
    let (first, last) = match range.split_once('-') {
        Some((first, last)) => (number(first), number(last)),
        None => (number(range), number(range)),
    };
    match (first, last) {
        (Some(first), Some(last)) if first >= 1 && first <= last => Ok((first, last, ca)),
        _ => Err(error(
            line_number,
            format!("{kind} {range:?}: a serial from 1, or a range low-high"),
        )),
    }
}

/// Whether `serial` entries of CA `ca` among `entries` revoke every serial
/// from `first` to `last`.
fn revoked(entries: &[(usize, Entry)], ca: Option<&str>, first: u64, last: u64) -> bool {
    let mut ranges: Vec<(u64, u64)> = entries
        .iter()
        .filter_map(|(_, entry)| match entry {
            Entry::Serials {
                first,
                last,
                ca: entry_ca,
            } if entry_ca.as_deref() == ca => Some((*first, *last)),
            _ => None,
        })
        .collect();
    ranges.sort_unstable();
    let mut next = first;
    for (low, high) in ranges {
        if low > next {
            break;
        }
        if high >= next {
            if high >= last {
                return true;
            }
            next = high + 1;
        }
    }
    false
}

/// A signed file, split into the body and its armored signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signed<'a> {
    /// The signed bytes.
    pub body: &'a [u8],
    /// The armored signature, `-----BEGIN SSH SIGNATURE-----` to the end.
    pub signature: &'a [u8],
}

/// Split a signed file. The signature starts at the one line
/// `-----BEGIN SSH SIGNATURE-----` and runs to the end of the file.
pub fn split_signed(file: &[u8]) -> Result<Signed<'_>, ParseError> {
    if file.is_empty() {
        return Err(error(0, "the file is empty"));
    }
    if file.len() > MAX_SIGNED_BYTES {
        return Err(error(
            0,
            format!("the file is larger than {MAX_SIGNED_BYTES} bytes"),
        ));
    }
    let begin = SIGNATURE_BEGIN.as_bytes();
    let starts: Vec<usize> = (0..file.len())
        .filter(|&at| (at == 0 || file[at - 1] == b'\n') && file[at..].starts_with(begin))
        .collect();
    let [start] = starts[..] else {
        return Err(error(
            0,
            format!("the file has {} signatures, not one", starts.len()),
        ));
    };
    if start == 0 {
        return Err(error(0, "the file has a signature and no list"));
    }
    let signature = &file[start..];
    let end = SIGNATURE_END.as_bytes();
    let trimmed = signature.strip_suffix(b"\n").unwrap_or(signature);
    if !trimmed.ends_with(end) {
        return Err(error(0, "the signature is cut off"));
    }
    Ok(Signed {
        body: &file[..start],
        signature,
    })
}

/// Join a body and its armored signature into the file targets fetch.
pub fn join_signed(body: &str, signature: &str) -> Vec<u8> {
    let mut file = body.as_bytes().to_vec();
    file.extend_from_slice(signature.as_bytes());
    if !signature.ends_with('\n') {
        file.push(b'\n');
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINGERPRINT: &str = "SHA256:ywU1ATqm7hQYcdwVqtRNXjgFh6Kr/iYvCoOedAggt9s";
    const OTHER: &str = "SHA256:Q2xpZW50IGtleSBvZiBhbm90aGVyIGF1dGhvcml0eQ0";

    fn list() -> RevocationList {
        RevocationList {
            authority: "authority-a".into(),
            ca_fingerprint: FINGERPRINT.into(),
            version: 12,
            issued_unix: 1_798_000_000,
            entries: vec![
                Entry::Serials {
                    first: 7,
                    last: 7,
                    ca: None,
                },
                Entry::Serials {
                    first: 20,
                    last: 31,
                    ca: None,
                },
                Entry::KeyId("ah-session build-02/s-1 nightly".into()),
            ],
        }
    }

    #[test]
    fn a_list_round_trips_and_names_its_entries_for_ssh_keygen() {
        let body = list().encode().expect("encode");
        assert_eq!(
            body,
            format!(
                "ah-key-revocations 1\nauthority authority-a\nca {FINGERPRINT}\nversion 12\n\
                 issued 1798000000\nserial 7\nserial 20-31\nid ah-session build-02/s-1 nightly\n"
            )
        );
        assert_eq!(RevocationList::parse(&body), Ok(list()));
        assert_eq!(
            list().krl_specs(),
            BTreeMap::from([(
                FINGERPRINT.to_string(),
                "serial: 7\nserial: 20-31\nid: ah-session build-02/s-1 nightly\n".to_string()
            )])
        );
        assert!(list().disconnects().is_empty());
        let empty = RevocationList {
            entries: Vec::new(),
            ..list()
        };
        assert_eq!(
            RevocationList::parse(&empty.encode().expect("encode")),
            Ok(empty)
        );
    }

    #[test]
    fn anything_the_format_does_not_allow_is_refused() {
        let body = list().encode().expect("encode");
        let refused = [
            String::new(),
            body.trim_end().to_string(),
            body.replace('\n', "\r\n"),
            body.replace("ah-key-revocations 1", "ah-key-revocations 2"),
            body.replace("authority authority-a", "authority a/b"),
            body.replace("authority authority-a\n", ""),
            body.replace(FINGERPRINT, "SHA256:short"),
            body.replace("version 12", "version 012"),
            body.replace("version 12", "version -1"),
            body.replace("version 12", "version 18446744073709551616"),
            body.replace("issued 1798000000", "issued soon"),
            body.replace("serial 7\n", "serial 0\n"),
            body.replace("serial 20-31", "serial 31-20"),
            body.replace("serial 7\n", "serial 7\nserial 7\n"),
            body.replace("id ah-session", "id \u{1b}ah-session"),
            format!("{body}id \n"),
            // ssh-keygen cuts a line at '#' and trims spaces and tabs: these
            // would revoke another key ID than the one named.
            body.replace("s-1 nightly", "s-1 #nightly"),
            body.replace("s-1 nightly", "s-1 nightly "),
            body.replace("s-1 nightly", "s-1 nightly\t"),
            body.replace("id ah-session", "id  ah-session"),
            format!("{body}\n"),
            format!("{body}# a comment\n"),
            // Every other kind of line ssh-keygen's specification reads, and
            // ssh-keygen's own spelling of the two this format has: none of
            // them is an entry here.
            format!("{body}key: ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA\n"),
            format!("{body}key ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA\n"),
            format!("{body}sha1: 3f786850e387550fdab836ed7e6dc881de23001b\n"),
            format!("{body}sha256: ywU1ATqm7hQYcdwVqtRNXjgFh6Kr/iYvCoOedAggt9s\n"),
            format!("{body}hash: SHA256:ywU1ATqm7hQYcdwVqtRNXjgFh6Kr/iYvCoOedAggt9s\n"),
            format!("{body}serial: 7\n"),
            format!("{body}id: ah-session build-02/s-2\n"),
            format!("{body}ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA\n"),
            format!("{body} serial 8\n"),
            format!("{body}Serial 8\n"),
            // A disconnect of a serial no serial entry revokes, in part or
            // under another CA.
            format!("{body}disconnect 8\n"),
            format!("{body}disconnect 20-32\n"),
            format!("{body}disconnect 6-7\n"),
            format!("{body}disconnect 7 ca {OTHER}\n"),
            format!("{body}disconnect 7\ndisconnect 7\n"),
            format!("{body}disconnect 0\n"),
            // A ca suffix: only another CA's valid fingerprint, after a
            // serial or disconnect, and nothing after it.
            format!("{body}serial 8 ca {FINGERPRINT}\n"),
            format!("{body}serial 8 ca SHA256:short\n"),
            format!("{body}serial 8 ca {OTHER} x\n"),
            format!("{body}serial 8 ca  {OTHER}\n"),
            format!("{body}serial 8  ca {OTHER}\n"),
            format!("{body}serial 8 CA {OTHER}\n"),
            format!("{body}serial 8 {OTHER}\n"),
            format!("{body}serial 8 ca {OTHER}\nserial 8 ca {OTHER}\n"),
            format!("{body}id x ca {OTHER}\nid x ca {OTHER}\n"),
            format!("{body}disconnect: 7\n"),
        ];
        for text in refused {
            assert!(RevocationList::parse(&text).is_err(), "{text:?}");
        }
        let unnamed = RevocationList {
            authority: String::new(),
            ..list()
        };
        assert!(unnamed.encode().is_err());
    }

    #[test]
    fn disconnects_and_another_ca_s_serials_round_trip_and_apply_under_their_ca() {
        let mut both = list();
        both.entries.extend([
            Entry::Serials {
                first: 3,
                last: 4,
                ca: Some(OTHER.into()),
            },
            Entry::Disconnect {
                first: 7,
                last: 7,
                ca: None,
            },
            // Covered by two serial entries together.
            Entry::Serials {
                first: 32,
                last: 40,
                ca: None,
            },
            Entry::Disconnect {
                first: 25,
                last: 35,
                ca: None,
            },
            Entry::Disconnect {
                first: 4,
                last: 4,
                ca: Some(OTHER.into()),
            },
        ]);
        let body = both.encode().expect("encode");
        assert!(body.ends_with(&format!(
            "serial 3-4 ca {OTHER}\ndisconnect 7\nserial 32-40\ndisconnect 25-35\n\
             disconnect 4 ca {OTHER}\n"
        )));
        assert_eq!(RevocationList::parse(&body), Ok(both.clone()));
        assert_eq!(
            both.krl_specs(),
            BTreeMap::from([
                (
                    FINGERPRINT.to_string(),
                    "serial: 7\nserial: 20-31\nid: ah-session build-02/s-1 nightly\n\
                     serial: 32-40\n"
                        .to_string()
                ),
                (OTHER.to_string(), "serial: 3-4\n".to_string()),
            ])
        );
        assert_eq!(
            both.disconnects(),
            [
                (FINGERPRINT.to_string(), 7, 7),
                (FINGERPRINT.to_string(), 25, 35),
                (OTHER.to_string(), 4, 4),
            ]
        );
        assert_eq!(both.other_cas(), BTreeSet::from([OTHER]));
        // A gap between the serial entries is not covered.
        let gap = body.replace("serial 32-40\n", "serial 33-40\n");
        assert!(RevocationList::parse(&gap).is_err());
    }

    #[test]
    fn a_signed_file_splits_at_its_one_signature() {
        let body = list().encode().expect("encode");
        let signature = "-----BEGIN SSH SIGNATURE-----\nU1NIU0lH\n-----END SSH SIGNATURE-----\n";
        let file = join_signed(&body, signature);
        let signed = split_signed(&file).expect("split");
        assert_eq!(signed.body, body.as_bytes());
        assert_eq!(signed.signature, signature.as_bytes());
        let cut = &file[..file.len() - 10];
        assert!(split_signed(cut).is_err(), "a cut signature");
        assert!(split_signed(body.as_bytes()).is_err(), "no signature");
        assert!(split_signed(b"").is_err(), "empty");
        assert!(split_signed(signature.as_bytes()).is_err(), "no list");
        let twice = join_signed(&format!("{body}{signature}"), signature);
        assert!(split_signed(&twice).is_err(), "two signatures");
    }
}
