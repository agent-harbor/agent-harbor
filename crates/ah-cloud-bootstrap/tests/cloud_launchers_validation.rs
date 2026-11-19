// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M3 verification of `milestones/2026-10-22-One-Click-Cloud-Launchers.milestones.org`:
//! the AWS CloudFormation, AWS Terraform, GCP Deployment Manager and GCP
//! Terraform launcher templates under `packaging/cloud-launchers/` parse with
//! real YAML and HCL parsers, enforce the security properties the spec
//! requires (IMDSv2, Shielded VM, a retained data volume, the firewall ports),
//! and embed first-boot UserData that is the same document this crate renders.
//!
//! No mocks: the files are read from the repository and the renderer is the
//! production one. What cannot be checked offline is not faked. The only
//! interpretation done here is a minimal evaluator of the few CloudFormation
//! intrinsics (`Ref`, `Fn::Sub`, `Fn::If`, `Fn::Base64`, ...) and of
//! `${name}` substitution in the Terraform and Deployment Manager documents,
//! needed to see the UserData a cloud would hand the instance; it is limited
//! to the constructs the templates use and fails loudly on any other. Whether
//! a cloud accepts a template (`terraform validate` needs provider plugins,
//! `cfn-lint` is not part of the dev shell) is NOT established by this file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ah_cloud_bootstrap::launcher::{
    CpuArch, DATA_VOLUME_LABEL, GCP_IMAGE_PROJECT, HUB_LAUNCHER_ENV_PATH, HUB_TLS_ENV_PATH,
    LauncherParams, TlsModeParam, default_data_volume_device, launcher_image, parse_env_file,
    render_launcher_cloud_config, render_launcher_user_data,
};
use ah_cloud_bootstrap::{
    BootstrapPayload, GUEST_BOOTSTRAP_JSON_PATH, Platform, RenderedBootstrap, UserDataKind,
    base64_decode, spec_for,
};
use serde_yaml::Value;

const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEKEY operator@example";
const CIDR: &str = "203.0.113.0/24";
const PUBLIC_IP: &str = "198.51.100.7";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/cloud-launchers")
}

fn read(rel: &str) -> String {
    let p = root().join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

fn yaml(rel: &str) -> Value {
    serde_yaml::from_str(&read(rel)).unwrap_or_else(|e| panic!("{rel} is not valid YAML: {e}"))
}

fn at<'a>(v: &'a Value, path: &str) -> &'a Value {
    let mut cur = v;
    for part in path.split('.') {
        cur = match part.parse::<usize>() {
            Ok(i) => cur.get(i),
            Err(_) => cur.get(part),
        }
        .unwrap_or_else(|| panic!("missing {path} (at {part})"));
    }
    cur
}

fn str_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => panic!("not a scalar: {other:?}"),
    }
}

/// `(protocol, port)` pairs a rule list opens, with the source.
type Rule = (String, u16, String);

// ---------------------------------------------------------------------------
// Cloud-config comparison: a template's UserData against the crate's render
// ---------------------------------------------------------------------------

/// Assert that `template_text` (the cloud-config a template produces for some
/// inputs) is the same document as the crate renders for `params`: the same
/// files with the same modes, the same bootstrap payload, the same environment
/// variables, the same file system for the data volume.
fn assert_same_cloud_config(platform: Platform, template_text: &str, params: &LauncherParams) {
    let rendered = render_launcher_cloud_config(platform, params).expect("crate renders");
    let (t, r) = (parse_cc(template_text), parse_cc(&rendered));
    assert_eq!(
        t.files.keys().collect::<Vec<_>>(),
        r.files.keys().collect::<Vec<_>>(),
        "same files written"
    );
    for (path, (perm, owner, content)) in &t.files {
        let (rperm, rowner, rcontent) = &r.files[path];
        assert_eq!((perm, owner), (rperm, rowner), "mode/owner of {path}");
        if path == GUEST_BOOTSTRAP_JSON_PATH {
            let tp: BootstrapPayload = serde_json::from_str(content).expect("template payload");
            let rp: BootstrapPayload = serde_json::from_str(rcontent).expect("crate payload");
            assert_eq!(tp, rp, "bootstrap payload");
        } else {
            assert_eq!(
                parse_env_file(content),
                parse_env_file(rcontent),
                "environment of {path}"
            );
        }
    }
    assert_eq!(t.fs_setup, r.fs_setup, "data volume file system");
    assert!(t.files.contains_key(HUB_TLS_ENV_PATH) && t.files.contains_key(HUB_LAUNCHER_ENV_PATH));
}

struct CloudConfig {
    /// path -> (permissions, owner, content)
    files: BTreeMap<String, (String, String, String)>,
    fs_setup: Value,
}

fn parse_cc(text: &str) -> CloudConfig {
    let body = text
        .strip_prefix("#cloud-config\n")
        .expect("cloud-config marker on the first line");
    let doc: Value = serde_yaml::from_str(body).expect("UserData is valid YAML");
    let files = doc["write_files"]
        .as_sequence()
        .expect("write_files")
        .iter()
        .map(|f| {
            (
                str_of(&f["path"]),
                (
                    str_of(&f["permissions"]),
                    str_of(&f["owner"]),
                    str_of(&f["content"]),
                ),
            )
        })
        .collect();
    CloudConfig {
        files,
        fs_setup: doc["fs_setup"].clone(),
    }
}

