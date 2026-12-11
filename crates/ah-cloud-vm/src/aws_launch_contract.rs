// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore bootcmd boothook shellscript

//! The contract's launch parameters (`specs/Cloud-VM-AWS-Account-Contract.md`,
//! AWC-AREQ5 L2 and L5, and its "Launch parameters" section; AWP2).
//!
//! On an adapter that mints sessions every launch:
//!
//! - is refused before any create call when its region is not in
//!   `[cloud.aws.limits] regions` or its instance type not in
//!   `[cloud.aws.limits] instance-types` ([`check_allowlists`]), or when
//!   the root volume it configures or requests is larger than
//!   `[cloud.aws.limits] volume-gib` ([`check_volume_size`]);
//! - carries the guest's own **dead-man** in its user data
//!   ([`with_dead_man`]): a `bootcmd` that powers the machine off at the
//!   deadline the `ah:deadline` tag carries, with no client present, so with
//!   `InstanceInitiatedShutdownBehavior=terminate` (which every contract
//!   launch sets) the instance and its `DeleteOnTermination` volumes end;
//! - runs in a per-run security group the adapter creates, tagged at
//!   creation, admitting TCP 22 from the CIDRs of `[cloud.aws.network]
//!   ingress` only ([`AwsNetwork`]), unless the configuration names its own
//!   `security-group-ids` (the contract's `network.mode = given`).
//!
//! The dead-man keeps its deadline in **one place on the guest**,
//! [`DEAD_MAN_DEADLINE_FILE`], which it reads again every
//! [`DEAD_MAN_POLL_SECONDS`]: a later extension that keeps an instance alive
//! while work is scheduled could renew the deadline by replacing that file
//! atomically (and the `ah:deadline` tag with it). Nothing renews it today.
//!
//! References:
//! - cloud-init `bootcmd` (runs on every boot, `INSTANCE_ID` set):
//!   <https://cloudinit.readthedocs.io/en/latest/reference/modules.html#bootcmd>
//! - cloud-init MIME multi-part user data:
//!   <https://cloudinit.readthedocs.io/en/latest/explanation/format.html#mime-multi-part-archive>
//! - EC2 `RunInstances` (`InstanceInitiatedShutdownBehavior`):
//!   <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_RunInstances.html>
//! - EC2 `CreateSecurityGroup`, `AuthorizeSecurityGroupIngress`:
//!   <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_CreateSecurityGroup.html>,
//!   <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_AuthorizeSecurityGroupIngress.html>

use std::net::IpAddr;

use ah_cloud_bootstrap::AWS_MAX_IN_BAND_USER_DATA_BYTES;
use ah_vm::VmError;
use chrono::{DateTime, Utc};

use crate::aws_tags::{AwsLimits, format_deadline};

/// The `[cloud.aws.network]` keys.
pub const AWS_NETWORK_CONFIG_KEYS: &[&str] = &["ingress"];

/// The one port the per-run security group admits: SSH, which only the
/// plain base path needs (the session image's guest dials out).
pub const INGRESS_PORT: u16 = 22;

/// The guest directory the dead-man keeps its state in.
pub const DEAD_MAN_DIR: &str = "/var/lib/ah-deadman";
/// The one place on the guest the dead-man reads its deadline from (UTC RFC
/// 3339, the `ah:deadline` tag's value). A renewal would replace it
/// atomically; the dead-man reads it again every [`DEAD_MAN_POLL_SECONDS`].
pub const DEAD_MAN_DEADLINE_FILE: &str = "/var/lib/ah-deadman/deadline";
/// The transient systemd unit the dead-man runs as.
pub const DEAD_MAN_UNIT: &str = "ah-deadman";
/// How often the dead-man compares the clock with its deadline.
pub const DEAD_MAN_POLL_SECONDS: u32 = 10;

/// `[cloud.aws.network]`: who the per-run security group admits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AwsNetwork {
    /// `network.ingress`: the CIDRs admitted on TCP [`INGRESS_PORT`],
    /// normalised (`203.0.113.4/32`). Empty by default: the group admits
    /// nothing, and a plain base launch, which needs SSH, is refused until
    /// it is set. A prefix of length 0 (the whole internet) is refused when
    /// the configuration is read.
    pub ingress: Vec<String>,
}

