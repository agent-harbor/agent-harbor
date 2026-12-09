// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The instance and vCPU limits (`specs/Cloud-VM-AWS-Account-Contract.md`,
//! AWC-AREQ5 L5 as amended, and its "Tags and the deadline").
//!
//! AWS does not lower a service quota below its default and IAM cannot count
//! instances, so `ah` enforces `limits.instances` and `limits.vcpus` itself:
//! before the create call of a launch, it counts the account's `ah:managed`
//! instances **from the account** (EC2's `DescribeInstances` filtered by the
//! `managed` tag and by state, every page), whatever run or host launched
//! them, adds up their vCPUs (`DescribeInstanceTypes`'s `defaultVCpus` of
//! each instance type present, and of the requested type), and refuses the
//! launch when one more instance would pass `limits.instances` or the
//! requested type's vCPUs would take the total past `limits.vcpus`
//! ([`admit_launch`]). A launch that reaches a limit exactly is admitted.
//!
//! **Which instances count:** `pending`, `running` and `stopping`, the states
//! in which an instance holds (or is about to hold) its vCPUs. `stopped`,
//! `shutting-down` and `terminated` instances do not count: the milestone's
//! verification names stopped and terminated ones as not counting, and EC2's
//! own vCPU quota counts running instances only.
//!
//! **Fail closed:** when the count cannot be taken (a describe fails, or the
//! vCPUs of a counted or requested type are not reported), the launch is
//! refused rather than admitted blind.
//!
//! [`limit_usage`] returns the limits with the current counts, for the doctor
//! (AWP3).
//!
//! The count is taken in the adapter's region, the one the launch goes to.
//! Two launches racing past the same count can both be admitted: nothing in
//! EC2 serialises them, and the account's alarms (L5) are the backstop.
//!
//! References:
//! <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeInstances.html>,
//! <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeInstanceTypes.html>,
//! <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/Query-Requests.html#query-filtering>.

use std::collections::{BTreeMap, BTreeSet};

use ah_vm::VmError;

use crate::aws::parse_instances;
use crate::aws_tags::{AwsLimits, MANAGED_TAG};

/// The instance states that count against the limits.
pub const COUNTED_STATES: &[&str] = &["pending", "running", "stopping"];

/// `MaxResults` of each `DescribeInstances` page (EC2 allows 5 to 1000).
const INSTANCES_PAGE: u32 = 1000;

/// The most instance types one `DescribeInstanceTypes` request may name.
const TYPES_PER_REQUEST: usize = 100;

/// Safety net against an endpoint whose `nextToken` never ends.
const MAX_PAGES: usize = 1000;

/// An EC2 Query-API call: the action and its parameters, answering the raw
/// response body. The adapter passes its signed `call_owned`.
pub type Ec2Call<'a> = dyn Fn(&str, Vec<(String, String)>) -> Result<String, VmError> + 'a;

/// One `ah:managed` instance the count includes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedInstance {
    /// `instanceId`.
    pub instance_id: String,
    /// `instanceType`.
    pub instance_type: String,
    /// `instanceState/name`.
    pub state: String,
    /// The type's `defaultVCpus`.
    pub vcpus: u32,
    /// Its `run` tag, when it has one (any run counts).
    pub run: Option<String>,
}

/// The limits and the account's current `ah:managed` usage against them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsLimitUsage {
    /// `limits.instances`.
    pub max_instances: u32,
    /// `limits.vcpus`.
    pub max_vcpus: u32,
    /// The instances counted, in the order EC2 listed them.
    pub instances: Vec<ManagedInstance>,
}

impl AwsLimitUsage {
    /// How many instances count.
    pub fn instance_count(&self) -> u64 {
        self.instances.len() as u64
    }

    /// Their vCPUs, summed.
    pub fn vcpu_count(&self) -> u64 {
        self.instances.iter().map(|i| u64::from(i.vcpus)).sum()
    }
}