fn params(
    vm_id: &str,
    mode: TlsModeParam,
    domain: &str,
    email: &str,
    sans: &[&str],
) -> LauncherParams {
    let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
    let mut p = LauncherParams::new(vm_id, KEY);
    p.tls_mode = mode;
    p.public_domain = some(domain);
    p.acme_email = some(email);
    p.tls_sans = sans.iter().map(|s| s.to_string()).collect();
    p.ssh_from_cidrs = vec![CIDR.to_string()];
    p
}

/// The two scenarios every parameterised template is rendered for.
fn scenarios() -> Vec<LauncherParams> {
    vec![
        params("ah-hub-1", TlsModeParam::Auto, "", "", &[PUBLIC_IP]),
        params(
            "ah-hub-1",
            TlsModeParam::Acme,
            "ah.example.com",
            "ops@example.com",
            &[PUBLIC_IP, "hub.tailnet.example"],
        ),
    ]
}

// ---------------------------------------------------------------------------
// CloudFormation: a minimal evaluator of the intrinsics the template uses
// ---------------------------------------------------------------------------

struct Cfn<'a> {
    template: &'a Value,
    env: BTreeMap<String, String>,
}

impl Cfn<'_> {
    fn sub(&self, s: &str, vars: &BTreeMap<String, Value>) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(i) = rest.find("${") {
            out.push_str(&rest[..i]);
            let end = rest[i..].find('}').expect("unterminated ${") + i;
            let name = &rest[i + 2..end];
            out.push_str(&match vars.get(name) {
                Some(v) => str_of(v),
                None => self
                    .env
                    .get(name)
                    .unwrap_or_else(|| panic!("Fn::Sub names unknown {name}"))
                    .clone(),
            });
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        out
    }

    fn cond(&self, name: &str) -> bool {
        match self.ev(at(self.template, &format!("Conditions.{name}"))) {
            Value::Bool(b) => b,
            other => panic!("condition {name} is {other:?}"),
        }
    }

    fn ev(&self, v: &Value) -> Value {
        match v {
            Value::Mapping(m) if m.len() == 1 => {
                let (k, arg) = m.iter().next().unwrap();
                match k.as_str().unwrap() {
                    "Ref" => Value::String(
                        self.env
                            .get(arg.as_str().unwrap())
                            .unwrap_or_else(|| panic!("Ref {arg:?} unknown"))
                            .clone(),
                    ),
                    "Fn::Sub" => match arg {
                        Value::String(s) => Value::String(self.sub(s, &BTreeMap::new())),
                        Value::Sequence(a) => {
                            let vars = a[1]
                                .as_mapping()
                                .unwrap()
                                .iter()
                                .map(|(k, v)| (k.as_str().unwrap().to_string(), self.ev(v)))
                                .collect();
                            Value::String(self.sub(a[0].as_str().unwrap(), &vars))
                        }
                        other => panic!("Fn::Sub {other:?}"),
                    },
                    "Fn::Base64" => {
                        let text = str_of(&self.ev(arg));
                        Value::String(ah_cloud_bootstrap::base64_encode(text.as_bytes()))
                    }
                    "Fn::If" => {
                        let a = arg.as_sequence().unwrap();
                        self.ev(&a[if self.cond(a[0].as_str().unwrap()) {
                            1
                        } else {
                            2
                        }])
                    }
                    "Fn::Equals" => {
                        let a = arg.as_sequence().unwrap();
                        Value::Bool(str_of(&self.ev(&a[0])) == str_of(&self.ev(&a[1])))
                    }
                    "Fn::Not" => {
                        Value::Bool(!self.ev(&arg.as_sequence().unwrap()[0]).as_bool().unwrap())
                    }
                    "Fn::Or" => Value::Bool(
                        arg.as_sequence().unwrap().iter().any(|c| self.ev(c).as_bool().unwrap()),
                    ),
                    "Fn::GetAtt" | "Condition" => v.clone(),
                    _ => Value::Mapping(m.iter().map(|(k, x)| (k.clone(), self.ev(x))).collect()),
                }
            }
            Value::Mapping(m) => {
                Value::Mapping(m.iter().map(|(k, x)| (k.clone(), self.ev(x))).collect())
            }
            Value::Sequence(s) => Value::Sequence(s.iter().map(|x| self.ev(x)).collect()),
            other => other.clone(),
        }
    }
}