impl AwsNetwork {
    /// Read `[cloud.aws.network]`. `ingress` is an array of CIDRs (or one
    /// comma-separated string). An unknown key, a malformed CIDR or one that
    /// admits every address is an error naming the key; a null table is the
    /// default (no ingress).
    pub fn from_config_table(table: &serde_json::Value) -> Result<Self, String> {
        if table.is_null() {
            return Ok(Self::default());
        }
        let map = table
            .as_object()
            .ok_or_else(|| format!("cloud.aws.network must be a table, not {table}"))?;
        if let Some(unknown) = map.keys().find(|k| !AWS_NETWORK_CONFIG_KEYS.contains(&k.as_str())) {
            return Err(format!(
                "cloud.aws.network.{unknown} is not a known key (known: {})",
                AWS_NETWORK_CONFIG_KEYS.join(", ")
            ));
        }
        let entries: Vec<String> = match map.get("ingress") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str().map(str::to_string).ok_or_else(|| {
                        format!(
                            "cloud.aws.network.ingress entries must be CIDR strings, not {item}"
                        )
                    })
                })
                .collect::<Result<_, _>>()?,
            Some(serde_json::Value::String(s)) => s.split(',').map(str::to_string).collect(),
            Some(other) => {
                return Err(format!(
                    "cloud.aws.network.ingress must be an array of CIDRs, not {other}"
                ));
            }
        };
        let ingress = entries
            .iter()
            .map(|e| e.trim())
            .filter(|e| !e.is_empty())
            .map(parse_cidr)
            .collect::<Result<_, _>>()?;
        Ok(Self { ingress })
    }
}

/// Parse one `network.ingress` CIDR, normalised. Refuses a prefix of 0
/// (`0.0.0.0/0`, `::/0`): the per-run group never admits the whole internet.
fn parse_cidr(entry: &str) -> Result<String, String> {
    let malformed = || {
        format!(
            "cloud.aws.network.ingress entry \"{entry}\" is not a CIDR such as \"203.0.113.4/32\""
        )
    };
    let (addr, prefix) = entry.split_once('/').ok_or_else(malformed)?;
    let ip: IpAddr = addr.trim().parse().map_err(|_| malformed())?;
    let prefix: u8 = prefix.trim().parse().map_err(|_| malformed())?;
    let max = if ip.is_ipv4() { 32 } else { 128 };
    if prefix > max {
        return Err(malformed());
    }
    if prefix == 0 {
        return Err(format!(
            "cloud.aws.network.ingress entry \"{entry}\" admits every address; the per-run \
             security group admits only the operator's own networks"
        ));
    }
    Ok(format!("{ip}/{prefix}"))
}

/// Refuse a contract launch whose `region` or `instance_type` is outside
/// `[cloud.aws.limits]` (AWC-AREQ5 L5: the boundary would deny it too; `ah`
/// refuses it first, before any create call, with a diagnostic naming the
/// key to change).
pub fn check_allowlists(
    limits: &AwsLimits,
    region: &str,
    instance_type: &str,
) -> Result<(), String> {
    if !limits.regions.iter().any(|r| r == region) {
        return Err(format!(
            "the region {region} is not in cloud.aws.limits.regions ({}); the launch is refused \
             before any create call (AWC-AREQ5 L5). Add it to [cloud.aws.limits] regions in the \
             host's configuration",
            limits.regions.join(", ")
        ));
    }
    if !limits.instance_types.iter().any(|t| t == instance_type) {
        return Err(format!(
            "the instance type {instance_type} is not in cloud.aws.limits.instance-types ({}); \
             the launch is refused before any create call (AWC-AREQ5 L5). Add it to \
             [cloud.aws.limits] instance-types in the host's configuration",
            limits.instance_types.join(", ")
        ));
    }
    Ok(())
}

