// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The contract's tags and the longest deadline
//! (`specs/Cloud-VM-AWS-Account-Contract.md`, AWC-AREQ4 and AWC-AREQ5 L5).
//!
//! Every resource the AWS adapter creates carries the same five tags, set in
//! the create call itself (EC2's `TagSpecification.N`), never by a later
//! `CreateTags`:
//!
//! | key (prefix `ah:` by default) | value |
//! | ----------------------------- | ----- |
//! | `managed`                     | `true` |
//! | `run`                         | the run id the launch's session is narrowed to |
//! | `session`                     | the session the launch belongs to |
//! | `deadline`                    | the session's requested deadline (else the request time plus `limits.max_deadline`), UTC RFC 3339 to the second with `Z` |
//! | `owner`                       | the minting principal: the STS session's `AssumedRoleUser` ARN |
//!
//! The provisioner's policy requires them on create (`aws:RequestTag`) and
//! the deadline in the fixed form `????-??-??T??:??:??Z` (the contract's
//! "The deadline tag's form"), so a create without them is denied by AWS.
//!
//! IAM cannot compare a tag with the current time, so the longest deadline a
//! session may request (`limits.max_deadline`) is enforced here: a deadline
//! later than the request time plus the cap is refused before any AWS call
//! ([`check_deadline`]).
//!
//! EC2 `TagSpecification` reference:
//! <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_TagSpecification.html>.

use std::time::Duration;

use chrono::{DateTime, Utc};

/// `limits.max_deadline` when none is configured: 4 hours (the contract's
/// parameter table).
pub const DEFAULT_MAX_DEADLINE: Duration = Duration::from_secs(4 * 60 * 60);

/// The `managed` tag's key suffix.
pub const MANAGED_TAG: &str = "managed";
/// The `run` tag's key suffix.
pub const RUN_TAG: &str = "run";
/// The `session` tag's key suffix.
pub const SESSION_TAG: &str = "session";
/// The `deadline` tag's key suffix.
pub const DEADLINE_TAG: &str = "deadline";
/// The `owner` tag's key suffix.
pub const OWNER_TAG: &str = "owner";

/// `limits.regions` when none is configured: the contract's default
/// allowlist. Deliberately small; an operator widens it in the host's
/// configuration.
pub const DEFAULT_ALLOWED_REGIONS: &[&str] = &["us-east-1"];
/// `limits.instance_types` when none is configured: the contract's default
/// allowlist. Deliberately small (larger types will be wanted); an operator
/// raises it in the host's configuration.
pub const DEFAULT_ALLOWED_INSTANCE_TYPES: &[&str] = &["t3.small", "t3.medium"];

/// `limits.instances` when none is configured: 4 (the contract's parameter
/// table).
pub const DEFAULT_MAX_INSTANCES: u32 = 4;

/// `limits.vcpus` when none is configured: 8 (the contract's parameter
/// table).
pub const DEFAULT_MAX_VCPUS: u32 = 8;

/// `limits.volume_gib` when none is configured: 100 GiB (the contract's
/// parameter table). An operator raises it for compute-heavy hosts.
pub const DEFAULT_MAX_VOLUME_GIB: u32 = 100;

/// The `[cloud.aws.limits]` keys.
pub const AWS_LIMITS_CONFIG_KEYS: &[&str] = &[
    "max-deadline",
    "regions",
    "instance-types",
    "instances",
    "vcpus",
    "volume-gib",
];

/// The limits `ah` enforces itself (AWC-AREQ5 L5): `[cloud.aws.limits]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsLimits {
    /// `limits.max_deadline`: the longest deadline a session may request,
    /// counted from the request.
    pub max_deadline: Duration,
    /// `limits.regions`: the regions a contract launch may create in
    /// ([`crate::aws_launch_contract::check_allowlists`]).
    pub regions: Vec<String>,
    /// `limits.instance_types`: the instance types a contract launch may
    /// launch.
    pub instance_types: Vec<String>,
    /// `limits.instances`: the most `ah:managed` instances the account may
    /// hold at once; a launch past it is refused ([`crate::aws_limits`]).
    pub instances: u32,
    /// `limits.vcpus`: the most vCPUs those instances may hold at once; a
    /// launch past it is refused ([`crate::aws_limits`]).
    pub vcpus: u32,
    /// `limits.volume_gib`: the largest root volume, in GiB, a contract
    /// launch may configure or request; a larger one is refused before any
    /// create call ([`crate::aws_launch_contract::check_volume_size`]).
    pub volume_gib: u32,
}