/// Every `Ref`, `Fn::GetAtt` and `${Name}` of the template names a parameter,
/// a resource or a pseudo parameter (a typo is a template CloudFormation
/// rejects at create time).
fn assert_no_dangling_refs(t: &Value) {
    fn walk(v: &Value, known: &BTreeSet<String>, local: &BTreeSet<String>) {
        match v {
            Value::Mapping(m) => {
                for (k, x) in m {
                    let k = k.as_str().unwrap_or("");
                    match (k, x) {
                        ("Ref", Value::String(n)) => {
                            assert!(known.contains(n) || n.starts_with("AWS::"), "Ref {n}")
                        }
                        ("Fn::GetAtt", Value::Sequence(a)) => {
                            let n = a[0].as_str().unwrap();
                            assert!(known.contains(n), "GetAtt {n}")
                        }
                        ("Fn::Sub", Value::Sequence(a)) => {
                            let vars: BTreeSet<String> = a[1]
                                .as_mapping()
                                .unwrap()
                                .keys()
                                .map(|k| k.as_str().unwrap().to_string())
                                .collect();
                            check_sub(a[0].as_str().unwrap(), known, &vars);
                            walk(&a[1], known, &vars);
                            continue;
                        }
                        ("Fn::Sub", Value::String(s)) => check_sub(s, known, local),
                        _ => {}
                    }
                    walk(x, known, local);
                }
            }
            Value::Sequence(s) => s.iter().for_each(|x| walk(x, known, local)),
            _ => {}
        }
    }
    fn check_sub(s: &str, known: &BTreeSet<String>, local: &BTreeSet<String>) {
        let mut rest = s;
        while let Some(i) = rest.find("${") {
            let end = rest[i..].find('}').unwrap() + i;
            let n = &rest[i + 2..end];
            let base = n.split('.').next().unwrap();
            assert!(
                known.contains(base) || local.contains(base) || n.starts_with("AWS::"),
                "Sub names unknown {n}"
            );
            rest = &rest[end + 1..];
        }
    }
    let mut known = BTreeSet::new();
    for sect in ["Parameters", "Resources"] {
        for k in t[sect].as_mapping().unwrap().keys() {
            known.insert(k.as_str().unwrap().to_string());
        }
    }
    walk(t, &known, &BTreeSet::new());
}

fn cfn_env(p: &LauncherParams, vm_id: &str) -> BTreeMap<String, String> {
    let g = |o: &Option<String>| o.clone().unwrap_or_default();
    let mut e = BTreeMap::new();
    e.insert("AWS::StackName".into(), vm_id.into());
    e.insert("SshPublicKey".into(), KEY.into());
    e.insert("SshCidr".into(), CIDR.into());
    e.insert("TlsMode".into(), p.tls_mode.as_str().into());
    e.insert("PublicDomain".into(), g(&p.public_domain));
    e.insert("AcmeEmail".into(), g(&p.acme_email));
    e.insert(
        "CustomCertificateFile".into(),
        g(&p.custom_certificate_file),
    );
    e.insert("CustomKeyFile".into(), g(&p.custom_key_file));
    // The first SAN is the Elastic IP; the second, if any, TlsExtraSans.
    e.insert("ElasticIp".into(), p.tls_sans[0].clone());
    e.insert(
        "TlsExtraSans".into(),
        p.tls_sans.get(1).cloned().unwrap_or_default(),
    );
    e
}

fn cfn_sg_rules(t: &Value) -> Vec<Rule> {
    at(t, "Resources.SecurityGroup.Properties.SecurityGroupIngress")
        .as_sequence()
        .unwrap()
        .iter()
        .map(|r| {
            let src = match &r["CidrIp"] {
                Value::String(s) => s.clone(),
                m => format!("ref:{}", m["Ref"].as_str().unwrap()),
            };
            assert_eq!(r["FromPort"], r["ToPort"], "single-port rules");
            (
                str_of(&r["IpProtocol"]),
                r["FromPort"].as_u64().unwrap() as u16,
                src,
            )
        })
        .collect()
}

fn expected_rules(ssh_source: &str) -> BTreeSet<Rule> {
    let world = "0.0.0.0/0".to_string();
    [
        ("tcp", 22, ssh_source.to_string()),
        ("tcp", 80, world.clone()),
        ("tcp", 443, world.clone()),
        ("udp", 9443, world),
    ]
    .into_iter()
    .map(|(p, n, s)| (p.to_string(), n, s))
    .collect()
}

fn assert_image_mapping_is_complete() {
    // Every launcher image row names a machine type and a reference, and the
    // GCP and AWS defaults the templates use come from this table.
    for platform in [Platform::Aws, Platform::Gcp] {
        for arch in [CpuArch::X86_64, CpuArch::Arm64] {
            let i = launcher_image(platform, arch).expect("image row");
            assert!(!i.default_machine_type.is_empty() && !i.image_ref.is_empty());
        }
    }
}

/// UserData size: the cloud-config a template produces must stay well under
/// the platform's ceiling, and AWS's base64 form under EC2's 16 KiB.
fn assert_user_data_size(platform: Platform, text: &str) {
    assert!(
        text.len() < 4 * 1024,
        "{} UserData is {} bytes",
        platform.id(),
        text.len()
    );
    assert!(text.len() < spec_for(platform).max_user_data_bytes as usize);
    if platform == Platform::Aws {
        let b64 = ah_cloud_bootstrap::base64_encode(text.as_bytes());
        assert!(b64.len() < 16 * 1024, "base64 UserData over EC2's 16 KiB");
    }
}

// ---------------------------------------------------------------------------
// AWS CloudFormation
// ---------------------------------------------------------------------------