/// Refuse a contract launch whose root volume, as configured
/// (`[cloud.aws] root-volume-size-gb`) or requested for the launch, is larger
/// than `[cloud.aws.limits] volume-gib` (AWC-AREQ5 L5, `limits.volume_gib`).
/// The permission boundary is the backstop; `ah` refuses first, before any
/// create call, naming the key. A launch that names no size keeps the
/// image's own root volume and is not checked: the size is not known before
/// the image is resolved, and the contract's images are small.
pub fn check_volume_size(
    limits: &AwsLimits,
    root_volume_size_gb: Option<u32>,
) -> Result<(), String> {
    match root_volume_size_gb {
        Some(gib) if gib > limits.volume_gib => Err(format!(
            "the root volume of {gib} GiB is larger than cloud.aws.limits.volume-gib ({} GiB); \
             the launch is refused before any create call (AWC-AREQ5 L5). Raise \
             [cloud.aws.limits] volume-gib in the host's configuration, or request a smaller \
             volume",
            limits.volume_gib
        )),
        _ => Ok(()),
    }
}

/// The dead-man's boot script for `deadline`. On every boot it writes the
/// deadline to [`DEAD_MAN_DEADLINE_FILE`] when the file belongs to another
/// instance (an image made from an earlier instance carries that one's) or
/// is missing, then starts a transient unit that powers the machine off once
/// the clock reaches the deadline the file holds. A file that is empty or
/// unreadable powers it off too: the dead-man fails closed.
pub fn dead_man_script(deadline: DateTime<Utc>) -> String {
    // The deadline's fixed form has only digits, `-`, `:`, `T` and `Z`, so it
    // needs no quoting beyond the single quotes below.
    let deadline = format_deadline(deadline);
    let poll = DEAD_MAN_POLL_SECONDS;
    format!(
        "d={DEAD_MAN_DIR}; mkdir -p \"$d\"; \
         if [ \"$(cat \"$d/instance\" 2>/dev/null)\" != \"${{INSTANCE_ID:-unknown}}\" ] || \
         [ ! -s {DEAD_MAN_DEADLINE_FILE} ]; then \
         printf '%s\\n' '{deadline}' > \"$d/deadline.new\" && mv -f \"$d/deadline.new\" {DEAD_MAN_DEADLINE_FILE}; \
         printf '%s\\n' \"${{INSTANCE_ID:-unknown}}\" > \"$d/instance\"; fi; \
         w='while :; do t=$(date -u -d \"$(cat {DEAD_MAN_DEADLINE_FILE} 2>/dev/null)\" +%s 2>/dev/null) || t=0; \
         [ \"$(date -u +%s)\" -lt \"${{t:-0}}\" ] || {{ systemctl poweroff || poweroff -f; exit 0; }}; \
         sleep {poll}; done'; \
         systemd-run --no-block --collect --unit={DEAD_MAN_UNIT} /bin/sh -c \"$w\" || \
         (nohup /bin/sh -c \"$w\" >/dev/null 2>&1 &)"
    )
}

/// The `bootcmd` entry of the dead-man (an argument vector, which cloud-init
/// runs without a shell of its own).
fn dead_man_bootcmd(deadline: DateTime<Utc>) -> Vec<String> {
    vec!["/bin/sh".into(), "-c".into(), dead_man_script(deadline)]
}