impl Default for AwsLimits {
    fn default() -> Self {
        Self {
            max_deadline: DEFAULT_MAX_DEADLINE,
            regions: DEFAULT_ALLOWED_REGIONS.iter().map(|r| r.to_string()).collect(),
            instance_types: DEFAULT_ALLOWED_INSTANCE_TYPES.iter().map(|t| t.to_string()).collect(),
            instances: DEFAULT_MAX_INSTANCES,
            vcpus: DEFAULT_MAX_VCPUS,
            volume_gib: DEFAULT_MAX_VOLUME_GIB,
        }
    }
}

impl AwsLimits {
    /// Read `[cloud.aws.limits]`. `max-deadline` is a positive whole number
    /// of seconds, or a string of one with an `s`, `m` or `h` suffix
    /// (`"4h"`, `"90m"`). `regions` and `instance-types` are non-empty
    /// arrays of strings (a comma-separated string is accepted too, as `ah
    /// config set` writes one) that replace the defaults; `instances`,
    /// `vcpus` and `volume-gib` are positive whole numbers (or strings of
    /// one). An unknown
    /// key or a malformed value is an error naming it, like the rest of
    /// `[cloud.aws]`; a null table is the default.
    pub fn from_config_table(table: &serde_json::Value) -> Result<Self, String> {
        let mut limits = Self::default();
        if table.is_null() {
            return Ok(limits);
        }
        let map = table
            .as_object()
            .ok_or_else(|| format!("cloud.aws.limits must be a table, not {table}"))?;
        let norm = |key: &str| key.replace('_', "-");
        if let Some(unknown) =
            map.keys().find(|k| !AWS_LIMITS_CONFIG_KEYS.contains(&norm(k).as_str()))
        {
            return Err(format!(
                "cloud.aws.limits.{unknown} is not a known key (known: {})",
                AWS_LIMITS_CONFIG_KEYS.join(", ")
            ));
        }
        if let Some((_, value)) =
            map.iter().find(|(k, v)| norm(k) == "max-deadline" && !v.is_null())
        {
            limits.max_deadline = parse_duration(value).ok_or_else(|| {
                format!(
                    "cloud.aws.limits.max-deadline must be a positive number of seconds or a \
                     string like \"4h\", \"90m\" or \"3600s\", not {value}"
                )
            })?;
        }
        if let Some((_, value)) = map.iter().find(|(k, v)| norm(k) == "regions" && !v.is_null()) {
            limits.regions = parse_allowlist("regions", value)?;
        }
        if let Some((_, value)) =
            map.iter().find(|(k, v)| norm(k) == "instance-types" && !v.is_null())
        {
            limits.instance_types = parse_allowlist("instance-types", value)?;
        }
        for (key, slot) in [
            ("instances", &mut limits.instances),
            ("vcpus", &mut limits.vcpus),
            ("volume-gib", &mut limits.volume_gib),
        ] {
            if let Some((_, value)) = map.iter().find(|(k, v)| norm(k) == key && !v.is_null()) {
                *slot = parse_count(value).ok_or_else(|| {
                    format!("cloud.aws.limits.{key} must be a positive whole number, not {value}")
                })?;
            }
        }
        Ok(limits)
    }
}

/// A non-empty allowlist of `cloud.aws.limits.<key>`: an array of non-empty
/// strings, or one comma-separated string. An empty list would refuse every
/// launch, so it is an error naming the key rather than a silent refusal later.
fn parse_allowlist(key: &str, value: &serde_json::Value) -> Result<Vec<String>, String> {
    let entries: Vec<String> = match value {
        serde_json::Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!(
                            "cloud.aws.limits.{key} entries must be non-empty strings, not {item}"
                        )
                    })
            })
            .collect::<Result<_, _>>()?,
        serde_json::Value::String(s) => {
            s.split(',').map(|e| e.trim().to_string()).filter(|e| !e.is_empty()).collect()
        }
        other => {
            return Err(format!(
                "cloud.aws.limits.{key} must be an array of strings, not {other}"
            ));
        }
    };
    if entries.is_empty() {
        return Err(format!(
            "cloud.aws.limits.{key} must name at least one entry (an empty allowlist refuses \
             every launch)"
        ));
    }
    Ok(entries)
}