fn check_cloudformation() {
    let t = yaml("aws/cloudformation.yaml");
    assert_eq!(str_of(&t["AWSTemplateFormatVersion"]), "2010-09-09");
    assert_no_dangling_refs(&t);

    // IMDSv2 enforced, hop limit 1 (the spec's Provisioned Resources).
    let md = at(&t, "Resources.Instance.Properties.MetadataOptions");
    assert_eq!(str_of(&md["HttpTokens"]), "required", "IMDSv2 required");
    assert_eq!(str_of(&md["HttpPutResponseHopLimit"]), "1");

    // The data volume: gp3, KMS-encrypted with a retained key, retained on
    // stack deletion and on replacement, attached as /dev/sdf.
    let vol = at(&t, "Resources.DataVolume");
    assert_eq!(str_of(&vol["Type"]), "AWS::EC2::Volume");
    assert_eq!(str_of(&vol["DeletionPolicy"]), "Retain");
    assert_eq!(str_of(&vol["UpdateReplacePolicy"]), "Retain");
    let vp = &vol["Properties"];
    assert_eq!(str_of(&vp["VolumeType"]), "gp3");
    assert_eq!(vp["Encrypted"], Value::Bool(true));
    assert_eq!(str_of(&vp["KmsKeyId"]["Ref"]), "DataKey");
    assert_eq!(str_of(at(&t, "Resources.DataKey.DeletionPolicy")), "Retain");
    assert_eq!(
        str_of(at(&t, "Resources.DataKey.UpdateReplacePolicy")),
        "Retain"
    );
    assert_eq!(
        str_of(at(&t, "Parameters.DataVolumeSizeGiB.Default")),
        "100"
    );
    let device = default_data_volume_device(Platform::Aws).unwrap();
    let att = at(&t, "Resources.DataVolumeAttachment.Properties");
    assert_eq!(str_of(&att["Device"]), device);
    assert_eq!(str_of(&att["VolumeId"]["Ref"]), "DataVolume");
    // The instance's own root volume is encrypted and disposable; the state
    // is on the data volume only.
    let root = at(
        &t,
        "Resources.Instance.Properties.BlockDeviceMappings.0.Ebs",
    );
    assert_eq!(root["Encrypted"], Value::Bool(true));

    // Security group: exactly SSH (from a required, non-default CIDR),
    // 80/443 and UDP 9443.
    let rules: BTreeSet<Rule> = cfn_sg_rules(&t).into_iter().collect();
    assert_eq!(rules, expected_rules("ref:SshCidr"));
    assert!(
        at(&t, "Parameters.SshCidr").get("Default").is_none(),
        "SSH must not default to anywhere"
    );

    // Image and machine-type defaults come from the crate's mapping.
    assert_image_mapping_is_complete();
    let x86 = launcher_image(Platform::Aws, CpuArch::X86_64).unwrap();
    assert_eq!(str_of(at(&t, "Parameters.ImageId.Default")), x86.image_ref);
    assert_eq!(
        str_of(at(&t, "Parameters.InstanceType.Default")),
        x86.default_machine_type
    );
    let allowed: Vec<String> = at(&t, "Parameters.InstanceType.AllowedValues")
        .as_sequence()
        .unwrap()
        .iter()
        .map(str_of)
        .collect();
    for arch in [CpuArch::X86_64, CpuArch::Arm64] {
        let m = launcher_image(Platform::Aws, arch).unwrap().default_machine_type;
        assert!(allowed.iter().any(|a| a == m), "{m} selectable");
    }
    // The TLS mode choices are the crate's.
    let modes: Vec<String> = at(&t, "Parameters.TlsMode.AllowedValues")
        .as_sequence()
        .unwrap()
        .iter()
        .map(str_of)
        .collect();
    assert_eq!(
        modes,
        [
            TlsModeParam::Auto,
            TlsModeParam::Acme,
            TlsModeParam::InternalCa,
            TlsModeParam::Custom
        ]
        .map(|m| m.as_str().to_string())
    );

    // UserData: base64 of the document the crate renders, for each scenario.
    for p in scenarios() {
        let cfn = Cfn {
            template: &t,
            env: cfn_env(&p, "ah-hub-1"),
        };
        let b64 = str_of(&cfn.ev(at(&t, "Resources.Instance.Properties.UserData")));
        let text = String::from_utf8(base64_decode(&b64).unwrap()).unwrap();
        assert_user_data_size(Platform::Aws, &text);
        assert_same_cloud_config(Platform::Aws, &text, &p);
    }
}

// ---------------------------------------------------------------------------
// GCP Deployment Manager
// ---------------------------------------------------------------------------

