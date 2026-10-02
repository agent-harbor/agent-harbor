// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keyed digests of logical-item candidates.
//!
//! Every correction proposal names the candidate revision it was computed
//! from and that revision's digest (`specs/Active-Proxy.md` §"V1 subprocess
//! model": "Every `item/evaluate` request carries the original digest,
//! current candidate revision and digest … The host rejects a stale
//! digest"). The same construction yields the provider-original and
//! agent-delivered digests of the audit record, which the spec requires to be
//! deployment-keyed so they "cannot become a dictionary oracle for sensitive
//! content" (§"Audit and observability"). A digest is therefore
//! `blake3::keyed_hash(key, DOMAIN || 0x00 || canonical(item))` under a
//! 32-byte key the host supplies.
//!
//! The canonical encoding covers exactly the model-visible content of a
//! candidate: the wire format, every provider identifier and the provider
//! position, the item kind, the tool name, the input carrier, and the exact
//! input or text. It deliberately excludes the response transport and the
//! raw-frame representations, which no correction can change: the same item
//! decoded from a JSON body and from an SSE stream has one digest. Argument
//! text is hashed exactly, not as a parsed value, because a correction may
//! change only serialization (for example canonical JSON).
//!
//! Each field is encoded as a one-byte tag, a fixed-width little-endian
//! integer, or a length-prefixed (`u64` little-endian) UTF-8 string; an
//! optional field is `0x00` when absent and `0x01` followed by the value when
//! present. The encoding is therefore prefix-free and injective.

use std::fmt;

use crate::item::{ArgumentCarrier, ItemBody, ItemIdentity, TextChannel, ToolInput, WireFormat};

/// Domain separation for item digests; a new canonical encoding gets a new
/// version suffix.
const DOMAIN: &[u8] = b"ah-active-proxy/item-digest/v1";

/// Deployment key of [`ItemDigest`]s. The key never appears in debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct DigestKey([u8; 32]);

impl DigestKey {
    /// A digest key from 32 secret bytes.
    pub fn new(key: [u8; 32]) -> Self {
        Self(key)
    }
}

impl fmt::Debug for DigestKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DigestKey(<redacted>)")
    }
}

/// Keyed digest of one candidate revision of a logical item.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ItemDigest([u8; 32]);

impl ItemDigest {
    /// Digest of the item content `format`, `identity`, `body` under `key`.
    pub fn compute(
        key: &DigestKey,
        format: WireFormat,
        identity: &ItemIdentity,
        body: &ItemBody,
    ) -> Self {
        let mut hasher = blake3::Hasher::new_keyed(&key.0);
        hasher.update(DOMAIN);
        hasher.update(&[0]);
        hasher.update(&canonical_bytes(format, identity, body));
        Self(*hasher.finalize().as_bytes())
    }

    /// The raw digest bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for ItemDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for ItemDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ItemDigest({self})")
    }
}

/// The canonical byte encoding hashed by [`ItemDigest::compute`].
pub(crate) fn canonical_bytes(
    format: WireFormat,
    identity: &ItemIdentity,
    body: &ItemBody,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(match format {
        WireFormat::OpenAiChatCompletions => 0,
        WireFormat::OpenAiResponses => 1,
        WireFormat::AnthropicMessages => 2,
        WireFormat::GeminiGenerateContent => 3,
    });
    put_opt_str(&mut out, identity.response_id.as_deref());
    put_opt_str(&mut out, identity.item_id.as_deref());
    put_opt_str(&mut out, identity.call_id.as_deref());
    out.extend_from_slice(&identity.position.choice.to_le_bytes());
    out.extend_from_slice(&identity.position.index.to_le_bytes());
    match identity.position.content_index {
        None => out.push(0),
        Some(index) => {
            out.push(1);
            out.extend_from_slice(&index.to_le_bytes());
        }
    }
    match body {
        ItemBody::ToolCall(call) => {
            out.push(0);
            put_str(&mut out, &call.name);
            match &call.input {
                ToolInput::Json(arguments) => {
                    out.push(0);
                    out.push(match arguments.carrier() {
                        ArgumentCarrier::JsonString => 0,
                        ArgumentCarrier::JsonValue => 1,
                    });
                    put_str(&mut out, arguments.text());
                }
                ToolInput::Freeform { text } => {
                    out.push(1);
                    put_str(&mut out, text);
                }
            }
        }
        ItemBody::Text(text) => {
            out.push(1);
            out.push(match text.channel {
                TextChannel::Output => 0,
                TextChannel::Refusal => 1,
            });
            put_str(&mut out, &text.text);
        }
    }
    out
}