/// The `DescribeInstances` filters of the count: `tag:<prefix>managed=true`
/// and the [`COUNTED_STATES`].
pub fn managed_instance_filters(tag_prefix: &str) -> Vec<(String, String)> {
    let mut params = vec![
        (
            "Filter.1.Name".to_string(),
            format!("tag:{tag_prefix}{MANAGED_TAG}"),
        ),
        ("Filter.1.Value.1".to_string(), "true".to_string()),
        (
            "Filter.2.Name".to_string(),
            "instance-state-name".to_string(),
        ),
    ];
    for (i, state) in COUNTED_STATES.iter().enumerate() {
        params.push((format!("Filter.2.Value.{}", i + 1), (*state).to_string()));
    }
    params
}

/// The limits and the account's current usage (for the doctor, AWP3).
pub fn limit_usage(
    call: &Ec2Call<'_>,
    limits: &AwsLimits,
    tag_prefix: &str,
) -> Result<AwsLimitUsage, VmError> {
    Ok(usage_with(call, limits, tag_prefix, None)?.0)
}

/// Refuse a launch of one `instance_type` that would take the account's
/// `ah:managed` instances past `limits.instances` or their vCPUs past
/// `limits.vcpus`; admit it otherwise. Called before the launch's create
/// call; on a refusal no create call is made. Returns the usage it counted.
pub fn admit_launch(
    call: &Ec2Call<'_>,
    limits: &AwsLimits,
    tag_prefix: &str,
    instance_type: &str,
) -> Result<AwsLimitUsage, VmError> {
    let (usage, requested_vcpus) = usage_with(call, limits, tag_prefix, Some(instance_type))?;
    let requested_vcpus = requested_vcpus.ok_or_else(|| {
        refusal(format!(
            "DescribeInstanceTypes reported no vCPUs for the requested type {instance_type}"
        ))
    })?;
    check_admission(&usage, instance_type, requested_vcpus).map_err(VmError::OperationFailed)?;
    Ok(usage)
}

/// The decision of [`admit_launch`] over a usage already counted: one more
/// instance must stay within `limits.instances`, and `requested_vcpus` more
/// within `limits.vcpus`. The error names the limit, the current count and
/// the request.
pub fn check_admission(
    usage: &AwsLimitUsage,
    instance_type: &str,
    requested_vcpus: u32,
) -> Result<(), String> {
    let instances = usage.instance_count();
    if instances + 1 > u64::from(usage.max_instances) {
        return Err(format!(
            "launching one more instance ({instance_type}) would take the account's ah:managed \
             instances to {}, past limits.instances = {}: {instances} already count ({}); the \
             launch is refused before any create call (AWC-AREQ5 L5)",
            instances + 1,
            usage.max_instances,
            describe(usage),
        ));
    }
    let vcpus = usage.vcpu_count();
    let after = vcpus + u64::from(requested_vcpus);
    if after > u64::from(usage.max_vcpus) {
        return Err(format!(
            "launching one {instance_type} ({requested_vcpus} vCPUs) would take the account's \
             ah:managed vCPUs to {after}, past limits.vcpus = {}: {vcpus} vCPUs already count \
             ({}); the launch is refused before any create call (AWC-AREQ5 L5)",
            usage.max_vcpus,
            describe(usage),
        ));
    }
    Ok(())
}