fn dm_resource<'a>(t: &'a Value, name: &str) -> &'a Value {
    t["resources"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|r| r["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("resource {name}"))
}

fn firewall_rules(ranges: &Value, allowed: &Value) -> Vec<Rule> {
    let mut out = Vec::new();
    for a in allowed.as_sequence().unwrap() {
        for p in a["ports"].as_sequence().unwrap() {
            for r in ranges.as_sequence().unwrap() {
                out.push((
                    str_of(&a["IPProtocol"]),
                    str_of(p).parse().unwrap(),
                    str_of(r),
                ));
            }
        }
    }
    out
}

fn check_deployment_manager() {
    let t = yaml("gcp/deployment.yaml");
    let names: Vec<&str> = t["resources"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    // Every $(ref.<resource>.<attr>) names a resource of the config.
    let text = read("gcp/deployment.yaml");
    for part in text.split("$(ref.").skip(1) {
        let r = part.split('.').next().unwrap();
        assert!(names.contains(&r), "dangling $(ref.{r}...)");
    }

    let vm = dm_resource(&t, "ah-hub");
    let vp = &vm["properties"];
    // Shielded VM: Secure Boot + vTPM (+ integrity monitoring).
    let sh = &vp["shieldedInstanceConfig"];
    assert_eq!(sh["enableSecureBoot"], Value::Bool(true));
    assert_eq!(sh["enableVtpm"], Value::Bool(true));
    assert_eq!(sh["enableIntegrityMonitoring"], Value::Bool(true));

    // The data disk is a separate persistent disk, attached without
    // auto-delete under the device name the guest's by-id link is built from.
    let disk = dm_resource(&t, "ah-hub-data");
    assert_eq!(str_of(&disk["type"]), "compute.v1.disk");
    assert!(str_of(&disk["properties"]["type"]).ends_with("/pd-ssd"));
    assert_eq!(str_of(&disk["properties"]["sizeGb"]), "100");
    let attached = vp["disks"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|d| d["boot"] == Value::Bool(false))
        .expect("data disk attached");
    assert_eq!(attached["autoDelete"], Value::Bool(false), "retained");
    assert_eq!(str_of(&attached["source"]), "$(ref.ah-hub-data.selfLink)");
    let device = default_data_volume_device(Platform::Gcp).unwrap();
    assert_eq!(
        device.rsplit('/').next().unwrap(),
        format!("google-{}", str_of(&attached["deviceName"]))
    );
    let boot = vp["disks"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|d| d["boot"] == Value::Bool(true))
        .unwrap();
    assert_eq!(boot["autoDelete"], Value::Bool(true));

    // Firewall rules: SSH from a range that is not the world, 80/443/9443.
    let mut rules = Vec::new();
    for n in ["ah-hub-ssh", "ah-hub-web"] {
        let p = &dm_resource(&t, n)["properties"];
        assert_eq!(str_of(&p["direction"]), "INGRESS");
        assert_eq!(
            p["targetTags"], vp["tags"]["items"],
            "rules target the VM's tag"
        );
        rules.extend(firewall_rules(&p["sourceRanges"], &p["allowed"]));
    }
    assert_eq!(
        rules.iter().cloned().collect::<BTreeSet<_>>(),
        expected_rules(CIDR)
    );

    // Image and machine type come from the crate's mapping.
    assert_image_mapping_is_complete();
    let x86 = launcher_image(Platform::Gcp, CpuArch::X86_64).unwrap();
    assert_eq!(
        str_of(&boot["initializeParams"]["sourceImage"]),
        format!(
            "projects/{GCP_IMAGE_PROJECT}/global/images/family/{}",
            x86.image_ref
        )
    );
    assert!(str_of(&vp["machineType"]).ends_with(x86.default_machine_type));

    // UserData: the metadata `user-data` item, with the address reference
    // resolved, is the document the crate renders for the same inputs.
    let item = vp["metadata"]["items"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|i| i["key"].as_str() == Some("user-data"))
        .expect("user-data metadata");
    let text = str_of(&item["value"]).replace("$(ref.ah-hub-address.address)", PUBLIC_IP);
    assert_user_data_size(Platform::Gcp, &text);
    let p = params("ah-hub", TlsModeParam::Auto, "", "", &[PUBLIC_IP]);
    assert_same_cloud_config(Platform::Gcp, &text, &p);
    assert_eq!(
        vp["metadata"]["items"]
            .as_sequence()
            .unwrap()
            .iter()
            .find(|i| i["key"].as_str() == Some("block-project-ssh-keys"))
            .map(|i| str_of(&i["value"])),
        Some("TRUE".to_string())
    );
}

// ---------------------------------------------------------------------------
// Terraform (parsed with hcl-rs)
// ---------------------------------------------------------------------------

mod tf {
    use hcl::{Block, Body, Expression, ObjectKey};

    pub fn parse(rel: &str) -> Body {
        hcl::parse(&super::read(rel)).unwrap_or_else(|e| panic!("{rel} is not valid HCL: {e}"))
    }

    pub fn blocks<'a>(b: &'a Body, ident: &str) -> Vec<&'a Block> {
        b.blocks().filter(|x| x.identifier() == ident).collect()
    }

    pub fn labeled<'a>(b: &'a Body, ident: &str, labels: &[&str]) -> &'a Block {
        b.blocks()
            .find(|x| {
                x.identifier() == ident
                    && x.labels().iter().map(|l| l.as_str()).eq(labels.iter().copied())
            })
            .unwrap_or_else(|| panic!("no {ident} {labels:?}"))
    }

    pub fn attr<'a>(b: &'a Body, key: &str) -> &'a Expression {
        b.attributes()
            .find(|a| a.key() == key)
            .unwrap_or_else(|| panic!("no attribute {key}"))
            .expr()
    }

    pub fn has_attr(b: &Body, key: &str) -> bool {
        b.attributes().any(|a| a.key() == key)
    }

    /// Scalar value or the source text of any other expression.
    pub fn text(e: &Expression) -> String {
        match e {
            Expression::String(s) => s.clone(),
            Expression::Bool(b) => b.to_string(),
            Expression::Number(n) => n.to_string(),
            other => hcl::format::to_string(other)
                .unwrap_or_else(|err| panic!("format {other:?}: {err}"))
                .trim()
                .to_string(),
        }
    }

    pub fn strings(e: &Expression) -> Vec<String> {
        match e {
            Expression::Array(a) => a.iter().map(text).collect(),
            other => panic!("not a list: {other:?}"),
        }
    }

    pub fn key_text(k: &ObjectKey) -> String {
        match k {
            ObjectKey::Identifier(i) => i.to_string(),
            ObjectKey::Expression(e) => text(e),
            _ => panic!("unsupported object key {k:?}"),
        }
    }

    /// The object keys of the second argument of `templatefile(path, {...})`.
    pub fn templatefile(e: &Expression) -> (String, Vec<String>) {
        let Expression::FuncCall(f) = e else {
            panic!("not a function call: {e:?}")
        };
        assert_eq!(f.name.to_string(), "templatefile");
        let Expression::Object(o) = &f.args[1] else {
            panic!("templatefile variables are not an object")
        };
        let keys = o.keys().map(key_text).collect();
        (text(&f.args[0]), keys)
    }

    pub fn ingress_rules(res: &Block, source: impl Fn(&Body) -> String) -> Vec<super::Rule> {
        blocks(res.body(), "ingress")
            .into_iter()
            .map(|i| {
                let b = i.body();
                assert_eq!(text(attr(b, "from_port")), text(attr(b, "to_port")));
                (
                    text(attr(b, "protocol")),
                    text(attr(b, "from_port")).parse().unwrap(),
                    source(b),
                )
            })
            .collect()
    }
}