/// A positive whole number that fits a `u32`, given as a number or a string.
fn parse_count(value: &serde_json::Value) -> Option<u32> {
    let n = match value {
        serde_json::Value::Number(n) => n.as_u64()?,
        serde_json::Value::String(s) => s.trim().parse::<u64>().ok()?,
        _ => return None,
    };
    u32::try_from(n).ok().filter(|n| *n > 0)
}

/// A positive duration: whole seconds, or `<n>s`, `<n>m`, `<n>h` (the form
/// of `max-deadline`; `ah cloud aws audit|reap --grace` reads the same).
pub fn parse_duration(value: &serde_json::Value) -> Option<Duration> {
    let seconds = match value {
        serde_json::Value::Number(n) => n.as_u64()?,
        serde_json::Value::String(s) => {
            let s = s.trim();
            let (digits, unit) = match s.char_indices().last()? {
                (i, 's') => (&s[..i], 1),
                (i, 'm') => (&s[..i], 60),
                (i, 'h') => (&s[..i], 60 * 60),
                _ => (s, 1),
            };
            digits.trim().parse::<u64>().ok()?.checked_mul(unit)?
        }
        _ => return None,
    };
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

/// The `deadline` tag's value: UTC RFC 3339 to the second with `Z`
/// (`2026-11-25T12:00:00Z`), the form the provisioner's policy requires.
/// Sub-second parts are dropped, which only moves the deadline earlier.
pub fn format_deadline(deadline: DateTime<Utc>) -> String {
    deadline.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Refuse `deadline` when it is later than `requested_at` plus `max_deadline`
/// (AWC-AREQ5 L5 as amended: "The longest deadline a session may request is
/// enforced by `ah`, which refuses a longer one before it calls AWS"). A
/// deadline exactly at the cap is accepted. The error names the cap, the
/// latest deadline it allows and the one requested.
pub fn check_deadline(
    deadline: DateTime<Utc>,
    requested_at: DateTime<Utc>,
    max_deadline: Duration,
) -> Result<(), String> {
    let cap = chrono::Duration::from_std(max_deadline)
        .map_err(|_| format!("limits.max_deadline {max_deadline:?} is out of range"))?;
    let latest = requested_at
        .checked_add_signed(cap)
        .ok_or_else(|| format!("limits.max_deadline {max_deadline:?} is out of range"))?;
    if deadline > latest {
        return Err(format!(
            "the requested deadline {} is later than limits.max_deadline allows: at most {} \
             ({}s after the request at {}); the launch is refused before any AWS call \
             (AWC-AREQ5 L5)",
            deadline.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            latest.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            max_deadline.as_secs(),
            requested_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        ));
    }
    Ok(())
}

/// The contract's tags of one launch, as `(key, value)` pairs in a fixed
/// order: `managed`, `run`, `session`, then `deadline` and `owner` when
/// known.
///
/// The adapter always passes a `deadline` (the requested one, else the
/// request time plus `limits.max_deadline`). `owner` is `None` when no STS
/// session was minted (a `profile` or `ambient` source without
/// `credential.role-arn`); the tag is then left out, and a conformant
/// account's policy denies the create.
pub fn contract_tags(
    prefix: &str,
    run_id: &str,
    session_id: &str,
    deadline: Option<DateTime<Utc>>,
    owner: Option<&str>,
) -> Vec<(String, String)> {
    let key = |suffix: &str| format!("{prefix}{suffix}");
    let mut tags = vec![
        (key(MANAGED_TAG), "true".to_string()),
        (key(RUN_TAG), run_id.to_string()),
        (key(SESSION_TAG), session_id.to_string()),
    ];
    if let Some(deadline) = deadline {
        tags.push((key(DEADLINE_TAG), format_deadline(deadline)));
    }
    if let Some(owner) = owner {
        tags.push((key(OWNER_TAG), owner.to_string()));
    }
    tags
}

/// Append `TagSpecification.{index}` for `resource_type` carrying `tags`, in
/// the EC2 Query API's form-field spelling.
pub fn push_tag_specification(
    params: &mut Vec<(String, String)>,
    index: usize,
    resource_type: &str,
    tags: &[(String, String)],
) {
    params.push((
        format!("TagSpecification.{index}.ResourceType"),
        resource_type.to_string(),
    ));
    for (i, (k, v)) in tags.iter().enumerate() {
        let n = i + 1;
        params.push((format!("TagSpecification.{index}.Tag.{n}.Key"), k.clone()));
        params.push((format!("TagSpecification.{index}.Tag.{n}.Value"), v.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_deadline_tag_has_the_policys_fixed_form() {
        let at: DateTime<Utc> = "2026-11-25T12:00:00.987Z".parse().unwrap();
        assert_eq!(format_deadline(at), "2026-11-25T12:00:00Z");
    }

    #[test]
    fn limits_parse_seconds_and_suffixed_strings_and_refuse_the_rest() {
        let parse = |v: serde_json::Value| AwsLimits::from_config_table(&v);
        assert_eq!(
            parse(serde_json::Value::Null).unwrap(),
            AwsLimits::default()
        );
        assert_eq!(
            parse(serde_json::json!({"max-deadline": 3600})).unwrap().max_deadline,
            Duration::from_secs(3600)
        );
        assert_eq!(
            parse(serde_json::json!({"max_deadline": "2h"})).unwrap().max_deadline,
            Duration::from_secs(7200)
        );
        assert_eq!(
            parse(serde_json::json!({"max-deadline": "90m"})).unwrap().max_deadline,
            Duration::from_secs(5400)
        );
        assert!(parse(serde_json::json!({"max-deadline": 0})).is_err());
        assert!(parse(serde_json::json!({"max-deadline": "4d"})).is_err());
        assert!(parse(serde_json::json!({"max-deadline": -5})).is_err());
        let typo = parse(serde_json::json!({"max-dedline": 60})).unwrap_err();
        assert!(typo.contains("max-dedline"), "{typo}");
    }

    #[test]
    fn allowlists_default_to_the_contracts_and_replace_it_when_configured() {
        let parse = |v: serde_json::Value| AwsLimits::from_config_table(&v);
        let default = AwsLimits::default();
        assert_eq!(default.regions, ["us-east-1"]);
        assert_eq!(default.instance_types, ["t3.small", "t3.medium"]);
        let wide = parse(serde_json::json!({
            "regions": ["eu-central-1", "us-east-1"],
            "instance_types": "t3.small, m5.xlarge",
        }))
        .unwrap();
        assert_eq!(wide.regions, ["eu-central-1", "us-east-1"]);
        assert_eq!(wide.instance_types, ["t3.small", "m5.xlarge"]);
        let empty = parse(serde_json::json!({"instance-types": []})).unwrap_err();
        assert!(empty.contains("cloud.aws.limits.instance-types"), "{empty}");
        let wrong = parse(serde_json::json!({"regions": [1]})).unwrap_err();
        assert!(wrong.contains("cloud.aws.limits.regions"), "{wrong}");
    }

    #[test]
    fn the_count_limits_default_to_the_contracts_values_and_parse_positive_counts() {
        let parse = |v: serde_json::Value| AwsLimits::from_config_table(&v);
        let default = AwsLimits::default();
        assert_eq!(
            (default.instances, default.vcpus, default.volume_gib),
            (4, 8, 100)
        );
        let set =
            parse(serde_json::json!({"instances": 2, "vcpus": "16", "volume_gib": 500})).unwrap();
        assert_eq!((set.instances, set.vcpus, set.volume_gib), (2, 16, 500));
        assert_eq!(set.max_deadline, DEFAULT_MAX_DEADLINE);
        for bad in [
            serde_json::json!({"instances": 0}),
            serde_json::json!({"vcpus": -1}),
            serde_json::json!({"vcpus": 2.5}),
            serde_json::json!({"instances": "four"}),
            serde_json::json!({"vcpus": 5_000_000_000_u64}),
            serde_json::json!({"volume-gib": 0}),
            serde_json::json!({"volume-gib": "100GiB"}),
        ] {
            let err = parse(bad.clone()).unwrap_err();
            let key = bad.as_object().unwrap().keys().next().unwrap().clone();
            assert!(err.contains(&format!("cloud.aws.limits.{key}")), "{err}");
        }
    }

    #[test]
    fn the_cap_admits_exactly_the_cap_and_refuses_a_second_more() {
        let now: DateTime<Utc> = "2026-12-03T10:00:00Z".parse().unwrap();
        let cap = Duration::from_secs(4 * 3600);
        let at_cap = now + chrono::Duration::hours(4);
        assert!(check_deadline(at_cap, now, cap).is_ok());
        let over = at_cap + chrono::Duration::seconds(1);
        let err = check_deadline(over, now, cap).unwrap_err();
        assert!(err.contains("limits.max_deadline"), "{err}");
        assert!(err.contains("2026-12-03T14:00:00Z"), "{err}");
    }
}