/// `user_data` with the dead-man for `deadline` added (AWC-AREQ5 L2).
///
/// - A `#cloud-config` document gains a `bootcmd` entry; its other keys are
///   kept (the session image's reader takes `write_files[0].content`), and a
///   document written as JSON stays JSON.
/// - A `#!` script or a `#cloud-boothook` becomes a MIME multi-part document
///   of a `#cloud-config` part with the `bootcmd` and the original part.
/// - Anything else is refused: a contract launch never goes out without its
///   dead-man.
///
/// The result is refused over AWS's in-band limit, like every launch
/// document, before any EC2 request.
pub fn with_dead_man(user_data: &str, deadline: DateTime<Utc>) -> Result<String, VmError> {
    let entry = dead_man_bootcmd(deadline);
    let rendered = if let Some(body) = user_data.strip_prefix("#cloud-config") {
        let body = body.strip_prefix('\n').or_else(|| body.strip_prefix("\r\n")).unwrap_or(body);
        add_bootcmd(body, entry)?
    } else if user_data.starts_with("#!") {
        multipart(user_data, "text/x-shellscript", entry)?
    } else if user_data.starts_with("#cloud-boothook") {
        multipart(user_data, "text/cloud-boothook", entry)?
    } else {
        return Err(VmError::OperationFailed(
            "a contract launch's user data must be a #cloud-config document or a #! script, so \
             the guest's dead-man can be added to it (AWC-AREQ5 L2)"
                .into(),
        ));
    };
    let limit = AWS_MAX_IN_BAND_USER_DATA_BYTES as usize;
    if rendered.len() > limit {
        return Err(VmError::OperationFailed(format!(
            "the launch's user data with its dead-man is {} bytes, over AWS's {limit}-byte \
             in-band limit",
            rendered.len()
        )));
    }
    Ok(rendered)
}

/// `body` (a cloud-config document without its marker line) with `entry`
/// appended to its `bootcmd`.
fn add_bootcmd(body: &str, entry: Vec<String>) -> Result<String, VmError> {
    let invalid = |e: String| {
        VmError::OperationFailed(format!(
            "the launch's #cloud-config is not a mapping the dead-man can be added to: {e}"
        ))
    };
    // A document written as JSON (the plain base's) stays JSON.
    if let Ok(serde_json::Value::Object(mut map)) = serde_json::from_str(body) {
        let commands = map.entry("bootcmd").or_insert_with(|| serde_json::Value::Array(Vec::new()));
        let serde_json::Value::Array(list) = commands else {
            return Err(invalid("bootcmd is not a list".into()));
        };
        list.push(serde_json::json!(entry));
        let text = serde_json::to_string_pretty(&serde_json::Value::Object(map))
            .map_err(|e| invalid(e.to_string()))?;
        return Ok(format!("#cloud-config\n{text}\n"));
    }
    let mut doc: serde_yaml::Value =
        serde_yaml::from_str(body).map_err(|e| invalid(e.to_string()))?;
    if doc.is_null() {
        doc = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    }
    let map = doc
        .as_mapping_mut()
        .ok_or_else(|| invalid("the document is not a mapping".into()))?;
    let key = serde_yaml::Value::String("bootcmd".into());
    let commands = map.entry(key).or_insert_with(|| serde_yaml::Value::Sequence(Vec::new()));
    let serde_yaml::Value::Sequence(list) = commands else {
        return Err(invalid("bootcmd is not a list".into()));
    };
    list.push(serde_yaml::Value::Sequence(
        entry.into_iter().map(serde_yaml::Value::String).collect(),
    ));
    let text = serde_yaml::to_string(&doc).map_err(|e| invalid(e.to_string()))?;
    Ok(format!("#cloud-config\n{text}"))
}