/// The counted instances, for a diagnostic: `id type state vCPUs`.
fn describe(usage: &AwsLimitUsage) -> String {
    if usage.instances.is_empty() {
        return "none".to_string();
    }
    usage
        .instances
        .iter()
        .map(|i| {
            format!(
                "{} {} {} {} vCPUs",
                i.instance_id, i.instance_type, i.state, i.vcpus
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn refusal(reason: String) -> VmError {
    VmError::OperationFailed(format!(
        "the instance and vCPU limits could not be checked, so the launch is refused before any \
         create call (AWC-AREQ5 L5): {reason}"
    ))
}

/// The usage, plus the vCPUs of `extra_type` when one is given (fetched in
/// the same `DescribeInstanceTypes` request as the counted types').
fn usage_with(
    call: &Ec2Call<'_>,
    limits: &AwsLimits,
    tag_prefix: &str,
    extra_type: Option<&str>,
) -> Result<(AwsLimitUsage, Option<u32>), VmError> {
    let described = describe_managed(call, tag_prefix)?;
    let mut types: BTreeSet<String> = BTreeSet::new();
    let mut counted = Vec::new();
    for instance in described {
        // The filter already selected these; a response that disregards it
        // must not let an unmanaged or stopped instance count.
        let managed = instance.tags.get(&format!("{tag_prefix}{MANAGED_TAG}"));
        if managed.map(String::as_str) != Some("true")
            || !COUNTED_STATES.contains(&instance.state.as_str())
        {
            continue;
        }
        let instance_type = instance.instance_type.clone().ok_or_else(|| {
            refusal(format!(
                "DescribeInstances reported no instance type for {}",
                instance.instance_id
            ))
        })?;
        types.insert(instance_type.clone());
        counted.push((instance, instance_type));
    }
    if let Some(extra) = extra_type {
        types.insert(extra.to_string());
    }
    let vcpus = instance_type_vcpus(call, &types)?;
    let mut instances = Vec::with_capacity(counted.len());
    for (instance, instance_type) in counted {
        let cpus = *vcpus.get(&instance_type).ok_or_else(|| {
            refusal(format!(
                "DescribeInstanceTypes reported no vCPUs for {instance_type} (instance {})",
                instance.instance_id
            ))
        })?;
        instances.push(ManagedInstance {
            run: instance.tags.get(&format!("{tag_prefix}run")).cloned(),
            instance_id: instance.instance_id,
            instance_type,
            state: instance.state,
            vcpus: cpus,
        });
    }
    let usage = AwsLimitUsage {
        max_instances: limits.instances,
        max_vcpus: limits.vcpus,
        instances,
    };
    Ok((usage, extra_type.and_then(|t| vcpus.get(t).copied())))
}

/// Every instance `DescribeInstances` lists for the count's filters, across
/// all pages.
fn describe_managed(
    call: &Ec2Call<'_>,
    tag_prefix: &str,
) -> Result<Vec<crate::aws::Ec2Instance>, VmError> {
    let mut out = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut params = managed_instance_filters(tag_prefix);
        params.push(("MaxResults".to_string(), INSTANCES_PAGE.to_string()));
        if let Some(token) = &token {
            params.push(("NextToken".to_string(), token.clone()));
        }
        let body = call("DescribeInstances", params)
            .map_err(|e| refusal(format!("DescribeInstances failed: {e}")))?;
        out.extend(parse_instances(&body).map_err(refusal)?);
        token = next_token(&body).map_err(refusal)?;
        if token.is_none() {
            return Ok(out);
        }
    }
    Err(refusal(format!(
        "DescribeInstances returned more than {MAX_PAGES} pages"
    )))
}

/// `defaultVCpus` of each of `types`, from `DescribeInstanceTypes`.
fn instance_type_vcpus(
    call: &Ec2Call<'_>,
    types: &BTreeSet<String>,
) -> Result<BTreeMap<String, u32>, VmError> {
    let mut out = BTreeMap::new();
    let all: Vec<&String> = types.iter().collect();
    for chunk in all.chunks(TYPES_PER_REQUEST) {
        let mut token: Option<String> = None;
        let mut pages = 0;
        loop {
            let mut params: Vec<(String, String)> = chunk
                .iter()
                .enumerate()
                .map(|(i, t)| (format!("InstanceType.{}", i + 1), (*t).clone()))
                .collect();
            if let Some(token) = &token {
                params.push(("NextToken".to_string(), token.clone()));
            }
            let body = call("DescribeInstanceTypes", params)
                .map_err(|e| refusal(format!("DescribeInstanceTypes failed: {e}")))?;
            out.extend(parse_instance_type_vcpus(&body).map_err(refusal)?);
            token = next_token(&body).map_err(refusal)?;
            pages += 1;
            if token.is_none() {
                break;
            }
            if pages >= MAX_PAGES {
                return Err(refusal(format!(
                    "DescribeInstanceTypes returned more than {MAX_PAGES} pages"
                )));
            }
        }
    }
    Ok(out)
}

/// The response's top-level `nextToken`, when it names a further page.
fn next_token(body: &str) -> Result<Option<String>, String> {
    let doc = roxmltree::Document::parse(body.trim())
        .map_err(|e| format!("EC2 response is not XML: {e}"))?;
    Ok(doc
        .root_element()
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "nextToken")
        .and_then(|c| c.text())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty()))
}

/// `instanceType` to `vCpuInfo/defaultVCpus` of a `DescribeInstanceTypes`
/// response (`instanceTypeSet/item`).
pub fn parse_instance_type_vcpus(body: &str) -> Result<BTreeMap<String, u32>, String> {
    let doc = roxmltree::Document::parse(body.trim())
        .map_err(|e| format!("DescribeInstanceTypes response is not XML: {e}"))?;
    fn element<'a, 'input>(
        node: roxmltree::Node<'a, 'input>,
        name: &str,
    ) -> Option<roxmltree::Node<'a, 'input>> {
        node.children().find(|c| c.is_element() && c.tag_name().name() == name)
    }
    let mut out = BTreeMap::new();
    for set in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "instanceTypeSet")
    {
        for item in set.children().filter(|c| c.is_element() && c.tag_name().name() == "item") {
            let Some(name) = element(item, "instanceType").and_then(|n| n.text()) else {
                continue;
            };
            let vcpus = element(item, "vCpuInfo")
                .and_then(|info| element(info, "defaultVCpus"))
                .and_then(|n| n.text())
                .and_then(|t| t.trim().parse::<u32>().ok())
                .ok_or_else(|| format!("instance type {name} has no defaultVCpus"))?;
            out.insert(name.trim().to_string(), vcpus);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(max_instances: u32, max_vcpus: u32, vcpus: &[u32]) -> AwsLimitUsage {
        AwsLimitUsage {
            max_instances,
            max_vcpus,
            instances: vcpus
                .iter()
                .enumerate()
                .map(|(i, v)| ManagedInstance {
                    instance_id: format!("i-{i}"),
                    instance_type: "t".into(),
                    state: "running".into(),
                    vcpus: *v,
                    run: None,
                })
                .collect(),
        }
    }

    #[test]
    fn admission_admits_exactly_the_limit_and_refuses_one_past_it() {
        assert!(check_admission(&usage(3, 100, &[2, 2]), "t3.micro", 2).is_ok());
        let err = check_admission(&usage(3, 100, &[2, 2, 2]), "t3.micro", 2).unwrap_err();
        assert!(err.contains("limits.instances = 3"), "{err}");
        assert!(check_admission(&usage(9, 8, &[2, 2]), "m5.xlarge", 4).is_ok());
        let err = check_admission(&usage(9, 8, &[2, 2]), "m5.2xlarge", 8).unwrap_err();
        assert!(err.contains("limits.vcpus = 8"), "{err}");
        assert!(err.contains("to 12"), "{err}");
    }

    #[test]
    fn instance_types_and_pages_parse() {
        let body = "<DescribeInstanceTypesResponse><instanceTypeSet><item>\
                    <instanceType>m5.large</instanceType><vCpuInfo><defaultVCpus>2</defaultVCpus>\
                    <defaultCores>1</defaultCores></vCpuInfo></item></instanceTypeSet>\
                    <nextToken>page-2</nextToken></DescribeInstanceTypesResponse>";
        assert_eq!(
            parse_instance_type_vcpus(body).unwrap(),
            BTreeMap::from([("m5.large".to_string(), 2)])
        );
        assert_eq!(next_token(body).unwrap().as_deref(), Some("page-2"));
        let last = "<DescribeInstancesResponse><reservationSet/><nextToken/>\
                    </DescribeInstancesResponse>";
        assert_eq!(next_token(last).unwrap(), None);
        let broken = "<DescribeInstanceTypesResponse><instanceTypeSet><item>\
                      <instanceType>x</instanceType></item></instanceTypeSet>\
                      </DescribeInstanceTypesResponse>";
        assert!(parse_instance_type_vcpus(broken).is_err());
    }
}