/// Substitute `${name}` placeholders of a `.tftpl` document; any placeholder
/// without a value, or any template directive, fails the test.
fn render_tftpl(template: &str, vars: &BTreeMap<&str, String>) -> String {
    assert!(
        !template.contains("%{"),
        "directives are not evaluated here"
    );
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let end = rest[i..].find('}').unwrap() + i;
        let name = &rest[i + 2..end];
        out.push_str(
            vars.get(name)
                .unwrap_or_else(|| panic!("tftpl placeholder {name} has no value")),
        );
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

fn tftpl_placeholders(template: &str) -> BTreeSet<String> {
    template
        .split("${")
        .skip(1)
        .map(|p| p.split('}').next().unwrap().to_string())
        .collect()
}

fn tf_vars(p: &LauncherParams, vm_id: &str, ssh_cidr: &str) -> BTreeMap<&'static str, String> {
    let g = |o: &Option<String>| o.clone().unwrap_or_default();
    BTreeMap::from([
        ("vm_id", vm_id.to_string()),
        ("ssh_public_key", KEY.to_string()),
        ("ssh_cidr", ssh_cidr.to_string()),
        ("tls_sans", p.tls_sans.join(",")),
        ("tls_mode", p.tls_mode.as_str().to_string()),
        ("public_domain", g(&p.public_domain)),
        ("acme_email", g(&p.acme_email)),
        ("custom_certificate_file", g(&p.custom_certificate_file)),
        ("custom_key_file", g(&p.custom_key_file)),
    ])
}

/// The variable named `v` of a Terraform module has no default (so the
/// operator must choose it).
fn assert_required_variable(body: &hcl::Body, v: &str) {
    assert!(
        !tf::has_attr(tf::labeled(body, "variable", &[v]).body(), "default"),
        "variable {v} must have no default"
    );
}

/// The variables of a module that the TLS parameter mapping fills.
fn assert_tls_variables(body: &hcl::Body) {
    let cond = tf::text(tf::attr(
        tf::blocks(
            tf::labeled(body, "variable", &["tls_mode"]).body(),
            "validation",
        )[0]
        .body(),
        "condition",
    ));
    for m in [
        TlsModeParam::Auto,
        TlsModeParam::Acme,
        TlsModeParam::InternalCa,
        TlsModeParam::Custom,
    ] {
        assert!(cond.contains(m.as_str()), "tls_mode accepts {}", m.as_str());
    }
    for v in [
        "public_domain",
        "acme_email",
        "tls_extra_sans",
        "custom_certificate_file",
        "custom_key_file",
    ] {
        tf::labeled(body, "variable", &[v]);
    }
}

/// Both Terraform modules refuse an ACME domain without an email, and a lone
/// certificate or key, before an instance is created.
fn assert_tls_preconditions(instance: &hcl::Block) {
    let lifecycle = tf::blocks(instance.body(), "lifecycle");
    let pre: Vec<String> = tf::blocks(lifecycle[0].body(), "precondition")
        .iter()
        .map(|p| tf::text(tf::attr(p.body(), "condition")))
        .collect();
    assert!(pre.iter().any(|c| c.contains("acme_email") && c.contains("public_domain")));
    assert!(
        pre.iter()
            .any(|c| c.contains("custom_certificate_file") && c.contains("custom_key_file"))
    );
}

fn prevent_destroy(res: &hcl::Block) -> bool {
    tf::blocks(res.body(), "lifecycle")
        .iter()
        .any(|l| tf::text(tf::attr(l.body(), "prevent_destroy")) == "true")
}