fn put_str(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(&(value.len() as u64).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
}

fn put_opt_str(out: &mut Vec<u8>, value: Option<&str>) {
    match value {
        None => out.push(0),
        Some(value) => {
            out.push(1);
            put_str(out, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item::{ItemPosition, JsonArguments, TextItem, ToolCallItem};

    fn identity() -> ItemIdentity {
        ItemIdentity {
            response_id: Some("resp_1".to_owned()),
            item_id: Some("fc_1".to_owned()),
            call_id: Some("call_1".to_owned()),
            position: ItemPosition {
                choice: 0,
                index: 2,
                content_index: None,
            },
        }
    }

    fn tool(name: &str, text: &str, carrier: ArgumentCarrier) -> ItemBody {
        ItemBody::ToolCall(ToolCallItem {
            name: name.to_owned(),
            input: ToolInput::Json(JsonArguments::new(text.to_owned(), carrier)),
        })
    }

    #[test]
    fn canonical_encoding_is_exact_and_fixed() {
        crate::test_log::run_logged("canonical_encoding_is_exact_and_fixed", |_log| {
            let body = tool("shell", "{}", ArgumentCarrier::JsonString);
            let mut expected = vec![1_u8];
            for value in ["resp_1", "fc_1", "call_1"] {
                expected.push(1);
                expected.extend_from_slice(&(value.len() as u64).to_le_bytes());
                expected.extend_from_slice(value.as_bytes());
            }
            expected.extend_from_slice(&0_u32.to_le_bytes());
            expected.extend_from_slice(&2_u32.to_le_bytes());
            expected.push(0);
            expected.push(0);
            expected.extend_from_slice(&5_u64.to_le_bytes());
            expected.extend_from_slice(b"shell");
            expected.extend_from_slice(&[0, 0]);
            expected.extend_from_slice(&2_u64.to_le_bytes());
            expected.extend_from_slice(b"{}");
            assert_eq!(
                canonical_bytes(WireFormat::OpenAiResponses, &identity(), &body),
                expected
            );

            let mut bare = ItemIdentity::default();
            bare.position.content_index = Some(7);
            let text = ItemBody::Text(TextItem {
                channel: TextChannel::Refusal,
                text: "no".to_owned(),
            });
            let mut expected = vec![3_u8, 0, 0, 0];
            expected.extend_from_slice(&0_u32.to_le_bytes());
            expected.extend_from_slice(&0_u32.to_le_bytes());
            expected.push(1);
            expected.extend_from_slice(&7_u32.to_le_bytes());
            expected.extend_from_slice(&[1, 1]);
            expected.extend_from_slice(&2_u64.to_le_bytes());
            expected.extend_from_slice(b"no");
            assert_eq!(
                canonical_bytes(WireFormat::GeminiGenerateContent, &bare, &text),
                expected
            );
        });
    }

    #[test]
    fn every_content_field_changes_the_digest() {
        crate::test_log::run_logged("every_content_field_changes_the_digest", |_log| {
            let key = DigestKey::new([7; 32]);
            let base_body = tool("shell", "{}", ArgumentCarrier::JsonString);
            let base =
                ItemDigest::compute(&key, WireFormat::OpenAiResponses, &identity(), &base_body);
            assert_eq!(
                base,
                ItemDigest::compute(&key, WireFormat::OpenAiResponses, &identity(), &base_body)
            );
            let mut variants = Vec::new();
            for format in [
                WireFormat::OpenAiChatCompletions,
                WireFormat::AnthropicMessages,
                WireFormat::GeminiGenerateContent,
            ] {
                variants.push(ItemDigest::compute(&key, format, &identity(), &base_body));
            }
            let mut changed = Vec::new();
            for edit in 0..7 {
                let mut id = identity();
                match edit {
                    0 => id.response_id = None,
                    1 => id.item_id = Some("fc_2".to_owned()),
                    2 => id.call_id = None,
                    3 => id.position.choice = 1,
                    4 => id.position.index = 3,
                    5 => id.position.content_index = Some(0),
                    _ => id.position.content_index = Some(1),
                }
                changed.push(id);
            }
            for id in &changed {
                variants.push(ItemDigest::compute(
                    &key,
                    WireFormat::OpenAiResponses,
                    id,
                    &base_body,
                ));
            }
            for body in [
                tool("shell2", "{}", ArgumentCarrier::JsonString),
                tool("shell", "{ }", ArgumentCarrier::JsonString),
                tool("shell", "{}", ArgumentCarrier::JsonValue),
                ItemBody::ToolCall(ToolCallItem {
                    name: "shell".to_owned(),
                    input: ToolInput::Freeform {
                        text: "{}".to_owned(),
                    },
                }),
                ItemBody::Text(TextItem {
                    channel: TextChannel::Output,
                    text: "{}".to_owned(),
                }),
                ItemBody::Text(TextItem {
                    channel: TextChannel::Refusal,
                    text: "{}".to_owned(),
                }),
            ] {
                variants.push(ItemDigest::compute(
                    &key,
                    WireFormat::OpenAiResponses,
                    &identity(),
                    &body,
                ));
            }
            variants.push(ItemDigest::compute(
                &DigestKey::new([8; 32]),
                WireFormat::OpenAiResponses,
                &identity(),
                &base_body,
            ));
            let mut all = variants.clone();
            all.push(base);
            let unique: std::collections::HashSet<_> = all.iter().collect();
            assert_eq!(unique.len(), all.len(), "{all:?}");

            // The digest is the keyed Blake3 hash of the domain and encoding.
            let mut hasher = blake3::Hasher::new_keyed(&[7; 32]);
            hasher.update(b"ah-active-proxy/item-digest/v1\0");
            hasher.update(&canonical_bytes(
                WireFormat::OpenAiResponses,
                &identity(),
                &base_body,
            ));
            assert_eq!(base.as_bytes(), hasher.finalize().as_bytes());
            let hex = base.to_string();
            assert_eq!(hex.len(), 64);
            assert!(hex.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
            assert_eq!(format!("{base:?}"), format!("ItemDigest({hex})"));
            assert_eq!(&hex[..2], format!("{:02x}", base.as_bytes()[0]));
            assert_eq!(format!("{key:?}"), "DigestKey(<redacted>)");
        });
    }
}