/// A MIME multi-part document: a `#cloud-config` part carrying `entry` in
/// its `bootcmd`, then `original` as a part of `content_type`.
fn multipart(original: &str, content_type: &str, entry: Vec<String>) -> Result<String, VmError> {
    let config = add_bootcmd("{}", entry)?;
    // A boundary no part contains.
    let boundary = loop {
        let candidate = format!("==ah-dead-man-{}==", uuid::Uuid::new_v4().simple());
        if !original.contains(&candidate) {
            break candidate;
        }
    };
    let part = |kind: &str, body: &str| {
        format!(
            "--{boundary}\r\nContent-Type: {kind}; charset=\"utf-8\"\r\nMIME-Version: 1.0\r\n\
             Content-Transfer-Encoding: 8bit\r\n\r\n{body}\r\n"
        )
    };
    Ok(format!(
        "Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\nMIME-Version: 1.0\r\n\r\n{}{}--{boundary}--\r\n",
        part("text/cloud-config", &config),
        part(content_type, original),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deadline() -> DateTime<Utc> {
        "2026-12-04T12:00:00Z".parse().unwrap()
    }

    #[test]
    fn ingress_parses_cidrs_and_refuses_the_whole_internet() {
        let parse = |v: serde_json::Value| AwsNetwork::from_config_table(&v);
        assert_eq!(
            parse(serde_json::Value::Null).unwrap(),
            AwsNetwork::default()
        );
        assert_eq!(
            parse(serde_json::json!({"ingress": ["203.0.113.4/32", " 2001:db8::/48 "]}))
                .unwrap()
                .ingress,
            ["203.0.113.4/32", "2001:db8::/48"]
        );
        for whole in ["0.0.0.0/0", "::/0"] {
            let err = parse(serde_json::json!({ "ingress": [whole] })).unwrap_err();
            assert!(err.contains("admits every address"), "{err}");
        }
        for bad in ["203.0.113.4", "203.0.113.4/33", "host/8"] {
            let err = parse(serde_json::json!({ "ingress": [bad] })).unwrap_err();
            assert!(err.contains("cloud.aws.network.ingress"), "{err}");
        }
        let typo = parse(serde_json::json!({"ingres": []})).unwrap_err();
        assert!(typo.contains("ingres"), "{typo}");
    }

    #[test]
    fn allowlists_refuse_a_region_or_type_outside_them_naming_the_key() {
        let limits = AwsLimits::default();
        assert!(check_allowlists(&limits, "us-east-1", "t3.small").is_ok());
        let region = check_allowlists(&limits, "eu-west-1", "t3.small").unwrap_err();
        assert!(region.contains("cloud.aws.limits.regions"), "{region}");
        let kind = check_allowlists(&limits, "us-east-1", "m5.xlarge").unwrap_err();
        assert!(kind.contains("cloud.aws.limits.instance-types"), "{kind}");
    }

    #[test]
    fn the_volume_limit_admits_its_value_and_refuses_one_gib_more_naming_the_key() {
        let limits = AwsLimits::default();
        assert!(check_volume_size(&limits, None).is_ok());
        assert!(check_volume_size(&limits, Some(limits.volume_gib)).is_ok());
        let over = check_volume_size(&limits, Some(limits.volume_gib + 1)).unwrap_err();
        assert!(over.contains("cloud.aws.limits.volume-gib"), "{over}");
        assert!(over.contains("101 GiB"), "{over}");
    }

    #[test]
    fn the_dead_man_joins_a_cloud_config_and_keeps_its_keys_and_form() {
        let yaml = "#cloud-config\nwrite_files:\n- path: /var/lib/ah/bootstrap.json\n  content: '{\"a\":1}'\n";
        let out = with_dead_man(yaml, deadline()).unwrap();
        let doc: serde_yaml::Value =
            serde_yaml::from_str(out.strip_prefix("#cloud-config\n").unwrap()).unwrap();
        assert_eq!(doc["write_files"][0]["content"].as_str(), Some("{\"a\":1}"));
        let script = doc["bootcmd"][0][2].as_str().unwrap();
        assert!(script.contains("'2026-12-04T12:00:00Z'"), "{script}");
        assert!(script.contains(DEAD_MAN_DEADLINE_FILE), "{script}");

        let json = "#cloud-config\n{\"ssh_pwauth\": false}\n";
        let out = with_dead_man(json, deadline()).unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(out.strip_prefix("#cloud-config\n").unwrap()).unwrap();
        assert_eq!(doc["ssh_pwauth"], false);
        assert_eq!(doc["bootcmd"][0][0], "/bin/sh");
    }

    #[test]
    fn a_script_becomes_a_multipart_document_and_anything_else_is_refused() {
        let out = with_dead_man("#!/bin/sh\necho job\n", deadline()).unwrap();
        assert!(out.starts_with("Content-Type: multipart/mixed;"), "{out}");
        assert!(out.contains("text/cloud-config"), "{out}");
        assert!(out.contains("text/x-shellscript"), "{out}");
        assert!(out.contains("#!/bin/sh\necho job\n"), "{out}");
        assert!(out.contains("2026-12-04T12:00:00Z"), "{out}");
        assert!(with_dead_man("plain text", deadline()).is_err());
    }
}