fn check_terraform_aws() {
    let dir = "terraform/aws";
    let main = tf::parse(&format!("{dir}/main.tf"));
    let vars = tf::parse(&format!("{dir}/variables.tf"));
    tf::parse(&format!("{dir}/versions.tf"));
    tf::parse(&format!("{dir}/outputs.tf"));

    let inst = tf::labeled(&main, "resource", &["aws_instance", "hub"]);
    let md = tf::blocks(inst.body(), "metadata_options")[0].body();
    assert_eq!(
        tf::text(tf::attr(md, "http_tokens")),
        "required",
        "IMDSv2 required"
    );
    assert_eq!(tf::text(tf::attr(md, "http_put_response_hop_limit")), "1");
    assert_eq!(tf::text(tf::attr(md, "http_endpoint")), "enabled");
    let root_dev = tf::blocks(inst.body(), "root_block_device")[0].body();
    assert_eq!(tf::text(tf::attr(root_dev, "encrypted")), "true");
    assert_tls_preconditions(inst);

    // Retained, encrypted gp3 data volume attached as /dev/sdf.
    let vol = tf::labeled(&main, "resource", &["aws_ebs_volume", "data"]);
    assert_eq!(tf::text(tf::attr(vol.body(), "type")), "gp3");
    assert_eq!(tf::text(tf::attr(vol.body(), "encrypted")), "true");
    assert!(tf::text(tf::attr(vol.body(), "kms_key_id")).contains("aws_kms_key.data"));
    assert!(
        prevent_destroy(vol),
        "data volume survives terraform destroy"
    );
    assert!(prevent_destroy(tf::labeled(
        &main,
        "resource",
        &["aws_kms_key", "data"]
    )));
    let att = tf::labeled(&main, "resource", &["aws_volume_attachment", "data"]);
    assert_eq!(
        tf::text(tf::attr(att.body(), "device_name")),
        default_data_volume_device(Platform::Aws).unwrap()
    );
    assert_eq!(
        tf::text(tf::attr(
            tf::labeled(&vars, "variable", &["data_volume_size_gib"]).body(),
            "default"
        )),
        "100"
    );

    // Security group.
    let sg = tf::labeled(&main, "resource", &["aws_security_group", "hub"]);
    let rules: BTreeSet<Rule> =
        tf::ingress_rules(sg, |b| tf::strings(tf::attr(b, "cidr_blocks")).join(","))
            .into_iter()
            .collect();
    assert_eq!(rules, expected_rules("var.ssh_cidr"));
    assert_required_variable(&vars, "ssh_cidr");
    assert_required_variable(&vars, "ssh_public_key");
    assert_required_variable(&vars, "vpc_id");

    // Defaults from the crate's mapping.
    let x86 = launcher_image(Platform::Aws, CpuArch::X86_64).unwrap();
    assert_eq!(
        tf::text(tf::attr(
            tf::labeled(&vars, "variable", &["image_ssm_parameter"]).body(),
            "default"
        )),
        x86.image_ref
    );
    assert_eq!(
        tf::text(tf::attr(
            tf::labeled(&vars, "variable", &["instance_type"]).body(),
            "default"
        )),
        x86.default_machine_type
    );
    assert_tls_variables(&vars);

    // The SAN list starts with the Elastic IP.
    let locals = tf::blocks(&main, "locals")[0].body();
    let sans = tf::text(tf::attr(locals, "tls_sans"));
    assert!(sans.contains("aws_eip.hub.public_ip") && sans.contains("var.tls_extra_sans"));

    check_tftpl(
        dir,
        Platform::Aws,
        inst,
        "${path.module}/user-data.yaml.tftpl",
    );
}

fn check_tftpl(dir: &str, platform: Platform, instance: &hcl::Block, expect_path: &str) {
    let template = read(&format!("{dir}/user-data.yaml.tftpl"));
    // The module passes exactly the variables the template uses.
    let user_data = match tf::has_attr(instance.body(), "user_data") {
        true => tf::attr(instance.body(), "user_data").clone(),
        false => {
            let md = tf::attr(instance.body(), "metadata");
            let hcl::Expression::Object(o) = md else {
                panic!("metadata object")
            };
            o.iter()
                .find(|(k, _)| tf::key_text(k) == "user-data")
                .map(|(_, v)| v.clone())
                .expect("user-data metadata")
        }
    };
    let (path, keys) = tf::templatefile(&user_data);
    assert_eq!(path.trim_matches('"'), expect_path);
    assert_eq!(
        keys.iter().cloned().collect::<BTreeSet<_>>(),
        tftpl_placeholders(&template),
        "templatefile variables == template placeholders"
    );
    for p in scenarios() {
        let text = render_tftpl(&template, &tf_vars(&p, "ah-hub-1", CIDR));
        assert_user_data_size(platform, &text);
        assert_same_cloud_config(platform, &text, &p);
    }
}

fn check_terraform_gcp() {
    let dir = "terraform/gcp";
    let main = tf::parse(&format!("{dir}/main.tf"));
    let vars = tf::parse(&format!("{dir}/variables.tf"));
    tf::parse(&format!("{dir}/versions.tf"));
    tf::parse(&format!("{dir}/outputs.tf"));

    let inst = tf::labeled(&main, "resource", &["google_compute_instance", "hub"]);
    let sh = tf::blocks(inst.body(), "shielded_instance_config")[0].body();
    assert_eq!(tf::text(tf::attr(sh, "enable_secure_boot")), "true");
    assert_eq!(tf::text(tf::attr(sh, "enable_vtpm")), "true");
    assert_eq!(
        tf::text(tf::attr(sh, "enable_integrity_monitoring")),
        "true"
    );
    assert_tls_preconditions(inst);

    // Retained persistent disk, attached under the device name the guest's
    // by-id link is built from.
    let disk = tf::labeled(&main, "resource", &["google_compute_disk", "data"]);
    assert!(
        prevent_destroy(disk),
        "data disk survives terraform destroy"
    );
    assert_eq!(
        tf::text(tf::attr(
            tf::labeled(&vars, "variable", &["data_disk_type"]).body(),
            "default"
        )),
        "pd-ssd"
    );
    assert_eq!(
        tf::text(tf::attr(
            tf::labeled(&vars, "variable", &["data_disk_size_gb"]).body(),
            "default"
        )),
        "100"
    );
    let att = tf::blocks(inst.body(), "attached_disk")[0].body();
    assert!(tf::text(tf::attr(att, "source")).contains("google_compute_disk.data"));
    assert_eq!(
        default_data_volume_device(Platform::Gcp).unwrap().rsplit('/').next().unwrap(),
        format!("google-{}", tf::text(tf::attr(att, "device_name")))
    );
    // `auto_delete` has no meaning for attached_disk (it is never the
    // instance's to delete): the disk is its own resource.

    // Firewall rules.
    let mut rules = BTreeSet::new();
    for (name, ssh) in [("ssh", true), ("web", false)] {
        let fw = tf::labeled(&main, "resource", &["google_compute_firewall", name]);
        assert_eq!(tf::text(tf::attr(fw.body(), "direction")), "INGRESS");
        let ranges = if ssh {
            "var.ssh_source_ranges".to_string()
        } else {
            tf::strings(tf::attr(fw.body(), "source_ranges")).join(",")
        };
        if ssh {
            assert_eq!(tf::text(tf::attr(fw.body(), "source_ranges")), ranges);
        }
        for a in tf::blocks(fw.body(), "allow") {
            let proto = tf::text(tf::attr(a.body(), "protocol"));
            for port in tf::strings(tf::attr(a.body(), "ports")) {
                rules.insert((proto.clone(), port.parse::<u16>().unwrap(), ranges.clone()));
            }
        }
    }
    assert_eq!(rules, expected_rules("var.ssh_source_ranges"));
    assert_required_variable(&vars, "ssh_source_ranges");
    assert_required_variable(&vars, "ssh_public_key");
    assert_required_variable(&vars, "project");

    // Defaults from the crate's mapping.
    let x86 = launcher_image(Platform::Gcp, CpuArch::X86_64).unwrap();
    let def = |v: &str| {
        tf::text(tf::attr(
            tf::labeled(&vars, "variable", &[v]).body(),
            "default",
        ))
    };
    assert_eq!(def("image_family"), x86.image_ref);
    assert_eq!(def("image_project"), GCP_IMAGE_PROJECT);
    assert_eq!(def("machine_type"), x86.default_machine_type);
    assert_tls_variables(&vars);
    let locals = tf::blocks(&main, "locals")[0].body();
    let sans = tf::text(tf::attr(locals, "tls_sans"));
    assert!(
        sans.contains("google_compute_address.hub.address") && sans.contains("var.tls_extra_sans")
    );

    check_tftpl(
        dir,
        Platform::Gcp,
        inst,
        "${path.module}/user-data.yaml.tftpl",
    );
}

// ---------------------------------------------------------------------------
// The required test, and the properties of the parameter mapping it relies on
// ---------------------------------------------------------------------------

#[test]
fn test_aws_and_gcp_cloud_launcher_templates_validate() {
    check_cloudformation();
    check_terraform_aws();
    check_deployment_manager();
    check_terraform_gcp();

    // First-boot payloads render for every launcher platform in the carrier
    // the platform uses, well under the ceiling (EC2's 16 KiB; the crate's
    // stricter in-band limit for AWS).
    let p = &scenarios()[1];
    match render_launcher_user_data(Platform::Aws, p).unwrap() {
        RenderedBootstrap::UserData { bytes, kind } => {
            assert_eq!(kind, UserDataKind::Base64);
            assert!(
                bytes.len() < 4 * 1024,
                "AWS UserData is {} bytes",
                bytes.len()
            );
            let raw = base64_decode(std::str::from_utf8(&bytes).unwrap()).unwrap();
            assert!(raw.starts_with(b"#cloud-config\n"));
        }
        other => panic!("unexpected {other:?}"),
    }
    match render_launcher_user_data(Platform::Gcp, p).unwrap() {
        RenderedBootstrap::UserData { bytes, kind } => {
            assert_eq!(kind, UserDataKind::Utf8);
            assert!(bytes.len() < 4 * 1024);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(DATA_VOLUME_LABEL, "ah-data");
}

/// The launchers must refuse, before an instance exists, what the hub module
/// would refuse at evaluation time or what could inject into the env files.
#[test]
fn launcher_parameters_that_the_module_would_refuse_are_refused_up_front() {
    let acme_without_email = params("ah-hub-1", TlsModeParam::Acme, "ah.example.com", "", &[]);
    assert!(render_launcher_cloud_config(Platform::Aws, &acme_without_email).is_err());
    let injected = params(
        "ah-hub-1",
        TlsModeParam::Auto,
        "a.example.com\nAH_TLS_MODE=custom",
        "",
        &[],
    );
    assert!(render_launcher_cloud_config(Platform::Gcp, &injected).is_err());
    let ok = params("ah-hub-1", TlsModeParam::InternalCa, "", "", &[PUBLIC_IP]);
    render_launcher_cloud_config(Platform::Aws, &ok).unwrap();
}

/// A bootstrap payload far over EC2's limit is refused rather than truncated.
#[test]
fn oversize_launcher_user_data_is_refused() {
    let mut p = params("ah-hub-1", TlsModeParam::InternalCa, "", "", &[]);
    p.tls_sans = (0..2000).map(|i| format!("10.0.{}.{}", i / 250, i % 250)).collect();
    assert!(render_launcher_cloud_config(Platform::Aws, &p).is_err());
}
