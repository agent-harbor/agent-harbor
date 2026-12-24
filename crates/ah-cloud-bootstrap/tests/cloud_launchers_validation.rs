// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M3, M4, M5 and M6 verification of `milestones/2026-10-22-One-Click-Cloud-Launchers.milestones.org`:
//! the AWS CloudFormation, AWS Terraform, GCP
//! Terraform (with its Cloud Shell walkthrough), Azure Bicep/ARM, Azure Terraform, OCI Resource Manager stack and
//! OCI Terraform, Hetzner cloud-init, `hcloud` launcher script and Terraform, and
//! DigitalOcean Packer and Terraform launcher templates under
//! `packaging/cloud-launchers/` parse with
//! real YAML and HCL parsers, enforce the security properties the spec
//! requires (IMDSv2, Shielded VM, a retained data volume, the firewall ports),
//! and embed first-boot UserData that is the same document this crate renders.
//!
//! No mocks: the files are read from the repository and the renderer is the
//! production one. What cannot be checked offline is not faked. The only
//! interpretation done here is a minimal evaluator of the few CloudFormation
//! intrinsics (`Ref`, `Fn::Sub`, `Fn::If`, `Fn::Base64`, ...) and of
//! `${name}` substitution in the Terraform documents,
//! needed to see the UserData a cloud would hand the instance; it is limited
//! to the constructs the templates use and fails loudly on any other. For Azure
//! the ARM expressions are not evaluated: the test checks that the `customData`
//! expression substitutes each placeholder of the embedded document with the
//! expected parameter and then performs that substitution itself.
//!
//! Two real validators run from here when they are installed (the dev shell
//! provides them, `nix/package-sets/tools.nix` `cloudLauncherValidators`):
//! `cloud-init schema` on every first-boot document a template
//! renders and the crate renders, and `bicep build` on `azure/main.bicep`
//! (which must produce the committed `azuredeploy.json` byte for byte, without
//! a diagnostic). A missing tool is skipped with a note, unless
//! `AH_REQUIRE_CLOUD_VALIDATORS` is set (`just validate-cloud-launchers` sets
//! it), when it fails the test. `tofu validate`, `cfn-lint` and `packer
//! validate` need the network or a provider plugin and run from
//! `packaging/cloud-launchers/validate-offline.sh`, not from here. Whether a
//! cloud accepts a template is NOT established by this file.
//!
//! M6 (the release pipeline and the documentation buttons) is checked the same
//! way: the release scripts under `packaging/cloud-launchers/release/` are run
//! for real into a temporary directory (they publish nothing and need no
//! credentials), the committed image manifest is compared with what the
//! generator writes, the documentation links are resolved against the
//! repository, and the workflow is parsed. Whether the workflow runs on a
//! runner, and every real publication step, are NOT established here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[cfg(unix)]
use ah_cloud_bootstrap::launcher::LAUNCHER_IMAGES;
use ah_cloud_bootstrap::launcher::{
    CpuArch, DATA_VOLUME_LABEL, DATABASE_BACKEND_DEFAULT, DATABASE_BACKENDS, GCP_IMAGE_PROJECT,
    HUB_LAUNCHER_ENV_PATH, HUB_TLS_ENV_PATH, LauncherError, LauncherParams, TlsModeParam,
    VOLUME_MOUNT_SCRIPT, VOLUME_MOUNT_SCRIPT_PATH, VOLUME_MOUNT_UNIT_PATH,
    data_volume_discovery_glob, default_data_volume_device, launcher_image, parse_env_file,
    render_launcher_cloud_config, render_launcher_user_data, volume_mount_unit,
};
use ah_cloud_bootstrap::{
    BootstrapPayload, GUEST_BOOTSTRAP_JSON_PATH, Platform, RenderedBootstrap, UserDataKind,
    base64_decode, spec_for,
};
#[cfg(unix)]
use ah_process_output::ReliableOutput;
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
    assert_cloud_init_schema(template_text, &format!("a {} template", platform.id()));
    assert_cloud_init_schema(
        &rendered,
        &format!("the crate's {} document", platform.id()),
    );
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
        } else if path == VOLUME_MOUNT_SCRIPT_PATH || path == VOLUME_MOUNT_UNIT_PATH {
            // Code, not variables: byte for byte (a parsed KEY=value map
            // would ignore nearly all of it).
            assert_eq!(content, rcontent, "content of {path}");
        } else {
            assert_eq!(
                parse_env_file(content),
                parse_env_file(rcontent),
                "environment of {path}"
            );
        }
    }
    assert_eq!(t.fs_setup, r.fs_setup, "data volume file system");
    assert_eq!(t.runcmd, r.runcmd, "commands run at first boot");
    assert!(t.files.contains_key(HUB_TLS_ENV_PATH) && t.files.contains_key(HUB_LAUNCHER_ENV_PATH));
}

/// The directory entry of `tool` on `PATH`, if any.
#[cfg(unix)]
fn find_on_path(tool: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(tool)).find(|c| c.is_file())
}

/// `tool` for a real-validator check. A tool that is not installed is skipped
/// with a note, unless `AH_REQUIRE_CLOUD_VALIDATORS` is set: then a missing
/// tool is a failure, so a skip cannot pass for a validation
/// (`just validate-cloud-launchers`, the dev shell, always has them).
// The skip note is test-harness output that must reach the test log: this
// file installs no tracing subscriber, so eprintln! is allowed here on purpose.
#[cfg(unix)]
#[allow(clippy::disallowed_methods)]
fn validator(tool: &str) -> Option<PathBuf> {
    let found = find_on_path(tool);
    if found.is_none() {
        assert!(
            std::env::var_os("AH_REQUIRE_CLOUD_VALIDATORS").is_none(),
            "{tool} is required (AH_REQUIRE_CLOUD_VALIDATORS) but is not on PATH"
        );
        eprintln!("SKIPPED: {tool} is not on PATH (it is in the dev shell)");
    }
    found
}

/// `cloud-init schema` (25.2 has no `--strict`; an unknown key or a wrong type
/// is already an error, a deprecated spelling only a warning) accepts `text`
/// as a `#cloud-config` document. `label` names it in the failure message.
#[cfg(unix)]
fn assert_cloud_init_schema(text: &str, label: &str) {
    let Some(tool) = validator("cloud-init") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("user-data.yaml");
    std::fs::write(&file, text).unwrap();
    let (code, out, err) = run_tool(
        tool.to_str().unwrap(),
        &[
            "schema".as_ref(),
            "--config-file".as_ref(),
            file.as_os_str(),
        ],
    );
    assert_eq!(
        code,
        Some(0),
        "cloud-init schema rejects {label}:\n{out}\n{err}"
    );
}

#[cfg(not(unix))]
fn assert_cloud_init_schema(_text: &str, _label: &str) {}

struct CloudConfig {
    /// path -> (permissions, owner, content)
    files: BTreeMap<String, (String, String, String)>,
    fs_setup: Value,
    runcmd: Value,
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
        runcmd: doc["runcmd"].clone(),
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

/// `p` with the database backend `backend`.
fn with_database(mut p: LauncherParams, backend: &str) -> LauncherParams {
    p.database_backend = backend.to_string();
    p
}

/// The scenarios every parameterised template is rendered for. The first two
/// leave `database_backend` at its default (`sqlite`); the last two are the
/// same inputs with `postgresql`, so each template is compared with the crate
/// for both values (callers that index the list rely on the first two staying
/// first).
fn scenarios() -> Vec<LauncherParams> {
    let base = vec![
        params("ah-hub-1", TlsModeParam::Auto, "", "", &[PUBLIC_IP]),
        params(
            "ah-hub-1",
            TlsModeParam::Acme,
            "ah.example.com",
            "ops@example.com",
            &[PUBLIC_IP, "hub.tailnet.example"],
        ),
    ];
    let postgresql: Vec<_> = base.iter().cloned().map(|p| with_database(p, "postgresql")).collect();
    base.into_iter().chain(postgresql).collect()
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
                    "Ref" => {
                        let name = arg.as_str().unwrap();
                        let value = self
                            .env
                            .get(name)
                            .unwrap_or_else(|| panic!("Ref {arg:?} unknown"))
                            .clone();
                        // A `List<...>` parameter is a list: its value is given
                        // comma-separated, and the empty string is the empty list.
                        let ty = self.template["Parameters"][name]["Type"].as_str().unwrap_or("");
                        if ty.starts_with("List<") {
                            Value::Sequence(
                                value
                                    .split(',')
                                    .filter(|s| !s.is_empty())
                                    .map(|s| Value::String(s.to_string()))
                                    .collect(),
                            )
                        } else {
                            Value::String(value)
                        }
                    }
                    "Fn::Join" => {
                        let a = arg.as_sequence().unwrap();
                        let items = match self.ev(&a[1]) {
                            Value::Sequence(items) => items,
                            other => panic!("Fn::Join of {other:?}"),
                        };
                        Value::String(
                            items.iter().map(str_of).collect::<Vec<_>>().join(&str_of(&a[0])),
                        )
                    }
                    "Fn::Select" => {
                        let a = arg.as_sequence().unwrap();
                        let index: usize = str_of(&a[0]).parse().unwrap();
                        match self.ev(&a[1]) {
                            Value::Sequence(items) => items
                                .get(index)
                                .unwrap_or_else(|| panic!("Fn::Select {index} out of range"))
                                .clone(),
                            other => panic!("Fn::Select of {other:?}"),
                        }
                    }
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
    e.insert("DatabaseBackend".into(), p.database_backend.clone());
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
    // Platforms that mount the volume with the embedded discovery script carry
    // that script too (amended M5); their ceilings are 32 and 64 KiB.
    let limit = if data_volume_discovery_glob(platform).is_some() {
        12 * 1024
    } else {
        4 * 1024
    };
    assert!(
        text.len() < limit,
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
    // The created volume, or ExistingDataVolumeId (M8; see
    // check_cloudformation_existing_data_volume).
    assert_eq!(str_of(&att["VolumeId"]["Fn::If"][1]["Ref"]), "DataVolume");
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
        ("database_backend", p.database_backend.clone()),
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

/// The attachment expression `e` names the module's own volume `resource`
/// (`<type>.data`, which has a `count` since M8: the volume is created unless
/// `existing_data_volume_id` names one), directly or through the local it
/// reads. Which volume it names for which input is
/// test_cloud_launcher_existing_data_volume_input's subject.
fn names_created_volume(main: &hcl::Body, e: &hcl::Expression, resource: &str) -> bool {
    let text = tf::text(e);
    let created = format!("{resource}[0].id");
    if text.contains(&created) {
        return true;
    }
    tf::blocks(main, "locals").iter().flat_map(|b| b.body().attributes()).any(|a| {
        text.contains(&format!("local.{}", a.key())) && tf::text(a.expr()).contains(&created)
    })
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
        false,
    );
}

/// The `user-data` expression of a Terraform instance resource: the
/// `user_data` or `custom_data` attribute, or the `user-data`/`user_data` key
/// of its `metadata` map. A `base64encode(...)` wrapper (the carrier of
/// Azure's `customData` and OCI's `user_data`) is removed and reported.
fn tf_user_data_expr(instance: &hcl::Block) -> (hcl::Expression, bool) {
    let direct = ["user_data", "custom_data"]
        .into_iter()
        .find(|k| tf::has_attr(instance.body(), k));
    let expr = match direct {
        Some(k) => tf::attr(instance.body(), k).clone(),
        None => {
            let hcl::Expression::Object(o) = tf::attr(instance.body(), "metadata") else {
                panic!("metadata object")
            };
            o.iter()
                .find(|(k, _)| matches!(tf::key_text(k).as_str(), "user-data" | "user_data"))
                .map(|(_, v)| v.clone())
                .expect("user-data metadata")
        }
    };
    match &expr {
        hcl::Expression::FuncCall(f) if f.name.to_string() == "base64encode" => {
            (f.args[0].clone(), true)
        }
        _ => (expr, false),
    }
}

fn check_tftpl(
    dir: &str,
    platform: Platform,
    instance: &hcl::Block,
    expect_path: &str,
    expect_base64: bool,
) {
    let template = read(&format!("{dir}/user-data.yaml.tftpl"));
    // The module passes exactly the variables the template uses.
    let (user_data, base64) = tf_user_data_expr(instance);
    assert_eq!(base64, expect_base64, "{dir}: base64encode carrier");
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
    assert!(names_created_volume(
        &main,
        tf::attr(att, "source"),
        "google_compute_disk.data"
    ));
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
        false,
    );
}

/// Deployment Manager is replaced (2026-11-23, M6): its template is gone from
/// the repository, from the release artifacts and from the docs, and the
/// replacement is the Terraform module opened in Cloud Shell with a short
/// walkthrough. The GCP first-boot document is still compared against the
/// crate's renderer through the Terraform template (`check_terraform_gcp`).
fn check_gcp_deployment_manager_replaced() {
    assert!(
        !root().join("gcp/deployment.yaml").exists(),
        "the Deployment Manager template is dropped"
    );
    assert!(!root().join("gcp").exists(), "no gcp/ directory remains");
    for rel in [
        "release/build_release_artifacts.py",
        "release/publish-images.sh",
        "image-manifest.json",
        "validate-offline.sh",
    ] {
        let t = read(rel);
        assert!(
            !t.contains("deployment.yaml"),
            "{rel} names deployment.yaml"
        );
        assert!(!t.contains("gcp/deployment"), "{rel}");
    }
    // The walkthrough the Cloud Shell link opens: it runs init and apply in
    // the module directory (the link's cloudshell_workspace).
    let tutorial = read("terraform/gcp/tutorial.md");
    assert!(tutorial.contains("terraform init"), "tutorial runs init");
    assert!(tutorial.contains("terraform apply"), "tutorial runs apply");
    for required in ["project", "ssh_source_ranges", "ssh_public_key"] {
        assert!(
            tutorial.contains(required),
            "tutorial names variable {required}"
        );
    }
    assert!(
        !tutorial.contains("deployment-manager"),
        "the walkthrough does not use Deployment Manager"
    );
}

/// Every flag the Infrastructure Manager quickstart may use, each seen in the
/// local `gcloud ... --help` of gcloud 565.0.0 (2026-11-24) for the command it
/// is written next to. A flag outside this list is unverified and must not
/// appear in the quickstart. Nothing was run against a real project.
const INFRA_MANAGER_VERIFIED_FLAGS: &[&str] = &[
    "--location",
    "--git-source-repo",
    "--git-source-directory",
    "--git-source-ref",
    "--local-source",
    "--gcs-source",
    "--inputs-file",
    "--input-values",
    "--service-account",
    "--delete-policy",
    "--async",
    "--project",
];

#[test]
fn test_gcp_infrastructure_manager_quickstart_uses_only_verified_flags() {
    let doc =
        std::fs::read_to_string(repo_root().join("docs/guides/self-hosted-cloud-launchers.md"))
            .unwrap();
    let start = doc
        .find("### Google Cloud with Infrastructure Manager")
        .expect("the guide has the Infrastructure Manager quickstart");
    let section = &doc[start..];
    let end = section[4..].find("\n## ").map_or(section.len(), |i| i + 4);
    let section = &section[..end];
    assert!(section.contains("gcloud infra-manager deployments apply"));
    assert!(section.contains("gcloud infra-manager deployments describe"));
    assert!(section.contains("gcloud infra-manager deployments delete"));
    assert!(
        section.contains("not verified"),
        "unverified items are stated"
    );
    for part in section.split(|c: char| c.is_whitespace() || matches!(c, '=' | '"' | '`')) {
        if let Some(flag) = part.strip_prefix("--").filter(|f| !f.is_empty()) {
            let flag = format!("--{}", flag.trim_end_matches(['\\', ',', '.', ')']));
            if flag.chars().all(|c| c == '-' || c.is_ascii_lowercase()) {
                assert!(
                    INFRA_MANAGER_VERIFIED_FLAGS.contains(&flag.as_str()),
                    "unverified gcloud flag {flag} in the quickstart"
                );
            }
        }
    }
    for rel in [
        "docs/guides/self-hosted-cloud-launchers.md",
        "README.md",
        "packaging/cloud-launchers/terraform/gcp/tutorial.md",
        "specs/One-Click-Cloud-Launchers.md",
    ] {
        let t = std::fs::read_to_string(repo_root().join(rel)).unwrap();
        assert!(!t.contains("gcloud deployment-manager"), "{rel}");
    }
}

// ---------------------------------------------------------------------------
// Azure: Bicep source, compiled ARM template and Terraform
// ---------------------------------------------------------------------------

fn json(rel: &str) -> serde_json::Value {
    serde_json::from_str(&read(rel)).unwrap_or_else(|e| panic!("{rel} is not valid JSON: {e}"))
}

/// `*` (Azure's any-source) is the world.
fn world(src: &str) -> String {
    if src == "*" {
        "0.0.0.0/0".to_string()
    } else {
        src.to_string()
    }
}

/// `[parameters('x')]` -> `x`, `variables('x')` -> `x`: the name Bicep uses.
fn arm_ident(expr: &str) -> String {
    expr.trim_start_matches('[')
        .trim_end_matches(']')
        .trim_start_matches("parameters('")
        .trim_start_matches("variables('")
        .trim_end_matches("')")
        .to_string()
}

/// The placeholder of the embedded document, the ARM variable that holds the
/// checked value substituted for it (None: the address expression) and the
/// parameter that value comes from.
const AZURE_PLACEHOLDERS: &[(&str, Option<&str>, &str)] = &[
    ("@@VM_ID@@", Some("safeVmName"), "vmName"),
    ("@@SSH_KEY@@", Some("safeSshKey"), "adminSshPublicKey"),
    ("@@SSH_CIDR@@", Some("safeSshCidr"), "sshCidr"),
    ("@@TLS_SANS@@", None, "tlsExtraSans"),
    ("@@TLS_MODE@@", Some("checkedTlsMode"), "tlsMode"),
    (
        "@@PUBLIC_DOMAIN@@",
        Some("safePublicDomain"),
        "publicDomain",
    ),
    ("@@ACME_EMAIL@@", Some("safeAcmeEmail"), "acmeEmail"),
    (
        "@@CUSTOM_CERT_FILE@@",
        Some("safeCertFile"),
        "customCertificateFile",
    ),
    ("@@CUSTOM_KEY_FILE@@", Some("safeKeyFile"), "customKeyFile"),
    (
        "@@DATABASE_BACKEND@@",
        Some("checkedDatabaseBackend"),
        "databaseBackend",
    ),
];

/// The variables whose value is one of an `@allowed` list rather than free
/// text: ARM rejects a value outside the list, so they carry no
/// character denylist and no `split()` check.
const ARM_ENUM_VARIABLES: &[&str] = &["checkedTlsMode", "checkedDatabaseBackend"];

fn placeholders_of(template: &str) -> BTreeSet<String> {
    template.split("@@").skip(1).step_by(2).map(|n| format!("@@{n}@@")).collect()
}

fn azure_resource<'a>(t: &'a serde_json::Value, ty: &str) -> &'a serde_json::Value {
    let all: Vec<_> =
        t["resources"].as_array().unwrap().iter().filter(|r| r["type"] == ty).collect();
    assert_eq!(all.len(), 1, "exactly one {ty}");
    all[0]
}

/// The document `customData` carries for `p`: the embedded template with each
/// placeholder replaced by the value of the parameter the ARM expression names.
fn arm_user_data(t: &serde_json::Value, vm: &serde_json::Value, p: &LauncherParams) -> String {
    let template = t["variables"]["cloudConfigTemplate"].as_str().unwrap();
    let expr = vm["properties"]["osProfile"]["customData"].as_str().unwrap();
    assert!(
        expr.starts_with("[base64(") && expr.ends_with(")]"),
        "customData is base64"
    );
    assert!(spec_for(Platform::Azure).user_data_base64);
    assert_eq!(
        placeholders_of(template),
        AZURE_PLACEHOLDERS.iter().map(|(ph, ..)| ph.to_string()).collect(),
        "every placeholder of the document is substituted, and no other"
    );
    // The compiler pins the API version of the `reference()` call; a
    // hand-written template omitted it.
    let ip_ref = "reference(resourceId('Microsoft.Network/publicIPAddresses', variables('publicIpName')), '2023-11-01').ipAddress";
    let g = |o: &Option<String>| o.clone().unwrap_or_default();
    let mut text = template.to_string();
    for (ph, var, param) in AZURE_PLACEHOLDERS {
        let var_expr = match var {
            Some(v) => format!("variables('{v}')"),
            None => format!(
                "if(empty(parameters('tlsExtraSans')), {ip_ref}, format('{{0}},{{1}}', {ip_ref}, variables('safeExtraSans')))"
            ),
        };
        assert!(
            expr.contains(&format!("'{ph}', {var_expr})")),
            "customData substitutes {ph} with {var_expr}"
        );
        // The checked variable derives from the parameter it is named for.
        if let Some(v) = var {
            let def = t["variables"][v].as_str().unwrap();
            assert!(
                def.contains(&format!("parameters('{param}')")),
                "{v} checks {param}"
            );
        }
        let value = match *ph {
            "@@VM_ID@@" => p.vm_id.clone(),
            "@@SSH_KEY@@" => p.ssh_public_key.clone(),
            "@@SSH_CIDR@@" => p.ssh_from_cidrs.join("\",\""),
            "@@TLS_SANS@@" => p.tls_sans.join(","),
            "@@TLS_MODE@@" => p.tls_mode.as_str().to_string(),
            "@@PUBLIC_DOMAIN@@" => g(&p.public_domain),
            "@@ACME_EMAIL@@" => g(&p.acme_email),
            "@@CUSTOM_CERT_FILE@@" => g(&p.custom_certificate_file),
            "@@CUSTOM_KEY_FILE@@" => g(&p.custom_key_file),
            "@@DATABASE_BACKEND@@" => p.database_backend.clone(),
            other => panic!("{other}"),
        };
        text = text.replace(ph, &value);
    }
    text
}

fn bicep_between<'a>(src: &'a str, from: &str, to: &str) -> &'a str {
    let a = src.find(from).unwrap_or_else(|| panic!("bicep: no {from}")) + from.len();
    &src[a..a + src[a..].find(to).unwrap_or_else(|| panic!("bicep: no {to}"))]
}

/// `(protocol, port, source)` triples of the `securityRules` of a Bicep file.
fn bicep_rules(src: &str) -> BTreeSet<Rule> {
    let (mut proto, mut port, mut out) = (None::<String>, None::<u16>, BTreeSet::new());
    for l in src.lines().map(str::trim) {
        if let Some(v) = l.strip_prefix("protocol: ") {
            proto = Some(v.trim_matches('\'').to_lowercase());
        } else if let Some(v) = l.strip_prefix("destinationPortRange: ") {
            port = Some(v.trim_matches('\'').parse().unwrap());
        } else if let Some(v) = l.strip_prefix("sourceAddressPrefix: ") {
            out.insert((
                proto.take().unwrap(),
                port.take().unwrap(),
                world(v.trim_matches('\'')),
            ));
        }
    }
    out
}

/// `azure/azuredeploy.json` is what `bicep build azure/main.bicep` writes, byte
/// for byte, and that build emits no diagnostic (the Bicep linter's warnings,
/// such as a literal admin user name, are findings, not noise). The generator
/// marker is asserted without the CLI too, so a hand-written copy cannot pass
/// on a machine that lacks it.
#[cfg(unix)]
fn check_bicep_compiles_to_committed_arm() {
    let committed = json("azure/azuredeploy.json");
    assert_eq!(
        committed["metadata"]["_generator"]["name"], "bicep",
        "azuredeploy.json carries the Bicep compiler's generator marker (is it hand-written?)"
    );
    assert!(
        !read("azure/main.bicep").contains("adminUsername: '"),
        "the VM admin user name is a variable, not a literal (Bicep linter adminusername-should-not-be-literal)"
    );
    let Some(bicep) = validator("bicep") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("azuredeploy.json");
    let output = std::process::Command::new(bicep)
        .args(["build", "main.bicep", "--outfile"])
        .arg(&out)
        .current_dir(root().join("azure"))
        // The self-contained .NET compiler stalls loading LTTng tracing on a
        // host with the library but no session daemon; tracing is not needed.
        .env("DOTNET_LTTng", "0")
        .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
        .reliable_output()
        .expect("run bicep");
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && diagnostics.trim().is_empty(),
        "bicep build main.bicep: {:?}\n{diagnostics}",
        output.status.code()
    );
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        read("azure/azuredeploy.json"),
        "azuredeploy.json is not the output of `bicep build main.bicep --outfile azuredeploy.json`"
    );
}

#[cfg(not(unix))]
fn check_bicep_compiles_to_committed_arm() {}

fn check_azure_arm() {
    let t = json("azure/azuredeploy.json");
    let bicep = read("azure/main.bicep");
    assert!(
        t["$schema"].as_str().unwrap().ends_with("deploymentTemplate.json#")
            && t["contentVersion"].is_string()
    );

    // azuredeploy.json is the compiler's output, not a hand-written copy.
    check_bicep_compiles_to_committed_arm();

    // The compiled template and its source carry the same parameters and the
    // same first-boot document (also checked structurally here, so the
    // equivalence holds on a machine without the Bicep CLI).
    for name in t["parameters"].as_object().unwrap().keys() {
        assert!(
            bicep.contains(&format!("param {name} ")),
            "main.bicep declares {name}"
        );
    }
    let template = t["variables"]["cloudConfigTemplate"].as_str().unwrap();
    assert_eq!(
        bicep_between(&bicep, "var cloudConfigTemplate = '''\n", "'''"),
        template,
        "main.bicep and azuredeploy.json embed the same document"
    );
    for (ph, var, param) in AZURE_PLACEHOLDERS {
        if let Some(v) = var {
            assert!(
                bicep.contains(&format!("'{ph}', {v}")),
                "main.bicep substitutes {ph}"
            );
            assert!(
                bicep.contains(&format!("var {v} = ")),
                "main.bicep defines {v}"
            );
            // The mode is an @allowed value; its variable checks coherence.
            if !ARM_ENUM_VARIABLES.contains(v) {
                assert!(
                    bicep.contains(&format!("split({param}, ")),
                    "main.bicep checks {param}"
                );
            }
        } else {
            assert!(bicep.contains(&format!(
                "'{ph}', empty(tlsExtraSans) ? publicIp.properties.ipAddress"
            )));
        }
    }

    // Required inputs have no default; restricted-charset inputs are checked
    // against a denylist that covers the characters able to break out of the
    // YAML scalar or the environment files, and a rejected value fails the
    // deployment (an evaluation error in the branch taken).
    for req in ["adminSshPublicKey", "sshCidr"] {
        assert!(
            t["parameters"][req].get("defaultValue").is_none(),
            "{req} has no default"
        );
    }
    let tls_modes: Vec<&str> = t["parameters"]["tlsMode"]["allowedValues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(tls_modes, ["auto", "acme", "internal-ca", "custom"]);
    let unsafe_chars: BTreeSet<&str> = t["variables"]["unsafeChars"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for c in [
        "\n", "\r", "'", "\"", "\\", "$", "`", "{", "}", "#", "=", "@@",
    ] {
        assert!(unsafe_chars.contains(c), "{c:?} is rejected");
    }
    assert!(!unsafe_chars.contains(" "), "a key has spaces");
    // An ECDSA public key's base64 ends in '=' padding: the key's denylist is
    // the shared one minus '=' (and only '=').
    let key_list = t["variables"]["unsafeCharsForKey"].as_str().unwrap();
    assert!(
        key_list.contains("variables('unsafeChars')") && key_list.contains("'='"),
        "the key's denylist is the shared one filtered to admit '='"
    );
    assert!(t["variables"]["unsafeCharsWithSpace"].as_str().unwrap().contains("' '"));
    assert!(
        t["variables"]["safeSshKey"]
            .as_str()
            .unwrap()
            .contains("variables('unsafeCharsForKey')")
            && t["variables"]["safeVmName"].as_str().unwrap().contains("unsafeCharsWithSpace")
    );
    for (v, _) in AZURE_PLACEHOLDERS.iter().filter_map(|(_, v, p)| v.map(|v| (v, p))) {
        if !ARM_ENUM_VARIABLES.contains(&v) {
            assert!(
                t["variables"][v].as_str().unwrap().contains("launcher-input-rejected"),
                "{v} rejects a bad value"
            );
        }
    }
    let coherent = t["variables"]["tlsCoherent"].as_str().unwrap();
    assert!(
        coherent.contains("acmeEmail")
            && coherent.contains("customCertificateFile")
            && coherent.contains("customKeyFile")
    );

    // Trusted Launch Linux VM, key-only login, Premium_LRS disks.
    let vm = azure_resource(&t, "Microsoft.Compute/virtualMachines");
    let vp = &vm["properties"];
    assert_eq!(vp["securityProfile"]["securityType"], "TrustedLaunch");
    assert_eq!(
        vp["securityProfile"]["uefiSettings"]["secureBootEnabled"],
        true
    );
    assert_eq!(vp["securityProfile"]["uefiSettings"]["vTpmEnabled"], true);
    assert_eq!(
        vp["osProfile"]["linuxConfiguration"]["disablePasswordAuthentication"],
        true
    );
    assert_eq!(
        vp["storageProfile"]["osDisk"]["managedDisk"]["storageAccountType"],
        "Premium_LRS"
    );
    for needle in [
        "securityType: 'TrustedLaunch'",
        "secureBootEnabled: true",
        "vTpmEnabled: true",
        "disablePasswordAuthentication: true",
    ] {
        assert!(bicep.contains(needle), "main.bicep: {needle}");
    }

    // The data disk: its own Premium_LRS managed disk, attached at LUN 0 with
    // Detach (deleting the VM keeps it), seen in the guest by the LUN's link.
    let disk = azure_resource(&t, "Microsoft.Compute/disks");
    assert_eq!(disk["sku"]["name"], "Premium_LRS");
    assert_eq!(disk["properties"]["creationData"]["createOption"], "Empty");
    assert_eq!(t["parameters"]["dataDiskSizeGB"]["defaultValue"], 100);
    let attached = &vp["storageProfile"]["dataDisks"][0];
    assert_eq!(attached["lun"], 0);
    assert_eq!(attached["createOption"], "Attach");
    assert_eq!(
        attached["deleteOption"], "Detach",
        "deleting the VM keeps the disk"
    );
    // The created disk, or existingDataVolumeId once checked (M8; see
    // check_azure_existing_data_volume).
    assert!(
        attached["managedDisk"]["id"].as_str().unwrap().starts_with(
            "[if(variables('createDataDisk'), resourceId('Microsoft.Compute/disks', variables('dataDiskName')),"
        )
    );
    assert!(
        vm["dependsOn"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d.as_str().unwrap().contains("Microsoft.Compute/disks"))
    );
    assert_eq!(
        default_data_volume_device(Platform::Azure).unwrap(),
        format!("/dev/disk/azure/scsi1/lun{}", attached["lun"])
    );
    for needle in [
        "name: 'Premium_LRS'",
        "createOption: 'Attach'",
        "deleteOption: 'Detach'",
        "lun: 0",
    ] {
        assert!(bicep.contains(needle), "main.bicep: {needle}");
    }

    // Standard static public IP and the NSG: TCP 22 from SshCidr, 80, 443 and
    // UDP 9443 from anywhere, nothing else.
    let ip = azure_resource(&t, "Microsoft.Network/publicIPAddresses");
    assert_eq!(ip["sku"]["name"], "Standard");
    assert_eq!(ip["properties"]["publicIPAllocationMethod"], "Static");
    let nsg = azure_resource(&t, "Microsoft.Network/networkSecurityGroups");
    let mut arm_rules = BTreeSet::new();
    for r in nsg["properties"]["securityRules"].as_array().unwrap() {
        let rp = &r["properties"];
        assert_eq!(
            (rp["direction"].as_str(), rp["access"].as_str()),
            (Some("Inbound"), Some("Allow"))
        );
        let src = rp["sourceAddressPrefix"].as_str().unwrap();
        let src = if src.starts_with('[') {
            arm_ident(src)
        } else {
            world(src)
        };
        arm_rules.insert((
            rp["protocol"].as_str().unwrap().to_lowercase(),
            rp["destinationPortRange"].as_str().unwrap().parse::<u16>().unwrap(),
            src,
        ));
    }
    assert_eq!(arm_rules, expected_rules("sshCidr"));
    assert_eq!(
        bicep_rules(&bicep),
        expected_rules("sshCidr"),
        "main.bicep opens the same ports"
    );
    let nic = azure_resource(&t, "Microsoft.Network/networkInterfaces");
    assert!(
        nic["properties"]["networkSecurityGroup"]["id"]
            .as_str()
            .unwrap()
            .contains("networkSecurityGroups")
    );

    // Image and size come from the crate's mapping.
    assert_image_mapping_is_complete();
    let x86 = launcher_image(Platform::Azure, CpuArch::X86_64).unwrap();
    assert_eq!(t["parameters"]["imageId"]["defaultValue"], x86.image_ref);
    assert_eq!(
        t["parameters"]["vmSize"]["defaultValue"],
        x86.default_machine_type
    );
    let arm = launcher_image(Platform::Azure, CpuArch::Arm64).unwrap();
    let sizes = t["parameters"]["vmSize"]["allowedValues"].as_array().unwrap();
    assert!(sizes.iter().any(|v| v == arm.default_machine_type));
    assert_eq!(
        vp["storageProfile"]["imageReference"]["communityGalleryImageId"],
        "[parameters('imageId')]"
    );

    // customData is the document the crate renders, for every scenario.
    for p in scenarios() {
        let text = arm_user_data(&t, vm, &p);
        assert_user_data_size(Platform::Azure, &text);
        assert_same_cloud_config(Platform::Azure, &text, &p);
    }
}

fn nsg_rules_tf(nsg: &hcl::Block) -> BTreeSet<Rule> {
    let mut out = BTreeSet::new();
    for r in tf::blocks(nsg.body(), "security_rule") {
        let b = r.body();
        assert_eq!(tf::text(tf::attr(b, "direction")), "Inbound");
        assert_eq!(tf::text(tf::attr(b, "access")), "Allow");
        let src = if tf::has_attr(b, "source_address_prefixes") {
            tf::text(tf::attr(b, "source_address_prefixes"))
        } else {
            world(&tf::text(tf::attr(b, "source_address_prefix")))
        };
        out.insert((
            tf::text(tf::attr(b, "protocol")).to_lowercase(),
            tf::text(tf::attr(b, "destination_port_range")).parse().unwrap(),
            src,
        ));
    }
    out
}

fn check_terraform_azure() {
    let dir = "terraform/azure";
    let main = tf::parse(&format!("{dir}/main.tf"));
    let vars = tf::parse(&format!("{dir}/variables.tf"));
    tf::parse(&format!("{dir}/versions.tf"));
    tf::parse(&format!("{dir}/outputs.tf"));

    let vm = tf::labeled(&main, "resource", &["azurerm_linux_virtual_machine", "hub"]);
    assert_eq!(tf::text(tf::attr(vm.body(), "secure_boot_enabled")), "true");
    assert_eq!(tf::text(tf::attr(vm.body(), "vtpm_enabled")), "true");
    assert_eq!(
        tf::text(tf::attr(vm.body(), "disable_password_authentication")),
        "true"
    );
    let os = tf::blocks(vm.body(), "os_disk")[0].body();
    assert_eq!(
        tf::text(tf::attr(os, "storage_account_type")),
        "Premium_LRS"
    );
    assert_tls_preconditions(vm);

    // Retained Premium_LRS data disk attached at LUN 0.
    let disk = tf::labeled(&main, "resource", &["azurerm_managed_disk", "data"]);
    assert_eq!(
        tf::text(tf::attr(disk.body(), "storage_account_type")),
        "Premium_LRS"
    );
    assert_eq!(tf::text(tf::attr(disk.body(), "create_option")), "Empty");
    assert!(
        prevent_destroy(disk),
        "data disk survives terraform destroy"
    );
    let att = tf::labeled(
        &main,
        "resource",
        &["azurerm_virtual_machine_data_disk_attachment", "data"],
    );
    assert!(names_created_volume(
        &main,
        tf::attr(att.body(), "managed_disk_id"),
        "azurerm_managed_disk.data"
    ));
    assert!(
        tf::text(tf::attr(att.body(), "virtual_machine_id"))
            .contains("azurerm_linux_virtual_machine.hub")
    );
    assert_eq!(
        default_data_volume_device(Platform::Azure).unwrap(),
        format!(
            "/dev/disk/azure/scsi1/lun{}",
            tf::text(tf::attr(att.body(), "lun"))
        )
    );
    let def = |v: &str| {
        tf::text(tf::attr(
            tf::labeled(&vars, "variable", &[v]).body(),
            "default",
        ))
    };
    assert_eq!(def("data_disk_size_gb"), "100");

    // Public IP and NSG.
    let ip = tf::labeled(&main, "resource", &["azurerm_public_ip", "hub"]);
    assert_eq!(tf::text(tf::attr(ip.body(), "sku")), "Standard");
    assert_eq!(tf::text(tf::attr(ip.body(), "allocation_method")), "Static");
    let nsg = tf::labeled(
        &main,
        "resource",
        &["azurerm_network_security_group", "hub"],
    );
    assert_eq!(nsg_rules_tf(nsg), expected_rules("var.ssh_source_ranges"));
    tf::labeled(
        &main,
        "resource",
        &[
            "azurerm_network_interface_security_group_association",
            "hub",
        ],
    );
    assert_required_variable(&vars, "ssh_source_ranges");
    assert_required_variable(&vars, "ssh_public_key");

    // Defaults from the crate's mapping (Terraform spells the gallery path in
    // lower camel case; Azure resource ids are case-insensitive).
    let x86 = launcher_image(Platform::Azure, CpuArch::X86_64).unwrap();
    assert_eq!(def("vm_size"), x86.default_machine_type);
    assert_eq!(def("image_id").to_lowercase(), x86.image_ref.to_lowercase());
    assert_tls_variables(&vars);
    let locals = tf::blocks(&main, "locals")[0].body();
    let sans = tf::text(tf::attr(locals, "tls_sans"));
    assert!(
        sans.contains("azurerm_public_ip.hub.ip_address") && sans.contains("var.tls_extra_sans")
    );

    check_tftpl(
        dir,
        Platform::Azure,
        vm,
        "${path.module}/user-data.yaml.tftpl",
        true,
    );
}

// ---------------------------------------------------------------------------
// OCI: Terraform module, Resource Manager stack and schema
// ---------------------------------------------------------------------------

/// Ingress rules of an `oci_core_security_list`, including the dynamic block
/// that opens SSH to every configured range.
fn oci_ingress_rules(sl: &hcl::Block) -> BTreeSet<Rule> {
    fn rule(b: &hcl::Body, source: String) -> Rule {
        let (proto, opts) = match tf::text(tf::attr(b, "protocol")).as_str() {
            "6" => ("tcp", "tcp_options"),
            "17" => ("udp", "udp_options"),
            other => panic!("protocol {other}"),
        };
        let o = tf::blocks(b, opts)[0].body();
        assert_eq!(tf::text(tf::attr(o, "min")), tf::text(tf::attr(o, "max")));
        (
            proto.to_string(),
            tf::text(tf::attr(o, "min")).parse().unwrap(),
            source,
        )
    }
    let mut out = BTreeSet::new();
    for r in tf::blocks(sl.body(), "ingress_security_rules") {
        out.insert(rule(r.body(), tf::text(tf::attr(r.body(), "source"))));
    }
    for d in tf::blocks(sl.body(), "dynamic") {
        assert_eq!(d.labels()[0].as_str(), "ingress_security_rules");
        let ranges = tf::text(tf::attr(d.body(), "for_each"));
        let content = tf::blocks(d.body(), "content")[0].body();
        assert_eq!(
            tf::text(tf::attr(content, "source")),
            "ingress_security_rules.value"
        );
        out.insert(rule(content, ranges));
    }
    out
}

fn check_terraform_oci() {
    let dir = "terraform/oci";
    let main = tf::parse(&format!("{dir}/main.tf"));
    let vars = tf::parse(&format!("{dir}/variables.tf"));
    tf::parse(&format!("{dir}/versions.tf"));
    tf::parse(&format!("{dir}/outputs.tf"));
    let def = |v: &str| {
        tf::text(tf::attr(
            tf::labeled(&vars, "variable", &[v]).body(),
            "default",
        ))
    };

    // Both shapes, with the architecture and image names from the crate's mapping.
    let x86 = launcher_image(Platform::Oci, CpuArch::X86_64).unwrap();
    let arm = launcher_image(Platform::Oci, CpuArch::Arm64).unwrap();
    assert_eq!(x86.default_machine_type, "VM.Standard.E4.Flex");
    assert_eq!(arm.default_machine_type, "VM.Standard.A1.Flex");
    assert_eq!(def("shape"), x86.default_machine_type);
    let shape_cond = tf::text(tf::attr(
        tf::blocks(
            tf::labeled(&vars, "variable", &["shape"]).body(),
            "validation",
        )[0]
        .body(),
        "condition",
    ));
    assert!(
        shape_cond.contains(x86.default_machine_type)
            && shape_cond.contains(arm.default_machine_type)
    );
    let locals: String = tf::blocks(&main, "locals")
        .iter()
        .flat_map(|l| {
            l.body().attributes().map(|a| format!("{} = {}", a.key(), tf::text(a.expr())))
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(locals.contains(&format!("var.shape == \"{}\"", arm.default_machine_type)));
    assert!(locals.contains(x86.image_ref) && locals.contains(arm.image_ref));
    assert!(locals.contains("var.tls_extra_sans"));

    // Instance: shape config, preconditions (TLS and the A1 limits).
    let inst = tf::labeled(&main, "resource", &["oci_core_instance", "hub"]);
    assert_eq!(tf::text(tf::attr(inst.body(), "shape")), "var.shape");
    let shape_cfg = tf::blocks(inst.body(), "shape_config")[0].body();
    assert_eq!(tf::text(tf::attr(shape_cfg, "ocpus")), "var.ocpus");
    assert_tls_preconditions(inst);
    let pre: Vec<String> = tf::blocks(
        tf::blocks(inst.body(), "lifecycle")[0].body(),
        "precondition",
    )
    .iter()
    .map(|p| tf::text(tf::attr(p.body(), "condition")))
    .collect();
    assert!(
        pre.iter().any(|c| c.contains("local.is_arm")
            && c.contains("ocpus")
            && c.contains("memory_in_gbs"))
    );

    // Retained Block Volume, paravirtualized attachment at the device path the
    // guest's file system setup names.
    let vol = tf::labeled(&main, "resource", &["oci_core_volume", "data"]);
    assert!(
        prevent_destroy(vol),
        "data volume survives terraform destroy"
    );
    assert_eq!(def("data_volume_size_gb"), "100");
    let att = tf::labeled(&main, "resource", &["oci_core_volume_attachment", "data"]);
    assert_eq!(
        tf::text(tf::attr(att.body(), "attachment_type")),
        "paravirtualized"
    );
    assert_eq!(
        tf::text(tf::attr(att.body(), "device")),
        default_data_volume_device(Platform::Oci).unwrap()
    );
    assert!(names_created_volume(
        &main,
        tf::attr(att.body(), "volume_id"),
        "oci_core_volume.data"
    ));
    assert_eq!(
        tf::text(tf::attr(att.body(), "instance_id")),
        "oci_core_instance.hub.id"
    );
    let min_gb = tf::text(tf::attr(
        tf::blocks(
            tf::labeled(&vars, "variable", &["data_volume_size_gb"]).body(),
            "validation",
        )[0]
        .body(),
        "condition",
    ));
    assert!(min_gb.contains(">= 50"), "a Block Volume is at least 50 GB");

    // VCN, internet gateway with a default route, and the security list.
    tf::labeled(&main, "resource", &["oci_core_vcn", "hub"]);
    tf::labeled(&main, "resource", &["oci_core_internet_gateway", "hub"]);
    let rt = tf::labeled(&main, "resource", &["oci_core_route_table", "hub"]);
    assert_eq!(
        tf::text(tf::attr(
            tf::blocks(rt.body(), "route_rules")[0].body(),
            "destination"
        )),
        "0.0.0.0/0"
    );
    let sl = tf::labeled(&main, "resource", &["oci_core_security_list", "hub"]);
    assert_eq!(
        oci_ingress_rules(sl),
        expected_rules("var.ssh_source_ranges")
    );
    assert_required_variable(&vars, "compartment_ocid");
    assert_required_variable(&vars, "ssh_source_ranges");
    assert_required_variable(&vars, "ssh_public_key");
    assert_tls_variables(&vars);

    check_tftpl(
        dir,
        Platform::Oci,
        inst,
        "${path.module}/user-data.yaml.tftpl",
        true,
    );
}

fn check_oci_stack() {
    let main = tf::parse("oci/main.tf");
    let schema = yaml("oci/schema.yaml");
    let module_vars = tf::parse("terraform/oci/variables.tf");

    // The stack variables are the schema's variables, and every one of the
    // schema's is declared by the stack.
    let stack_vars: BTreeSet<String> = tf::blocks(&main, "variable")
        .iter()
        .map(|b| b.labels()[0].as_str().to_string())
        .collect();
    let schema_vars: BTreeSet<String> = schema["variables"]
        .as_mapping()
        .unwrap()
        .keys()
        .map(|k| k.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        stack_vars, schema_vars,
        "schema.yaml describes exactly the stack's variables"
    );
    // Each is placed in exactly one group.
    let grouped: Vec<String> = schema["variableGroups"]
        .as_sequence()
        .unwrap()
        .iter()
        .flat_map(|g| g["variables"].as_sequence().unwrap().iter().map(str_of))
        .map(|v| v.trim_start_matches("${").trim_end_matches('}').to_string())
        .collect();
    assert_eq!(
        grouped.iter().cloned().collect::<BTreeSet<_>>(),
        schema_vars
    );
    assert_eq!(
        grouped.len(),
        schema_vars.len(),
        "no variable is listed twice"
    );

    // The Console form: dropdowns for the compartment, the SSH key and the
    // shape (an enum of the two shapes), an optional public domain.
    let v = &schema["variables"];
    assert_eq!(
        str_of(&v["compartment_ocid"]["type"]),
        "oci:identity:compartment:id"
    );
    assert_eq!(
        str_of(&v["ssh_public_key"]["type"]),
        "oci:core:ssh:publickey"
    );
    assert_eq!(str_of(&v["shape"]["type"]), "enum");
    let shapes: Vec<String> =
        v["shape"]["enum"].as_sequence().unwrap().iter().map(str_of).collect();
    assert_eq!(shapes, ["VM.Standard.E4.Flex", "VM.Standard.A1.Flex"]);
    assert_eq!(
        str_of(&v["shape"]["default"]),
        launcher_image(Platform::Oci, CpuArch::X86_64).unwrap().default_machine_type
    );
    assert_eq!(v["public_domain"]["required"], Value::Bool(false));
    assert_eq!(str_of(&v["data_volume_size_gb"]["minimum"]), "50");
    // Restricted charsets in the form as in the module.
    for f in [
        "public_domain",
        "acme_email",
        "ssh_source_cidr",
        "tls_extra_sans",
        "image_ocid",
    ] {
        assert!(v[f]["pattern"].is_string(), "{f} has a pattern");
    }
    for f in [
        "compartment_ocid",
        "ssh_public_key",
        "ssh_source_cidr",
        "shape",
    ] {
        assert_eq!(v[f]["required"], Value::Bool(true), "{f} is required");
    }
    for o in ["public_ip", "hub_url", "data_volume"] {
        assert!(schema["outputs"].get(o).is_some());
        tf::labeled(&main, "output", &[o]);
    }

    // The stack instantiates the module that holds the resources, and passes
    // every variable of it that has no default.
    let module = tf::labeled(&main, "module", &["hub"]);
    assert_eq!(tf::text(tf::attr(module.body(), "source")), "./module");
    let passed: BTreeSet<String> =
        module.body().attributes().map(|a| a.key().to_string()).collect();
    for var in tf::blocks(&module_vars, "variable") {
        let name = var.labels()[0].as_str().to_string();
        if !tf::has_attr(var.body(), "default") {
            assert!(passed.contains(&name), "the stack passes {name}");
        }
    }
    for name in &passed {
        if name != "source" {
            tf::labeled(&module_vars, "variable", &[name]);
        }
    }
    assert!(tf::text(tf::attr(module.body(), "ssh_source_ranges")).contains("var.ssh_source_cidr"));
    tf::labeled(&main, "provider", &["oci"]);
}

// ---------------------------------------------------------------------------
// Hetzner Cloud and DigitalOcean (M5)
// ---------------------------------------------------------------------------

/// The ports every launcher opens, with Hetzner's and DigitalOcean's world
/// source covering IPv6 as well.
fn expected_rules_dual_stack(ssh_source: &str) -> BTreeSet<Rule> {
    let world = "0.0.0.0/0,::/0".to_string();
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

/// The shared discovery-and-mount service: the one script and unit the
/// launchers embed, the glob the provider links the volume under, and the
/// guard that keeps a volume with data from being formatted.
fn check_volume_mount_assets() {
    // The crate's constant is the file; the unit names the hub units it must
    // precede and is required by the ones that need the mount.
    assert_eq!(VOLUME_MOUNT_SCRIPT, read("common/ah-hub-volume-mount.sh"));
    let unit = read("common/ah-hub-volume-mount.service");
    for must in [
        "Before=ah-hub-first-boot.service",
        "ah-fleet-hub.service",
        "Type=oneshot",
        "ExecStart=/etc/ah/ah-hub-volume-mount.sh",
        "RequiredBy=ah-hub-first-boot.service ah-fleet-hub.service",
        "Environment=AH_DATA_VOLUME_GLOB=@VOLUME_GLOB@",
    ] {
        assert!(unit.contains(must), "unit lacks {must}");
    }
    // The unit is written outside /etc/systemd/system: NixOS keeps that
    // directory generated and read-only, so a write there fails and fails
    // cloud-init's first stage with it (observed booting the OSS Hub appliance,
    // nix/nixos-modules/tests/ah-oss-hub-appliance-boot-test.nix). The
    // directory below is on systemd's search path on Ubuntu and writable on
    // NixOS, where the image's own unit of the same name takes precedence.
    assert_eq!(
        VOLUME_MOUNT_UNIT_PATH,
        "/usr/local/lib/systemd/system/ah-hub-volume-mount.service"
    );
    assert_eq!(
        data_volume_discovery_glob(Platform::Hetzner),
        Some("/dev/disk/by-id/scsi-0HC_Volume_*")
    );
    assert_eq!(
        data_volume_discovery_glob(Platform::DigitalOcean),
        Some("/dev/disk/by-id/scsi-0DO_Volume_*")
    );
    for platform in [Platform::Hetzner, Platform::DigitalOcean] {
        assert!(volume_mount_unit(platform).unwrap().contains(&format!(
            "AH_DATA_VOLUME_GLOB={}",
            data_volume_discovery_glob(platform).unwrap()
        )));
    }

    // The script: formats exactly once, only on the "nothing found" status of
    // blkid, mounts nosuid/nodev at /var/lib/ah, and cannot be mistaken by the
    // Terraform template language.
    let s = VOLUME_MOUNT_SCRIPT;
    assert_eq!(s.matches("mkfs.ext4").count(), 1, "one place formats");
    let mkfs = s.find("mkfs.ext4").unwrap();
    let guard = s.find("if has_signature \"$device\"").expect("format guard");
    assert!(guard < mkfs, "the signature check precedes mkfs");
    assert!(s.contains("blkid --probe") && s.contains("2) return 1"));
    // The volume can be mounted by someone else while the script waits for the
    // device or formats it: on the NixOS appliance systemd mounts the `ah-data`
    // label as soon as it appears (observed booting the appliance: two stacked
    // mounts of one device). So the mount state is checked again after the wait
    // and again after the format, and never only at the start.
    let waited = s.find("device=$(wait_for_device)").expect("waits for the device");
    let formatted = s.find("mkfs.ext4").unwrap();
    let mount_point_check = "findmnt --noheadings --mountpoint \"$MOUNTPOINT\"";
    assert!(
        s[waited..formatted].contains(mount_point_check),
        "the mount point is checked again after the device appeared"
    );
    // Where systemd has a mount unit for the mount point (the NixOS image's
    // own mount of the label) the script asks it to mount instead of mounting
    // beside it: systemd starts that unit by itself when the label appears, and
    // two mounters stacked the volume twice (observed booting the appliance on
    // a blank Hetzner-style volume). A start of a unit is idempotent and
    // serialised with the automatic one; elsewhere (Ubuntu) there is no such
    // unit and the script mounts directly.
    assert!(
        s.contains("systemd-escape") && s.contains("systemctl start \"$unit\""),
        "the script defers to a systemd mount unit when there is one"
    );
    let last_mount = s.rfind("mount -o nosuid,nodev \"$device\" \"$MOUNTPOINT\"").unwrap();
    assert!(
        s[formatted..last_mount].contains(mount_point_check),
        "the mount point is checked again after formatting"
    );
    assert!(s.contains("-L \"$LABEL\"") && s.contains("LABEL=ah-data"));
    assert!(s.contains("MOUNTPOINT=/var/lib/ah") && s.contains("nosuid,nodev"));
    assert!(
        s.contains("more than one volume"),
        "an ambiguous match is fatal"
    );
    assert!(
        !s.contains("${") && !s.contains("%{"),
        "embeddable in .tftpl"
    );
    #[cfg(unix)]
    {
        for (what, args) in [
            (
                "bash",
                vec![
                    "-n",
                    "../../packaging/cloud-launchers/common/ah-hub-volume-mount.sh",
                ],
            ),
            (
                "bash",
                vec![
                    "-n",
                    "../../packaging/cloud-launchers/hetzner/launch-hcloud.sh",
                ],
            ),
            (
                "sh",
                vec![
                    "-n",
                    "../../packaging/cloud-launchers/digitalocean/motd/99-agent-harbor-hub",
                ],
            ),
            (
                "sh",
                vec![
                    "-n",
                    "../../packaging/cloud-launchers/digitalocean/motd/ah-hub-onboarding.sh",
                ],
            ),
        ] {
            let out = std::process::Command::new(what)
                .args(&args)
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .reliable_output()
                .unwrap_or_else(|e| panic!("run {what}: {e}"));
            assert!(
                out.status.success(),
                "{what} {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

/// `hetzner/cloud-init.yaml`: the portable bundle, with its `__AH_*__` markers
/// filled in, is the document the crate renders.
fn check_hetzner_cloud_init() {
    let text = read("hetzner/cloud-init.yaml");
    assert!(text.starts_with("#cloud-config\n"));
    let markers: BTreeSet<String> = text
        .split("__AH_")
        .skip(1)
        .filter_map(|p| p.split_once("__"))
        .map(|(n, _)| n.to_ascii_lowercase())
        .filter(|n| n.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
        .collect();
    let vars = tf_vars(&scenarios()[0], "ah-hub-1", CIDR);
    assert_eq!(
        markers,
        vars.keys().map(|k| k.to_string()).collect::<BTreeSet<_>>(),
        "markers == the module's template variables"
    );
    for p in scenarios() {
        let mut filled = text.clone();
        for (k, v) in tf_vars(&p, "ah-hub-1", CIDR) {
            filled = filled.replace(&format!("__AH_{}__", k.to_ascii_uppercase()), &v);
        }
        assert!(!filled.contains("__AH_VM"), "every marker is filled");
        assert_user_data_size(Platform::Hetzner, &filled);
        assert_same_cloud_config(Platform::Hetzner, &filled, &p);
    }
}

/// Run `launch-hcloud.sh --dry-run` (which runs no `hcloud` command: it only
/// validates and renders) and return its status, stdout, stderr and the
/// rendered user data.
#[cfg(unix)]
fn run_launch_script(args: &[&str]) -> (Option<i32>, String, String, Option<String>) {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("operator.pub");
    std::fs::write(&key, format!("{KEY}\n")).unwrap();
    let out_path = dir.path().join("user-data.yaml");
    let script = root().join("hetzner/launch-hcloud.sh");
    let output = std::process::Command::new("bash")
        .arg(&script)
        .arg("--dry-run")
        .arg("--ssh-key-file")
        .arg(&key)
        .arg("--user-data-out")
        .arg(&out_path)
        .args(args)
        .env_remove("HCLOUD_TOKEN")
        .reliable_output()
        .expect("run bash");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        std::fs::read_to_string(&out_path).ok(),
    )
}

fn check_launch_hcloud() {
    let script = read("hetzner/launch-hcloud.sh");
    assert!(script.starts_with("#!/usr/bin/env bash\n"));
    // The calls that create the resources, in dependency order, and none of
    // the options that would let hcloud format or mount the volume itself.
    let order = [
        "hcloud firewall create",
        "hcloud primary-ip create",
        "hcloud volume create",
        "hcloud server create",
    ];
    let pos: Vec<usize> = order
        .iter()
        .map(|c| script.find(c).unwrap_or_else(|| panic!("script lacks {c}")))
        .collect();
    assert!(pos.windows(2).all(|w| w[0] < w[1]), "creation order");
    // Comments may name the flags (the script explains why it omits them); only
    // an executable line may not pass them.
    let code: String = script
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!code.contains("--automount") && !code.contains("--format"));
    assert!(script.contains("--user-data-from-file") && script.contains("--primary-ipv4"));
    assert!(
        script.contains("--auto-delete=false"),
        "the address outlives the server"
    );
    assert!(
        !script.contains("hcloud volume delete \"$name-data\"\n"),
        "never deletes the volume"
    );
    for (arch, ty) in [(CpuArch::X86_64, "cpx21"), (CpuArch::Arm64, "cax21")] {
        let img = launcher_image(Platform::Hetzner, arch).unwrap();
        assert_eq!(img.default_machine_type, ty);
        assert!(script.contains(&format!("server_type={ty}")));
        assert!(script.contains(img.image_ref), "{}", img.image_ref);
    }
    for rule in [
        r#""port":"22""#,
        r#""port":"80""#,
        r#""port":"443""#,
        r#"{"direction":"in","protocol":"udp","port":"9443""#,
    ] {
        assert!(script.contains(rule), "firewall rule {rule}");
    }

    #[cfg(unix)]
    {
        // Dry run: the script's rendering is the crate's, for both scenarios
        // (the dry-run address is the documentation address 192.0.2.1).
        let mut p = params("ah-hub-1", TlsModeParam::Auto, "", "", &["192.0.2.1"]);
        let (code, stdout, stderr, ud) =
            run_launch_script(&["--name", "ah-hub-1", "--ssh-cidr", CIDR]);
        assert_eq!(code, Some(0), "{stderr}");
        assert!(stdout.contains("no hcloud command was run"), "{stdout}");
        assert_same_cloud_config(Platform::Hetzner, &ud.expect("user data written"), &p);

        p = params(
            "ah-hub-1",
            TlsModeParam::Acme,
            "ah.example.com",
            "ops@example.com",
            &["192.0.2.1", "hub.tailnet.example"],
        );
        let (code, _, stderr, ud) = run_launch_script(&[
            "--name",
            "ah-hub-1",
            "--ssh-cidr",
            CIDR,
            "--tls-mode",
            "acme",
            "--domain",
            "ah.example.com",
            "--acme-email",
            "ops@example.com",
            "--tls-san",
            "hub.tailnet.example",
        ]);
        assert_eq!(code, Some(0), "{stderr}");
        assert_same_cloud_config(Platform::Hetzner, &ud.unwrap(), &p);

        // The database backend flag reaches hub-launcher.env as the crate renders it.
        let p = with_database(
            params("ah-hub-1", TlsModeParam::Auto, "", "", &["192.0.2.1"]),
            "postgresql",
        );
        let (code, _, stderr, ud) = run_launch_script(&[
            "--name",
            "ah-hub-1",
            "--ssh-cidr",
            CIDR,
            "--database-backend",
            "postgresql",
        ]);
        assert_eq!(code, Some(0), "{stderr}");
        assert_same_cloud_config(Platform::Hetzner, &ud.unwrap(), &p);

        // Several SSH ranges become one JSON array.
        let (code, _, stderr, ud) =
            run_launch_script(&["--ssh-cidr", CIDR, "--ssh-cidr", "198.51.100.0/24"]);
        assert_eq!(code, Some(0), "{stderr}");
        let cc = parse_cc(&ud.unwrap());
        let payload: BootstrapPayload =
            serde_json::from_str(&cc.files[GUEST_BOOTSTRAP_JSON_PATH].2).unwrap();
        assert_eq!(
            payload.creator.ssh_from_cidrs,
            [CIDR.to_string(), "198.51.100.0/24".to_string()]
        );

        // What the module would refuse, or could inject, is refused (status 2)
        // before anything is created.
        for bad in [
            vec![],                                        // no SSH range: never open to the world
            vec!["--ssh-cidr", "10.0.0.0/8\"],\"x\":[\""], // JSON injection
            vec![
                "--ssh-cidr",
                CIDR,
                "--domain",
                "a.example\nAH_TLS_MODE=custom",
            ],
            vec!["--ssh-cidr", CIDR, "--domain", "ah.example.com"], // ACME without an email
            vec!["--ssh-cidr", CIDR, "--cert-file", "/etc/c.pem"],  // a lone certificate
            vec!["--ssh-cidr", CIDR, "--arch", "riscv"],
            vec!["--ssh-cidr", CIDR, "--name", "x y"],
            vec!["--ssh-cidr", CIDR, "--tls-san", "1.2.3.4,evil"],
            vec!["--ssh-cidr", CIDR, "--database-backend", "mysql"],
            vec!["--ssh-cidr", CIDR, "--database-backend", "Postgresql"],
            vec!["--ssh-cidr", CIDR, "--database-backend", ""],
        ] {
            let (code, _, stderr, ud) = run_launch_script(&bad);
            assert_eq!(code, Some(2), "{bad:?}: {stderr}");
            assert!(ud.is_none(), "{bad:?} wrote user data");
        }
    }
}

fn check_terraform_hetzner() {
    let dir = "terraform/hetzner";
    let main = tf::parse(&format!("{dir}/main.tf"));
    let vars = tf::parse(&format!("{dir}/variables.tf"));
    tf::parse(&format!("{dir}/versions.tf"));
    // `tofu validate` against single hcloud releases: hcloud_primary_ip.location
    // exists from 1.58, and assignee_type is required until 1.61 and optional
    // from 1.62, so 1.62.0 is the oldest provider the module (which omits
    // assignee_type) validates against; 1.54 to 1.61 refuse it.
    assert!(
        read(&format!("{dir}/versions.tf")).contains("version = \">= 1.62.0\""),
        "hcloud provider minimum is the oldest release the module validates against"
    );
    tf::parse(&format!("{dir}/outputs.tf"));
    let def = |v: &str| {
        tf::text(tf::attr(
            tf::labeled(&vars, "variable", &[v]).body(),
            "default",
        ))
    };

    // Both server types, with architecture and image selectors from the
    // crate's mapping.
    let x86 = launcher_image(Platform::Hetzner, CpuArch::X86_64).unwrap();
    let arm = launcher_image(Platform::Hetzner, CpuArch::Arm64).unwrap();
    assert_eq!(
        (x86.default_machine_type, arm.default_machine_type),
        ("cpx21", "cax21")
    );
    assert_eq!(def("server_type"), x86.default_machine_type);
    let cond = tf::text(tf::attr(
        tf::blocks(
            tf::labeled(&vars, "variable", &["server_type"]).body(),
            "validation",
        )[0]
        .body(),
        "condition",
    ));
    assert!(cond.contains("cpx21") && cond.contains("cax21"));
    let locals: String = tf::blocks(&main, "locals")
        .iter()
        .flat_map(|l| {
            l.body().attributes().map(|a| format!("{} = {}", a.key(), tf::text(a.expr())))
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(locals.contains(&format!(
        "var.server_type == \"{}\"",
        arm.default_machine_type
    )));
    assert!(locals.contains(x86.image_ref) && locals.contains(arm.image_ref));
    assert!(
        locals.contains("hcloud_primary_ip.hub.ip_address")
            && locals.contains("var.tls_extra_sans")
    );
    assert!(locals.contains("\"arm\"") && locals.contains("\"x86\""));

    // Server: firewall, the pre-created primary IPv4, the TLS preconditions.
    let inst = tf::labeled(&main, "resource", &["hcloud_server", "hub"]);
    assert_eq!(
        tf::text(tf::attr(inst.body(), "server_type")),
        "var.server_type"
    );
    assert!(tf::text(tf::attr(inst.body(), "firewall_ids")).contains("hcloud_firewall.hub.id"));
    let net = tf::blocks(inst.body(), "public_net")[0].body();
    assert_eq!(tf::text(tf::attr(net, "ipv4")), "hcloud_primary_ip.hub.id");
    assert_tls_preconditions(inst);
    let ip = tf::labeled(&main, "resource", &["hcloud_primary_ip", "hub"]);
    assert_eq!(tf::text(tf::attr(ip.body(), "auto_delete")), "false");
    // `tofu validate` with the current hcloud provider warns that
    // assignee_type is unused: it is only meaningful together with
    // assignee_id, which this module never sets (the server takes the address
    // through public_net).
    assert!(
        !tf::has_attr(ip.body(), "assignee_type"),
        "hcloud_primary_ip must not set the unused assignee_type"
    );

    // Retained Volume, attached without automount, and not formatted by
    // Hetzner (the guest service formats it only when blank).
    let vol = tf::labeled(&main, "resource", &["hcloud_volume", "data"]);
    assert!(
        prevent_destroy(vol),
        "data volume survives terraform destroy"
    );
    assert!(
        !tf::has_attr(vol.body(), "format"),
        "formatting is the guest's, when blank"
    );
    assert!(!tf::has_attr(vol.body(), "automount"));
    assert_eq!(def("data_volume_size_gb"), "100");
    let att = tf::labeled(&main, "resource", &["hcloud_volume_attachment", "data"]);
    assert_eq!(tf::text(tf::attr(att.body(), "automount")), "false");
    assert!(names_created_volume(
        &main,
        tf::attr(att.body(), "volume_id"),
        "hcloud_volume.data"
    ));
    assert_eq!(
        tf::text(tf::attr(att.body(), "server_id")),
        "hcloud_server.hub.id"
    );

    // Firewall.
    let fw = tf::labeled(&main, "resource", &["hcloud_firewall", "hub"]);
    let rules: BTreeSet<Rule> = tf::blocks(fw.body(), "rule")
        .into_iter()
        .map(|r| {
            let b = r.body();
            assert_eq!(tf::text(tf::attr(b, "direction")), "in");
            let src = tf::text(tf::attr(b, "source_ips"));
            let src = if src == "var.ssh_source_ranges" {
                src
            } else {
                tf::strings(tf::attr(b, "source_ips")).join(",")
            };
            (
                tf::text(tf::attr(b, "protocol")),
                tf::text(tf::attr(b, "port")).parse().unwrap(),
                src,
            )
        })
        .collect();
    assert_eq!(rules, expected_rules_dual_stack("var.ssh_source_ranges"));
    assert_required_variable(&vars, "ssh_source_ranges");
    assert_required_variable(&vars, "ssh_public_key");
    assert_tls_variables(&vars);

    check_tftpl(
        dir,
        Platform::Hetzner,
        inst,
        "${path.module}/user-data.yaml.tftpl",
        false,
    );
}

fn check_terraform_digitalocean() {
    let dir = "terraform/digitalocean";
    let main = tf::parse(&format!("{dir}/main.tf"));
    let vars = tf::parse(&format!("{dir}/variables.tf"));
    tf::parse(&format!("{dir}/versions.tf"));
    tf::parse(&format!("{dir}/outputs.tf"));
    let def = |v: &str| {
        tf::text(tf::attr(
            tf::labeled(&vars, "variable", &[v]).body(),
            "default",
        ))
    };

    let x86 = launcher_image(Platform::DigitalOcean, CpuArch::X86_64).unwrap();
    assert!(
        launcher_image(Platform::DigitalOcean, CpuArch::Arm64).is_none(),
        "Droplets have no Arm sizes"
    );
    assert_eq!(def("size"), x86.default_machine_type);
    assert_eq!(def("image"), x86.image_ref);
    assert_eq!(def("data_volume_size_gb"), "100");

    // Droplet: the volume is attached at creation, the reserved IP leads the
    // certificate's addresses.
    let inst = tf::labeled(&main, "resource", &["digitalocean_droplet", "hub"]);
    assert!(names_created_volume(
        &main,
        tf::attr(inst.body(), "volume_ids"),
        "digitalocean_volume.data"
    ));
    assert_tls_preconditions(inst);
    let locals = tf::blocks(&main, "locals")[0].body();
    let sans = tf::text(tf::attr(locals, "tls_sans"));
    assert!(
        sans.contains("digitalocean_reserved_ip.hub.ip_address")
            && sans.contains("var.tls_extra_sans")
    );
    let assign = tf::labeled(
        &main,
        "resource",
        &["digitalocean_reserved_ip_assignment", "hub"],
    );
    assert_eq!(
        tf::text(tf::attr(assign.body(), "droplet_id")),
        "digitalocean_droplet.hub.id"
    );

    // Retained Block Storage volume, no initial file system.
    let vol = tf::labeled(&main, "resource", &["digitalocean_volume", "data"]);
    assert!(
        prevent_destroy(vol),
        "data volume survives terraform destroy"
    );
    assert!(!tf::has_attr(vol.body(), "initial_filesystem_type"));
    assert_eq!(
        tf::text(tf::attr(vol.body(), "size")),
        "var.data_volume_size_gb"
    );

    // Cloud Firewall: the same ports as every launcher, and explicit outbound
    // rules (DigitalOcean denies outbound traffic no rule allows).
    let fw = tf::labeled(&main, "resource", &["digitalocean_firewall", "hub"]);
    let inbound = firewall_rules_hcl_do(fw);
    assert_eq!(inbound, expected_rules_dual_stack("var.ssh_source_ranges"));
    assert!(tf::blocks(fw.body(), "outbound_rule").len() >= 2);
    assert_required_variable(&vars, "ssh_source_ranges");
    assert_required_variable(&vars, "ssh_public_key");
    assert_tls_variables(&vars);

    check_tftpl(
        dir,
        Platform::DigitalOcean,
        inst,
        "${path.module}/user-data.yaml.tftpl",
        false,
    );
}

fn firewall_rules_hcl_do(fw: &hcl::Block) -> BTreeSet<Rule> {
    tf::blocks(fw.body(), "inbound_rule")
        .into_iter()
        .map(|r| {
            let b = r.body();
            let src = tf::text(tf::attr(b, "source_addresses"));
            let src = if src == "var.ssh_source_ranges" {
                src
            } else {
                tf::strings(tf::attr(b, "source_addresses")).join(",")
            };
            (
                tf::text(tf::attr(b, "protocol")),
                tf::text(tf::attr(b, "port_range")).parse().unwrap(),
                src,
            )
        })
        .collect()
}

/// `digitalocean/packer.pkr.hcl` and the SSH onboarding it installs.
fn check_digitalocean_image() {
    let packer = tf::parse("digitalocean/packer.pkr.hcl");
    let x86 = launcher_image(Platform::DigitalOcean, CpuArch::X86_64).unwrap();
    let var_default = |v: &str| {
        tf::text(tf::attr(
            tf::labeled(&packer, "variable", &[v]).body(),
            "default",
        ))
    };
    assert_eq!(var_default("size"), x86.default_machine_type);
    // An image is built from a release on purpose: no default package.
    assert_required_variable(&packer, "hub_package_url");
    assert_required_variable(&packer, "hub_package_sha256");
    assert!(
        tf::text(tf::attr(
            tf::labeled(&packer, "variable", &["do_token"]).body(),
            "sensitive"
        )) == "true"
    );
    let source = tf::labeled(&packer, "source", &["digitalocean", "oss_hub"]);
    assert!(tf::text(tf::attr(source.body(), "snapshot_name")).contains(x86.image_ref));
    assert_eq!(
        tf::blocks(
            tf::labeled(&packer, "packer", &[]).body(),
            "required_plugins"
        )
        .len(),
        1
    );

    let build = tf::blocks(&packer, "build")[0];
    let provisioners = tf::blocks(build.body(), "provisioner");
    let files: Vec<String> = provisioners
        .iter()
        .filter(|p| p.labels()[0].as_str() == "file")
        .map(|p| tf::text(tf::attr(p.body(), "source")))
        .collect();
    for (src, dest) in [
        (
            "common/ah-hub-volume-mount.sh",
            "/tmp/ah-hub-volume-mount.sh",
        ),
        (
            "common/ah-hub-volume-mount.service",
            "/tmp/ah-hub-volume-mount.service",
        ),
        ("motd/99-agent-harbor-hub", "/tmp/99-agent-harbor-hub"),
        ("motd/ah-hub-onboarding.sh", "/tmp/ah-hub-onboarding.sh"),
    ] {
        assert!(
            files.iter().any(|f| f.contains(src)),
            "packer uploads {src}"
        );
        let rel = if src.starts_with("common") {
            src.to_string()
        } else {
            format!("digitalocean/{src}")
        };
        assert!(root().join(&rel).is_file(), "{rel} exists");
        assert!(provisioners.iter().any(|p| p.labels()[0].as_str() == "file"
            && tf::text(tf::attr(p.body(), "destination")) == dest));
    }
    let shell = provisioners
        .iter()
        .find(|p| p.labels()[0].as_str() == "shell")
        .expect("shell provisioner");
    let inline = tf::strings(tf::attr(shell.body(), "inline")).join("\n");
    for must in [
        "sha256sum -c",
        "systemctl enable ah-hub-volume-mount.service",
        "/etc/update-motd.d/99-agent-harbor-hub",
        "/etc/profile.d/ah-hub-onboarding.sh",
        "cloud-init clean",
        // The image's unit is the one the launchers embed, with this glob.
        data_volume_discovery_glob(Platform::DigitalOcean).unwrap(),
        "@VOLUME_GLOB@",
    ] {
        assert!(inline.contains(must), "image build lacks {must}");
    }

    // The interactive SSH MOTD tells the operator how to claim the hub.
    let motd = read("digitalocean/motd/99-agent-harbor-hub");
    for must in [
        "sudo ah server bootstrap-token",
        "ah login --server https://",
        "--bootstrap-token",
        "/var/lib/ah/bootstrap/redeemed.marker",
        "mountpoint -q /var/lib/ah",
        "/etc/ah/hub-tls.env",
    ] {
        assert!(motd.contains(must), "MOTD lacks {must}");
    }
    assert!(
        !motd.contains("source ") && !motd.contains(". /etc"),
        "env files are data, never sourced"
    );
    let onboarding = read("digitalocean/motd/ah-hub-onboarding.sh");
    assert!(
        onboarding.contains("[ -t 0 ]") && onboarding.contains("sudo ah server bootstrap-token")
    );
    assert!(read("digitalocean/README.md").contains("doctl compute droplet create"));
}

// ---------------------------------------------------------------------------
// The required test, and the properties of the parameter mapping it relies on
// ---------------------------------------------------------------------------

#[test]
fn test_aws_and_gcp_cloud_launcher_templates_validate() {
    check_cloudformation();
    check_terraform_aws();
    check_terraform_gcp();
    check_gcp_deployment_manager_replaced();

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

#[test]
fn test_azure_and_oci_cloud_launcher_templates_validate() {
    check_azure_arm();
    check_terraform_azure();
    check_oci_stack();
    check_terraform_oci();

    // First-boot payloads render for both platforms in their carrier (base64
    // customData / user_data), well under the ceiling.
    let p = &scenarios()[1];
    for platform in [Platform::Azure, Platform::Oci] {
        match render_launcher_user_data(platform, p).unwrap() {
            RenderedBootstrap::UserData { bytes, kind } => {
                assert_eq!(kind, UserDataKind::Base64);
                assert!(
                    bytes.len() < 4 * 1024,
                    "{} UserData is {} bytes",
                    platform.id(),
                    bytes.len()
                );
                let raw = base64_decode(std::str::from_utf8(&bytes).unwrap()).unwrap();
                assert!(raw.starts_with(b"#cloud-config\n"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[test]
fn test_hetzner_and_digitalocean_cloud_launcher_templates_validate() {
    check_volume_mount_assets();
    check_hetzner_cloud_init();
    check_launch_hcloud();
    check_terraform_hetzner();
    check_digitalocean_image();
    check_terraform_digitalocean();

    // First-boot payloads render for both platforms as plain UTF-8 (the carrier
    // of both clouds), under their ceilings, and enroll with the only method
    // those platforms support. The volume is mounted by the discovery unit, not
    // by cloud-init's fs_setup.
    let p = &scenarios()[1];
    for platform in [Platform::Hetzner, Platform::DigitalOcean] {
        match render_launcher_user_data(platform, p).unwrap() {
            RenderedBootstrap::UserData { bytes, kind } => {
                assert_eq!(kind, UserDataKind::Utf8);
                let text = String::from_utf8(bytes).unwrap();
                assert!(text.starts_with("#cloud-config\n"));
                assert!(text.len() < spec_for(platform).max_user_data_bytes as usize);
                assert_user_data_size(platform, &text);
                // (the script embeds a comment naming fs_setup; the key must be absent)
                assert!(!text.contains("\nfs_setup:"));
                assert!(text.contains("ah-hub-volume-mount.service"));
            }
            other => panic!("unexpected {other:?}"),
        }
        let payload = p.bootstrap_payload(platform).unwrap();
        assert!(spec_for(platform).enrollment_methods.contains(&payload.enrollment.method));
    }
}

// ---------------------------------------------------------------------------
// The `database_backend` launcher parameter (decision (A), stage 4b): the
// name each provider's template gives it, its allowed values and default, and
// the line it writes into hub-launcher.env.
// ---------------------------------------------------------------------------

/// The sizing statement every parameter description and the guide carry. The
/// PostgreSQL settings of the hub module assume a host with 8 GiB or more.
const DATABASE_SIZING_NOTE: &str = "at least 8 GiB of RAM";

/// The value list a `contains([...], var.x)` or `@allowed` or `AllowedValues`
/// carries must be exactly the crate's.
fn assert_allowed_values(found: &BTreeSet<String>, what: &str) {
    assert_eq!(
        found,
        &DATABASE_BACKENDS.iter().map(|v| v.to_string()).collect::<BTreeSet<_>>(),
        "{what} allows exactly the crate's database backends"
    );
}

/// The quoted words of `text`, in either quote style.
fn quoted_words(text: &str) -> BTreeSet<String> {
    text.split(['"', '\''])
        .skip(1)
        .step_by(2)
        .filter(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_lowercase()))
        .map(str::to_string)
        .collect()
}

/// A Terraform `variable "database_backend"`: default `sqlite`, validation
/// restricted to the two values, description with the sizing note.
fn assert_tf_database_variable(body: &hcl::Body, what: &str) {
    let var = tf::labeled(body, "variable", &["database_backend"]);
    assert_eq!(
        tf::text(tf::attr(var.body(), "default")),
        DATABASE_BACKEND_DEFAULT,
        "{what}: default"
    );
    assert_eq!(DATABASE_BACKEND_DEFAULT, "sqlite");
    let validations = tf::blocks(var.body(), "validation");
    assert_eq!(validations.len(), 1, "{what}: one validation block");
    let cond = tf::text(tf::attr(validations[0].body(), "condition"));
    assert!(cond.contains("var.database_backend"), "{what}: {cond}");
    assert_allowed_values(&quoted_words(&cond), &format!("{what} validation"));
    let msg = tf::text(tf::attr(validations[0].body(), "error_message"));
    assert!(
        msg.contains("database_backend"),
        "{what}: the error names the variable"
    );
    let desc = tf::text(tf::attr(var.body(), "description"));
    assert!(desc.contains("AH_DATABASE_BACKEND"), "{what}: {desc}");
    assert!(
        desc.contains(DATABASE_SIZING_NOTE),
        "{what}: sizing note in {desc}"
    );
}

#[test]
fn test_cloud_launcher_database_backend_parameter_is_named_and_restricted_in_every_template() {
    // Terraform: the six modules call it `database_backend`, hand it to the
    // first-boot template, and the template writes it as AH_DATABASE_BACKEND.
    for provider in ["aws", "gcp", "azure", "oci", "hetzner", "digitalocean"] {
        let vars = tf::parse(&format!("terraform/{provider}/variables.tf"));
        assert_tf_database_variable(&vars, &format!("terraform/{provider}"));
        assert!(
            read(&format!("terraform/{provider}/main.tf"))
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .contains("database_backend = var.database_backend"),
            "terraform/{provider}/main.tf passes database_backend to the document"
        );
        let tpl = read(&format!("terraform/{provider}/user-data.yaml.tftpl"));
        assert!(
            tpl.contains("      AH_DATABASE_BACKEND=${database_backend}\n"),
            "terraform/{provider}: the document writes AH_DATABASE_BACKEND"
        );
    }
    // The OCI Resource Manager stack: the root variable, the schema's enum
    // with its default and the pass-through to the module.
    let oci_main = tf::parse("oci/main.tf");
    assert_tf_database_variable(&oci_main, "oci stack");
    let schema = yaml("oci/schema.yaml");
    let v = &schema["variables"]["database_backend"];
    assert_eq!(str_of(&v["type"]), "enum");
    let values: BTreeSet<String> = v["enum"].as_sequence().unwrap().iter().map(str_of).collect();
    assert_allowed_values(&values, "oci/schema.yaml");
    assert_eq!(str_of(&v["default"]), DATABASE_BACKEND_DEFAULT);
    assert!(str_of(&v["description"]).contains(DATABASE_SIZING_NOTE));
    assert!(
        schema["variableGroups"].as_sequence().unwrap().iter().any(|g| g["variables"]
            .as_sequence()
            .unwrap()
            .iter()
            .any(|x| str_of(x) == "${database_backend}")),
        "the schema places database_backend in a group"
    );
    let module = tf::labeled(&oci_main, "module", &["hub"]);
    assert_eq!(
        tf::text(tf::attr(module.body(), "database_backend")),
        "var.database_backend",
        "the stack passes the variable to the module"
    );

    // CloudFormation: DatabaseBackend with AllowedValues and Default.
    let cfn = yaml("aws/cloudformation.yaml");
    let p = at(&cfn, "Parameters.DatabaseBackend");
    assert_eq!(str_of(&p["Type"]), "String");
    assert_eq!(str_of(&p["Default"]), DATABASE_BACKEND_DEFAULT);
    let allowed: BTreeSet<String> =
        p["AllowedValues"].as_sequence().unwrap().iter().map(str_of).collect();
    assert_allowed_values(&allowed, "CloudFormation AllowedValues");
    assert!(str_of(&p["Description"]).contains(DATABASE_SIZING_NOTE));
    assert!(
        yaml_contains_str(
            at(
                &cfn,
                "Metadata.AWS::CloudFormation::Interface.ParameterGroups"
            ),
            "DatabaseBackend"
        ),
        "the console groups DatabaseBackend"
    );
    assert!(
        read("aws/cloudformation.yaml").contains("AH_DATABASE_BACKEND=${DatabaseBackend}"),
        "the document writes AH_DATABASE_BACKEND"
    );

    // Bicep and the ARM template it compiles to: `databaseBackend`.
    let bicep = read("azure/main.bicep");
    let head = &bicep[..bicep.find("param databaseBackend ").expect("main.bicep declares it")];
    let allowed_list = head.rsplit("@allowed([").next().unwrap().split("])").next().unwrap();
    assert_allowed_values(&quoted_words(allowed_list), "main.bicep @allowed");
    assert!(
        bicep.contains(&format!(
            "param databaseBackend string = '{DATABASE_BACKEND_DEFAULT}'"
        )),
        "main.bicep default"
    );
    assert!(bicep.contains("      AH_DATABASE_BACKEND=@@DATABASE_BACKEND@@\n"));
    let arm = json("azure/azuredeploy.json");
    let ap = &arm["parameters"]["databaseBackend"];
    assert_eq!(ap["type"], "string");
    assert_eq!(ap["defaultValue"], DATABASE_BACKEND_DEFAULT);
    let allowed: BTreeSet<String> = ap["allowedValues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_allowed_values(&allowed, "azuredeploy.json allowedValues");
    assert!(
        head.rsplit("@description('").next().unwrap().contains(DATABASE_SIZING_NOTE),
        "the Bicep description carries the sizing note"
    );
    assert!(ap["metadata"]["description"].as_str().unwrap().contains(DATABASE_SIZING_NOTE));

    // The portable Hetzner bundle and its launch script.
    let init = read("hetzner/cloud-init.yaml");
    assert!(init.contains("      AH_DATABASE_BACKEND=__AH_DATABASE_BACKEND__\n"));
    assert!(
        init.contains("sqlite | postgresql"),
        "the bundle documents the values"
    );
    let script = read("hetzner/launch-hcloud.sh");
    assert!(
        script.contains("--database-backend"),
        "the script has the flag"
    );
    assert!(
        script.contains("database_backend=sqlite"),
        "the script defaults to sqlite"
    );
    assert!(
        script.contains(DATABASE_SIZING_NOTE),
        "the usage text carries the sizing note"
    );
}

/// Whether any string inside `v` equals `needle`.
fn yaml_contains_str(v: &Value, needle: &str) -> bool {
    match v {
        Value::String(s) => s == needle,
        Value::Sequence(a) => a.iter().any(|x| yaml_contains_str(x, needle)),
        Value::Mapping(m) => m.values().any(|x| yaml_contains_str(x, needle)),
        _ => false,
    }
}

/// `LauncherParams::validate` refuses every value but the two, naming the
/// parameter, before any instance exists.
#[test]
fn launcher_database_backend_other_than_the_two_values_is_refused_up_front() {
    let default = params("ah-hub-1", TlsModeParam::InternalCa, "", "", &[PUBLIC_IP]);
    assert_eq!(default.database_backend, "sqlite", "the default backend");
    for ok in DATABASE_BACKENDS {
        with_database(default.clone(), ok).validate().unwrap();
    }
    assert_eq!(DATABASE_BACKENDS, ["sqlite", "postgresql"]);
    for bad in [
        "",
        "mysql",
        "postgres",
        "SQLite",
        "Postgresql",
        " sqlite",
        "sqlite ",
        "sqlite\nAH_TLS_MODE=custom",
        "sqlite,postgresql",
        "postgresql\r",
    ] {
        let p = with_database(default.clone(), bad);
        match p.validate() {
            Err(LauncherError::BadValue { field, reason }) => {
                assert_eq!(field, "database_backend", "{bad:?}");
                assert!(
                    reason.contains("sqlite") && reason.contains("postgresql"),
                    "{reason}"
                );
            }
            other => panic!("{bad:?} must be refused naming database_backend, got {other:?}"),
        }
        let err = render_launcher_cloud_config(Platform::Aws, &p).unwrap_err().to_string();
        assert!(err.contains("database_backend"), "{err}");
    }
}

/// The strict `hub-launcher.env` grammar of the image's selector
/// (`crates/ah-cli/src/server/hub_selection.rs`, `parse_launcher_env`): blank
/// lines and `#` lines are ignored; every other line is `KEY=value`, no
/// quoting, no `export`, no whitespace around `=`; a duplicate key or a key
/// outside the six is a refusal. `ah-cloud-bootstrap` cannot depend on
/// `ah-cli` without a Cargo change, so the selector's grammar is restated
/// here and its source is read to prove the restatement names the same key
/// and the same values.
fn strict_launcher_env(text: &str) -> BTreeMap<String, String> {
    const KEYS: [&str; 6] = [
        "AH_ACME_EMAIL",
        "AH_DATABASE_BACKEND",
        "AH_PUBLIC_DOMAIN",
        "AH_TLS_CUSTOM_CERT_FILE",
        "AH_TLS_CUSTOM_KEY_FILE",
        "AH_TLS_MODE",
    ];
    let mut out = BTreeMap::new();
    for line in text.split('\n') {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) =
            line.split_once('=').unwrap_or_else(|| panic!("not KEY=value: {line:?}"));
        assert!(
            key.chars().next().is_some_and(|c| c.is_ascii_uppercase() || c == '_')
                && key.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
            "malformed key in {line:?}"
        );
        assert!(
            KEYS.contains(&key),
            "{key} is not a key of the selection contract"
        );
        assert!(
            !value.starts_with(char::is_whitespace) && !value.contains(['"', '\'', '`', '$']),
            "quoting or whitespace in {line:?}"
        );
        assert!(
            out.insert(key.to_string(), value.to_string()).is_none(),
            "duplicate {key}"
        );
    }
    out
}

#[test]
fn launcher_env_carries_the_database_backend_in_the_selectors_strict_grammar() {
    let selector = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ah-cli/src/server/hub_selection.rs"),
    )
    .expect("read the selector's source");
    assert!(selector.contains("const KEY_DATABASE: &str = \"AH_DATABASE_BACKEND\";"));
    for v in DATABASE_BACKENDS {
        assert!(
            selector.contains(&format!("Some(\"{v}\")")),
            "the selector accepts {v}"
        );
    }
    for v in DATABASE_BACKENDS {
        let p = with_database(
            params("ah-hub-1", TlsModeParam::Auto, "", "", &[PUBLIC_IP]),
            v,
        );
        let env = p.launcher_env();
        assert_eq!(
            env.lines().filter(|l| *l == format!("AH_DATABASE_BACKEND={v}")).count(),
            1,
            "exactly one AH_DATABASE_BACKEND line: {env}"
        );
        assert!(env.ends_with('\n'));
        let parsed = strict_launcher_env(&env);
        assert_eq!(parsed["AH_DATABASE_BACKEND"], v);
        // The five TLS keys stay, always present.
        assert_eq!(parsed.len(), 6, "{env}");
        // And the document the crate renders puts the same file on disk.
        let doc = render_launcher_cloud_config(Platform::Gcp, &p).unwrap();
        let on_disk = parse_cc(&doc).files[HUB_LAUNCHER_ENV_PATH].2.clone();
        assert_eq!(strict_launcher_env(&on_disk)["AH_DATABASE_BACKEND"], v);
    }
    // The default is sqlite.
    let d = LauncherParams::new("ah-hub-1", KEY);
    assert!(d.launcher_env().contains("AH_DATABASE_BACKEND=sqlite\n"));
}

/// The provider constraint of every Terraform module and the oldest release
/// `tofu validate` accepted it against (`validate-offline.sh
/// --minimum-providers`, run 2026-11-21: each module validated with its
/// provider pinned to exactly this minimum). Lowering a constraint, adding a
/// provider or changing the floor without re-running that command and updating
/// this table fails the test below, so an unvalidated minimum cannot slip in.
const PROVIDER_MINIMUMS: &[(&str, &str, &str)] = &[
    ("aws", "hashicorp/aws", ">= 5.0"),
    ("gcp", "hashicorp/google", ">= 5.0"),
    ("azure", "hashicorp/azurerm", ">= 4.0"),
    ("oci", "oracle/oci", ">= 6.0"),
    ("hetzner", "hetznercloud/hcloud", ">= 1.62.0"),
    ("digitalocean", "digitalocean/digitalocean", ">= 2.40"),
];

#[test]
fn test_cloud_launcher_provider_minimums_are_the_validated_ones() {
    for cloud in ["aws", "gcp", "azure", "oci", "hetzner", "digitalocean"] {
        let body = tf::parse(&format!("terraform/{cloud}/versions.tf"));
        let terraform = tf::blocks(&body, "terraform");
        assert_eq!(terraform.len(), 1, "{cloud}: one terraform block");
        let required = tf::blocks(terraform[0].body(), "required_providers");
        assert_eq!(required.len(), 1, "{cloud}: one required_providers block");
        let mut declared = BTreeMap::new();
        for attr in required[0].body().attributes() {
            let hcl::Expression::Object(fields) = attr.expr() else {
                panic!("{cloud}: provider {} is not an object", attr.key());
            };
            let field = |name: &str| {
                fields
                    .iter()
                    .find(|(k, _)| tf::key_text(k) == name)
                    .map(|(_, v)| tf::text(v))
                    .unwrap_or_else(|| panic!("{cloud}: provider {} has no {name}", attr.key()))
            };
            declared.insert(field("source"), field("version"));
        }
        let recorded: BTreeMap<String, String> = PROVIDER_MINIMUMS
            .iter()
            .filter(|(c, _, _)| *c == cloud)
            .map(|(_, source, constraint)| (source.to_string(), constraint.to_string()))
            .collect();
        assert_eq!(
            declared, recorded,
            "{cloud}: the declared provider constraints differ from the minimums validated with \
             `validate-offline.sh --minimum-providers`; re-run it, then update PROVIDER_MINIMUMS"
        );
    }
}

/// The command lines of a file as logical lines (backslash continuations
/// joined). Comment lines are skipped unless `comments`, in which case their
/// leading `#` is dropped (a command quoted in a YAML header comment).
fn logical_lines(text: &str, comments: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for raw in text.lines() {
        let mut line = raw.trim();
        if line.starts_with('#') {
            if !comments {
                continue;
            }
            line = line.trim_start_matches('#').trim();
        }
        match line.strip_suffix('\\') {
            Some(head) => {
                cur.push_str(head);
                cur.push(' ');
            }
            None => {
                cur.push_str(line);
                out.push(std::mem::take(&mut cur));
            }
        }
    }
    out
}

/// The `--flag` names (without `=value`) used on a command line.
fn flag_names(line: &str) -> BTreeSet<String> {
    line.split_whitespace()
        .filter_map(|w| w.strip_prefix("--"))
        .map(|f| f.split('=').next().unwrap().trim_end_matches(['"', '\'', ')']).to_string())
        .collect()
}

/// Every provider-CLI command line of the launcher files, with the exact set of
/// flags it passes. Each was checked on 2026-11-21 against the real CLI's
/// `--help` AND by running the command with a closed endpoint or no credentials
/// (the CLI parses and validates its arguments first; a bad flag fails at that
/// stage, a good command reaches the network or the login), with these builds:
/// hcloud 1.70.2, hcloud-upload-image 1.5.0, doctl 1.125.1, aws-cli 2.27.2 and
/// 1.44.21, Google Cloud SDK 565.0.0, azure-cli 2.72.0, oci-cli 3.55.0. A later
/// edit that renames, drops or adds a flag fails here until it is re-checked.
/// (file, quoted in comments?, command prefix, flags)
const CLI_COMMANDS: &[(&str, bool, &str, &[&str])] = &[
    (
        "hetzner/launch-hcloud.sh",
        false,
        "hcloud firewall create",
        &["name", "rules-file", "label"],
    ),
    // No assignee-type: the flag is absent before hcloud 1.62, ignored with
    // --location, and its default is deprecated from 1.64.
    (
        "hetzner/launch-hcloud.sh",
        false,
        "hcloud primary-ip create",
        &["name", "type", "location", "auto-delete", "label"],
    ),
    (
        "hetzner/launch-hcloud.sh",
        false,
        "hcloud primary-ip describe",
        &["output"],
    ),
    (
        "hetzner/launch-hcloud.sh",
        false,
        "hcloud image list",
        &["type", "selector", "architecture", "sort", "output"],
    ),
    (
        "hetzner/launch-hcloud.sh",
        false,
        "hcloud volume create",
        &["name", "size", "location", "label"],
    ),
    (
        "hetzner/launch-hcloud.sh",
        false,
        "hcloud server create",
        &[
            "name",
            "type",
            "image",
            "location",
            "firewall",
            "primary-ipv4",
            "volume",
            "user-data-from-file",
            "label",
        ],
    ),
    (
        "hetzner/launch-hcloud.sh",
        false,
        "hcloud volume delete",
        &[],
    ),
    // The AWS route (decision 2026-11-23): coldsnap uploads the raw disk through
    // the EBS direct APIs (coldsnap 0.10.0 `upload --help`), then register-image
    // makes the AMI (aws-cli 2.34.24 `ec2 register-image help`): UEFI, HVM, ENA
    // and IMDSv2 are the flags the Nitro appliance needs. `s3 cp` and
    // `import-image` are the x86_64-only fallback.
    (
        "release/publish-images.sh",
        false,
        "coldsnap upload",
        &["wait", "description"],
    ),
    (
        "release/publish-images.sh",
        false,
        "aws ec2 register-image",
        &[
            "name",
            "architecture",
            "boot-mode",
            "virtualization-type",
            "ena-support",
            "imds-support",
            "root-device-name",
            "block-device-mappings",
            "query",
            "output",
        ],
    ),
    ("release/publish-images.sh", false, "aws s3 cp", &[]),
    (
        "release/publish-images.sh",
        false,
        "aws ec2 import-image",
        &["disk-containers", "boot-mode"],
    ),
    (
        "release/publish-images.sh",
        false,
        "aws ssm put-parameter",
        &["name", "type", "data-type", "overwrite", "value"],
    ),
    (
        "release/build_release_artifacts.py",
        false,
        "aws ssm put-parameter",
        &["name", "type", "data-type", "overwrite", "value"],
    ),
    ("release/publish-images.sh", false, "gcloud storage cp", &[]),
    (
        "release/publish-images.sh",
        false,
        "gcloud compute images create",
        &[
            "project",
            "family",
            "source-uri",
            "architecture",
            "guest-os-features",
        ],
    ),
    (
        "release/publish-images.sh",
        false,
        "gcloud compute images add-iam-policy-binding",
        &["project", "member", "role"],
    ),
    (
        "release/publish-images.sh",
        false,
        "az sig image-version create",
        &[
            "gallery-name",
            "gallery-image-definition",
            "gallery-image-version",
            "resource-group",
            "os-vhd-uri",
            "os-vhd-storage-account",
        ],
    ),
    (
        "release/publish-images.sh",
        false,
        "oci os object put",
        &["bucket-name", "file", "name"],
    ),
    // `--namespace` is required by `oci compute image import from-object`.
    (
        "release/publish-images.sh",
        false,
        "oci compute image import from-object",
        &[
            "compartment-id",
            "namespace",
            "bucket-name",
            "name",
            "display-name",
            "source-image-type",
            "launch-mode",
        ],
    ),
    // A separate tool (apricote/hcloud-upload-image): architecture is x86|arm,
    // and the compression is not detected from the file name.
    (
        "release/publish-images.sh",
        false,
        "hcloud-upload-image upload",
        &["image-path", "compression", "architecture", "labels"],
    ),
    (
        "digitalocean/README.md",
        false,
        "doctl compute volume create",
        &["region", "size"],
    ),
    (
        "digitalocean/README.md",
        false,
        "doctl compute droplet create",
        &[
            "image",
            "size",
            "region",
            "volumes",
            "user-data-file",
            "ssh-keys",
        ],
    ),
];

#[test]
fn test_cloud_launcher_cli_spellings_match_the_real_clis() {
    for (file, comments, prefix, flags) in CLI_COMMANDS {
        let text = read(file);
        let uses: Vec<String> = logical_lines(&text, *comments)
            .into_iter()
            .filter_map(|l| l.find(prefix).map(|i| l[i..].to_string()))
            .collect();
        assert!(!uses.is_empty(), "{file} no longer contains `{prefix}`");
        let want: BTreeSet<String> = flags.iter().map(|f| f.to_string()).collect();
        for line in uses {
            assert_eq!(
                flag_names(&line),
                want,
                "{file}: `{prefix}` flags differ from the checked set: {line}"
            );
        }
    }
    // Value syntax the CLI help shows, which a flag-name table cannot pin.
    let hcloud = read("hetzner/launch-hcloud.sh");
    assert!(
        hcloud.contains("--auto-delete=false"),
        "boolean flag spelled with =false"
    );
    assert!(
        hcloud.contains("hcloud primary-ip describe \"$name-ipv4\" --output format='{{.IP}}'"),
        "describe -o format= template over the API schema's IP field"
    );
    assert!(hcloud.contains("--architecture \"$hc_arch\""));
    assert!(
        hcloud.contains("hc_arch=x86") && hcloud.contains("hc_arch=arm\n"),
        "hcloud architectures are x86|arm"
    );
    let publish = read("release/publish-images.sh");
    assert!(publish.contains("gcp_arch=X86_64") && publish.contains("gcp_arch=ARM64"));
    assert!(publish.contains("hc_arch=x86") && publish.contains("hc_arch=arm\n"));
    // AWS imports the raw disk (nix/image-formats.nix), not a VMDK; the
    // import-image fallback is guarded to x86_64 in the script itself.
    assert!(publish.contains("Format=raw,UserBucket={S3Bucket="));
    assert!(
        publish.contains("if [ \"$arch\" = x86_64 ]"),
        "import-image sits behind an x86_64 guard"
    );
    assert!(
        !publish.contains("vmdk"),
        "the AWS plan imports raw, not vmdk"
    );
}

/// SHA-256 of the DigitalOcean Packer plugin binary, per platform, as pinned in
/// `validate-offline.sh` (taken 2026-11-21 from the v1.4.2 release zips, each
/// verified against that release's SHA256SUMS).
const PACKER_PLUGIN_SHA256: &[(&str, &str)] = &[
    (
        "linux_amd64",
        "bcc5cf9909e1903a96e728ab62866c57b45d877e16712307b40c222b635b54a7",
    ),
    (
        "linux_arm64",
        "532d8481df7629a48031bbef9480d6d5ab38ffed4ff0ee13297f19805c288695",
    ),
    (
        "darwin_amd64",
        "1f83c93c0f6f1b8d390effca3326e172e0478c3b417fe97269f009116edc4829",
    ),
    (
        "darwin_arm64",
        "8438c12a8678988a08b2e46e5ed824e533b73df20a172b609dda8960862b0c79",
    ),
];

/// Every Packer plugin the template requires is pinned to one exact release
/// (`= x.y.z`, never `>=`, `~>` or absent), and the checksum of the installed
/// binary is pinned in `validate-offline.sh` (Packer 1.15 has no lock file and
/// cannot state a checksum in the template; `packer init` only checks the zip
/// against the release's own SHA256SUMS). The version in the template, the one
/// the script names and its hashes must agree.
#[test]
fn test_cloud_launcher_packer_plugin_is_pinned_with_a_checksum() {
    let body = tf::parse("digitalocean/packer.pkr.hcl");
    let packer = tf::blocks(&body, "packer");
    assert_eq!(packer.len(), 1);
    let required = tf::blocks(packer[0].body(), "required_plugins");
    assert_eq!(required.len(), 1);
    let mut versions = BTreeMap::new();
    for attr in required[0].body().attributes() {
        let hcl::Expression::Object(fields) = attr.expr() else {
            panic!("plugin {} is not an object", attr.key());
        };
        let version = fields
            .iter()
            .find(|(k, _)| tf::key_text(k) == "version")
            .map(|(_, v)| tf::text(v))
            .unwrap_or_else(|| panic!("plugin {} has no version", attr.key()));
        let exact = version.strip_prefix("= ").unwrap_or("");
        let parts: Vec<&str> = exact.split('.').collect();
        assert!(
            parts.len() == 3
                && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())),
            "plugin {} must be pinned to one exact release (`= x.y.z`), not {version:?}",
            attr.key()
        );
        versions.insert(attr.key().to_string(), exact.to_string());
    }
    assert_eq!(
        versions,
        BTreeMap::from([("digitalocean".to_string(), "1.4.2".to_string())]),
        "a plugin was added or re-pinned: update validate-offline.sh and PACKER_PLUGIN_SHA256"
    );

    let script = read("validate-offline.sh");
    assert!(
        script.contains("PACKER_PLUGIN_VERSION=1.4.2\n"),
        "the script names the pinned version"
    );
    for (platform, hash) in PACKER_PLUGIN_SHA256 {
        assert_eq!(hash.len(), 64);
        assert!(
            script.contains(&format!("echo \"{platform} {hash}\"")),
            "validate-offline.sh does not pin {platform} {hash}"
        );
    }
    assert_eq!(
        script.matches("echo \"linux_").count() + script.matches("echo \"darwin_").count(),
        PACKER_PLUGIN_SHA256.len(),
        "a pinned platform is missing from the test table"
    );
    assert!(
        script.contains("verify_packer_plugin &&"),
        "the checksum is enforced before validate"
    );
    // The default plugin directory must not depend on XDG_CACHE_HOME:
    // scripts/run-test-suite.sh points it at a fresh directory per run, so a
    // default under it is a cold download in every test run, and that hits the
    // anonymous GitHub rate limit (the image-ids test failed this way).
    assert!(
        script.contains("PACKER_PLUGIN_PATH:-$HOME/.cache/agent-harbor/packer-plugins}"),
        "the default plugin directory is a persistent one under $HOME"
    );
    assert!(
        !script
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .any(|line| line.contains("XDG_CACHE_HOME")),
        "no code line of validate-offline.sh may depend on XDG_CACHE_HOME"
    );
}

// ---------------------------------------------------------------------------
// M6: release pipeline and documentation launch buttons
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[cfg(unix)]
fn provider_name(p: Platform) -> &'static str {
    match p {
        Platform::Aws => "aws",
        Platform::Gcp => "gcp",
        Platform::Azure => "azure",
        Platform::Oci => "oci",
        Platform::Hetzner => "hetzner",
        Platform::DigitalOcean => "digitalocean",
        other => panic!("{other:?} is not a launcher platform"),
    }
}

#[cfg(unix)]
fn arch_name(a: CpuArch) -> &'static str {
    match a {
        CpuArch::X86_64 => "x86_64",
        CpuArch::Arm64 => "arm64",
    }
}

/// Run `program args...` (stdin closed, no credentials in the environment)
/// and return status, stdout and stderr.
#[cfg(unix)]
fn run_tool(program: &str, args: &[&std::ffi::OsStr]) -> (Option<i32>, String, String) {
    let output = std::process::Command::new(program)
        .args(args)
        .env_remove("HCLOUD_TOKEN")
        .reliable_output()
        .unwrap_or_else(|e| panic!("run {program}: {e}"));
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Run the release artifact generator (`python3 -I`: no site or current
/// directory imports) for `tag` into `out`, with `extra` flags.
#[cfg(unix)]
fn run_generator(
    tag: &str,
    out: &std::path::Path,
    extra: &[&str],
) -> (Option<i32>, String, String) {
    let script = root().join("release/build_release_artifacts.py");
    let mut args: Vec<&std::ffi::OsStr> = vec![
        "-I".as_ref(),
        script.as_os_str(),
        "--tag".as_ref(),
        tag.as_ref(),
        "--out".as_ref(),
        out.as_os_str(),
    ];
    args.extend(extra.iter().map(|a| std::ffi::OsStr::new(*a)));
    run_tool("python3", &args)
}

#[cfg(unix)]
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

/// All regular files below `dir` (relative, `/`-separated), sorted.
#[cfg(unix)]
fn files_below(dir: &std::path::Path) -> Vec<String> {
    fn walk(base: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path.strip_prefix(base).unwrap();
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

#[cfg(unix)]
const RELEASE_ARTIFACTS: [&str; 3] = ["stack.zip", "cloudformation.yaml", "azuredeploy.json"];

/// The committed manifest is the generator's output; its image rows are the
/// crate's launcher image mapping; its entrypoints exist.
#[cfg(unix)]
fn check_image_manifest() -> serde_json::Value {
    let committed = read("image-manifest.json");
    let tmp = tempfile::tempdir().unwrap();
    let (code, _, err) = run_generator("unreleased", tmp.path(), &["--manifest-only"]);
    assert_eq!(code, Some(0), "generator failed: {err}");
    assert_eq!(
        committed,
        std::fs::read_to_string(tmp.path().join("image-manifest.json")).unwrap(),
        "image-manifest.json is stale: regenerate it with \
         `python3 -I release/build_release_artifacts.py --tag unreleased --manifest-only --out <dir>`"
    );

    let m = json("image-manifest.json");
    assert_eq!(
        m["schema"],
        "agent-harbor.cloud-launchers.image-manifest.v1"
    );
    assert_eq!(m["release"], "unreleased");

    // The image rows are exactly LAUNCHER_IMAGES, and nothing is published yet.
    let images = m["images"].as_array().unwrap();
    assert_eq!(images.len(), LAUNCHER_IMAGES.len());
    for row in LAUNCHER_IMAGES {
        let (provider, arch) = (provider_name(row.platform), arch_name(row.arch));
        let found: Vec<_> = images
            .iter()
            .filter(|i| i["provider"] == provider && i["arch"] == arch)
            .collect();
        assert_eq!(
            found.len(),
            1,
            "{provider}/{arch} has exactly one manifest row"
        );
        assert_eq!(found[0]["ref"], row.image_ref, "{provider}/{arch} ref");
        assert_eq!(
            found[0]["default_machine_type"], row.default_machine_type,
            "{provider}/{arch} machine type"
        );
        assert!(
            found[0]["id"].is_null(),
            "{provider}/{arch}: an unreleased manifest names no image id"
        );
        assert!(found[0]["kind"].as_str().is_some_and(|k| !k.is_empty()));
    }

    // Each template family names the image its manifest row says it resolves.
    for row in LAUNCHER_IMAGES {
        let provider = provider_name(row.platform);
        let mut text = String::new();
        for entry in m["entrypoints"][provider].as_array().unwrap() {
            let path = root().join(entry.as_str().unwrap());
            assert!(path.exists(), "{provider} entrypoint {entry} exists");
            let files = if path.is_dir() {
                files_below(&path).into_iter().map(|f| path.join(f)).collect()
            } else {
                vec![path]
            };
            for f in files {
                text.push_str(&std::fs::read_to_string(&f).unwrap_or_default());
            }
        }
        // Azure's templates default only the x86_64 definition (by a path whose
        // case Terraform and Bicep spell differently) and name the arm64
        // definition in a description, so for Azure the image-definition name
        // is what must appear, ignoring case.
        let (hay, needle) = if provider == "azure" {
            (
                text.to_lowercase(),
                row.image_ref.split('/').nth(4).unwrap().to_lowercase(),
            )
        } else {
            (text.clone(), row.image_ref.to_string())
        };
        assert!(
            hay.contains(&needle),
            "{provider} templates do not mention the manifest image {needle}"
        );
    }
    // The six providers are exactly the ones the manifest lists.
    let providers: BTreeSet<&str> =
        m["entrypoints"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        providers,
        BTreeSet::from(["aws", "gcp", "azure", "oci", "hetzner", "digitalocean"])
    );
    let artifacts: BTreeSet<&str> = m["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(artifacts, BTreeSet::from(RELEASE_ARTIFACTS));
    m
}

/// A full assembly for a release tag: the artifacts, a reproducible stack.zip
/// whose content is the OCI stack, digests that match, bad tags refused.
#[cfg(unix)]
fn check_release_assembly() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    for dir in [a.path(), b.path()] {
        let (code, out, err) = run_generator("v9.8.7-rc.1", dir, &[]);
        assert_eq!(code, Some(0), "assembly failed: {err}");
        assert!(
            out.contains("assembled 4 artifacts for v9.8.7-rc.1"),
            "{out}"
        );
    }
    let names = files_below(a.path());
    let mut want: Vec<String> = RELEASE_ARTIFACTS.iter().map(|s| s.to_string()).collect();
    want.extend(["SHA256SUMS".to_string(), "image-manifest.json".to_string()]);
    want.sort();
    assert_eq!(names, want);

    // The release manifest is the tag's, with no image id invented.
    let m: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(a.path().join("image-manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(m["release"], "v9.8.7-rc.1");
    assert!(m["images"].as_array().unwrap().iter().all(|i| i["id"].is_null()));

    // The copied templates are byte-identical to their sources.
    for (name, src) in [
        ("cloudformation.yaml", "aws/cloudformation.yaml"),
        ("azuredeploy.json", "azure/azuredeploy.json"),
    ] {
        assert_eq!(
            std::fs::read(a.path().join(name)).unwrap(),
            std::fs::read(root().join(src)).unwrap(),
            "{name} is a verbatim copy of {src}"
        );
    }

    // SHA256SUMS lists every other artifact, with the right digest.
    let sums = std::fs::read_to_string(a.path().join("SHA256SUMS")).unwrap();
    let listed: BTreeMap<&str, &str> = sums
        .lines()
        .map(|l| {
            let (d, n) = l.split_once("  ").expect("sha256sum format");
            (n, d)
        })
        .collect();
    assert_eq!(listed.len(), 4);
    for (name, digest) in &listed {
        assert_eq!(
            *digest,
            sha256_hex(&std::fs::read(a.path().join(name)).unwrap()),
            "{name}"
        );
    }

    // stack.zip is reproducible, and is main.tf, schema.yaml and terraform/oci as module/.
    assert_eq!(
        std::fs::read(a.path().join("stack.zip")).unwrap(),
        std::fs::read(b.path().join("stack.zip")).unwrap(),
        "stack.zip is reproducible"
    );
    let zip = a.path().join("stack.zip");
    let (code, listing, err) = run_tool(
        "python3",
        &[
            "-I".as_ref(),
            "-m".as_ref(),
            "zipfile".as_ref(),
            "-l".as_ref(),
            zip.as_os_str(),
        ],
    );
    assert_eq!(code, Some(0), "zipfile -l: {err}");
    let in_zip: BTreeSet<String> = listing
        .lines()
        .skip(1) // header
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect();
    let mut expected: BTreeSet<String> = ["main.tf".to_string(), "schema.yaml".to_string()].into();
    expected.extend(
        files_below(&root().join("terraform/oci"))
            .into_iter()
            .map(|f| format!("module/{f}")),
    );
    assert_eq!(in_zip, expected);
    let extract = tempfile::tempdir().unwrap();
    let (code, _, err) = run_tool(
        "python3",
        &[
            "-I".as_ref(),
            "-m".as_ref(),
            "zipfile".as_ref(),
            "-e".as_ref(),
            zip.as_os_str(),
            extract.path().as_os_str(),
        ],
    );
    assert_eq!(code, Some(0), "zipfile -e: {err}");
    for f in &expected {
        let src = match f.strip_prefix("module/") {
            Some(rest) => root().join("terraform/oci").join(rest),
            None => root().join("oci").join(f),
        };
        assert_eq!(
            std::fs::read(extract.path().join(f)).unwrap(),
            std::fs::read(&src).unwrap(),
            "{f}"
        );
    }
    // The stack root calls the module it ships.
    let stack_main = std::fs::read_to_string(extract.path().join("main.tf")).unwrap();
    assert!(stack_main.contains("source = \"./module\""));

    // Bad tags are refused, and nothing is written for them.
    for bad in ["1.2.3", "v1.2", "latest", "v1.2.3; rm -rf /", "../v1.2.3"] {
        let out = tempfile::tempdir().unwrap();
        let target = out.path().join("o");
        let (code, _, err) = run_generator(bad, &target, &[]);
        assert_eq!(code, Some(2), "{bad:?} must be refused: {err}");
        assert!(!target.exists(), "{bad:?} wrote output");
    }
}

/// The extension of each provider's published image file, read from the
/// `extensions` table of `nix/image-formats.nix` (the one place the Nix
/// outputs, the release directory and the publication plan take names from).
#[cfg(unix)]
fn nix_image_extensions() -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(repo_root().join("nix/image-formats.nix")).unwrap();
    let table = text
        .split("extensions = {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect("nix/image-formats.nix has an `extensions` table");
    let map: BTreeMap<String, String> = table
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            Some((
                k.trim().to_string(),
                v.trim().trim_end_matches(';').trim_matches('"').to_string(),
            ))
        })
        .collect();
    assert_eq!(
        map.keys().map(String::as_str).collect::<Vec<_>>(),
        ["aws", "azure", "gce", "hetzner", "oci"],
        "{map:?}"
    );
    map
}

/// The provider key of nix/image-formats.nix for a launcher provider name
/// (`gcp` is `gce` there, after the image kind).
#[cfg(unix)]
fn nix_provider(provider: &str) -> &str {
    if provider == "gcp" { "gce" } else { provider }
}

/// `publish-images.sh` prints a plan per provider and refuses everything else.
#[cfg(unix)]
fn check_publish_plans() {
    let script = root().join("release/publish-images.sh");
    let src = std::fs::read_to_string(&script).unwrap();
    assert!(src.starts_with("#!/usr/bin/env bash\n"));
    // The plan is printed, never run: no command in the script's own body calls a cloud CLI.
    let executable: Vec<&str> = src
        .lines()
        .filter(|l| !l.trim_start().starts_with('#') && !l.trim_start().starts_with("echo "))
        .collect();
    for cli in [
        "aws ", "gcloud ", "az ", "oci ", "hcloud", "packer ", "doctl",
    ] {
        assert!(
            !executable.iter().any(|l| l.trim_start().starts_with(cli)),
            "publish-images.sh would run {cli:?}"
        );
    }

    let plan = |provider: &str, arch: &str, tag: &str, dry: bool| {
        let mut args: Vec<&std::ffi::OsStr> = vec![
            script.as_os_str(),
            "--provider".as_ref(),
            provider.as_ref(),
            "--arch".as_ref(),
            arch.as_ref(),
            "--tag".as_ref(),
            tag.as_ref(),
        ];
        if dry {
            args.push("--dry-run".as_ref());
        }
        run_tool("bash", &args)
    };

    for row in LAUNCHER_IMAGES {
        let (provider, arch) = (provider_name(row.platform), arch_name(row.arch));
        let (code, out, err) = plan(provider, arch, "v1.2.3", true);
        assert_eq!(code, Some(0), "{provider}/{arch}: {err}");
        assert!(out.starts_with("# plan for "), "{out}");
        assert!(out.contains("v1.2.3"));
        // It ends with the offline step that records the published id.
        assert!(out.contains("--apply-ids <ids.json>"), "{out}");
        // The plan publishes to the place the launcher resolves the image from.
        let needle = match provider {
            "aws" | "gcp" | "hetzner" => Some(row.image_ref),
            "azure" => row.image_ref.split('/').nth(4), // the image definition
            "oci" => Some(row.image_ref),
            _ => None,
        };
        // Spellings the real CLIs demand (see test_cloud_launcher_cli_spellings_match_the_real_clis):
        // gcloud names the image architecture, `oci ... import from-object`
        // requires the namespace, and hcloud-upload-image takes x86|arm and does
        // not detect the compression from the file name.
        match provider {
            "gcp" => {
                let want = if arch == "arm64" {
                    "--architecture=ARM64"
                } else {
                    "--architecture=X86_64"
                };
                assert!(out.contains(want), "{provider}/{arch}: {out}");
            }
            "oci" => assert!(out.contains("--namespace $AH_IMAGE_NAMESPACE"), "{out}"),
            "hetzner" => {
                let want = if arch == "arm64" {
                    "--compression xz --architecture arm --labels"
                } else {
                    "--compression xz --architecture x86 --labels"
                };
                assert!(out.contains(want), "{provider}/{arch}: {out}");
            }
            _ => {}
        }
        // The plan names the file `nix build .#ah-oss-hub-images-release`
        // produces for the provider (`ah-oss-hub-<arch>.<ext>`, the extension
        // from nix/image-formats.nix), and no other format.
        // (DigitalOcean builds its image with Packer and has no disk file.)
        if provider != "digitalocean" {
            let file = format!(
                "ah-oss-hub-{arch}.{}",
                nix_image_extensions()[nix_provider(provider)]
            );
            assert!(
                out.contains(&file),
                "{provider}/{arch} plan does not name {file}: {out}"
            );
        }
        assert!(
            !out.contains("vmdk"),
            "{provider}/{arch} plan names a vmdk: {out}"
        );
        if provider == "aws" {
            // EBS direct route first, then register-image with the row's
            // architecture, UEFI, HVM, ENA and IMDSv2, then the SSM step.
            let lines: Vec<&str> = out.lines().collect();
            let at = |needle: &str| {
                lines
                    .iter()
                    .position(|l| l.contains(needle))
                    .unwrap_or_else(|| panic!("{provider}/{arch}: no `{needle}` in {out}"))
            };
            let upload = at("coldsnap upload --wait");
            let register = at("aws ec2 register-image");
            let ssm = at("aws ssm put-parameter");
            assert!(upload < register && register < ssm, "{out}");
            assert!(
                lines[upload].contains(&format!("ah-oss-hub-{arch}.raw")),
                "{out}"
            );
            assert!(lines[upload].starts_with("SNAPSHOT_ID=$(coldsnap"), "{out}");
            let reg = lines[register];
            for want in [
                format!("--architecture {arch}"),
                "--boot-mode uefi".to_string(),
                "--virtualization-type hvm".to_string(),
                "--ena-support".to_string(),
                "--imds-support v2.0".to_string(),
                // Quoted: unquoted, bash brace-expands `{a,b}` and splits it.
                "--block-device-mappings \"DeviceName=/dev/xvda,Ebs={SnapshotId=$SNAPSHOT_ID,"
                    .to_string(),
            ] {
                assert!(reg.contains(&want), "{provider}/{arch}: {want}: {reg}");
            }
            assert!(
                lines[ssm].contains(&format!("/agent-harbor/oss-hub/ami/{arch}/latest")),
                "{out}"
            );
            if arch == "x86_64" {
                // The fallback is labelled, comes after the primary route and
                // before the SSM step.
                let fb = at("aws ec2 import-image");
                assert!(register < fb && fb < ssm, "{out}");
                assert!(
                    out.contains("--disk-containers \"Format=raw,UserBucket={S3Bucket="),
                    "{out}"
                );
                assert!(
                    out.contains("x86_64 FALLBACK, may be refused")
                        && out.contains("Amazon documents no NixOS and no ARM64 support"),
                    "{out}"
                );
            } else {
                // import-image is never offered for arm64.
                assert!(!out.contains("import-image"), "{out}");
                assert!(!out.contains("aws s3 cp"), "{out}");
            }
        }
        if let Some(n) = needle {
            let n = if provider == "hetzner" {
                n.rsplit('=').next().unwrap()
            } else {
                n
            };
            assert!(
                out.contains(n),
                "{provider}/{arch} plan does not name {n}: {out}"
            );
        }
    }
    // Refusals: no --dry-run (publishing is external), bad tag, bad arch,
    // unknown provider, DigitalOcean on arm64.
    for (provider, arch, tag, dry) in [
        ("aws", "x86_64", "v1.2.3", false),
        ("aws", "x86_64", "1.2.3", true),
        ("aws", "riscv", "v1.2.3", true),
        ("ovh", "x86_64", "v1.2.3", true),
        ("digitalocean", "arm64", "v1.2.3", true),
    ] {
        let (code, out, err) = plan(provider, arch, tag, dry);
        assert_eq!(
            code,
            Some(2),
            "{provider} {arch} {tag} dry={dry}: {out}{err}"
        );
        assert!(out.is_empty(), "a refused invocation printed a plan");
    }
}

/// The release workflow parses, triggers on tags, publishes nothing, and runs
/// only scripts that exist.
#[cfg(unix)]
/// The `needs:` of a workflow job as a list (GitHub accepts a string or a list).
fn job_needs(job: &Value) -> Vec<String> {
    match job.get("needs") {
        None => Vec::new(),
        Some(Value::String(one)) => vec![one.clone()],
        Some(many) => many.as_sequence().unwrap().iter().map(str_of).collect(),
    }
}

fn check_release_workflow() {
    let path = repo_root().join(".github/workflows/cloud-launcher-release.yml");
    let text = std::fs::read_to_string(&path).unwrap();
    let wf: Value = serde_yaml::from_str(&text).expect("workflow is valid YAML");
    // YAML 1.1 reads the key `on` as a boolean; serde_yaml keeps the string, but accept both.
    let on = wf
        .get("on")
        .or_else(|| wf.get(Value::Bool(true)))
        .expect("workflow has a trigger");
    let tags: Vec<String> = on["push"]["tags"].as_sequence().unwrap().iter().map(str_of).collect();
    assert_eq!(tags, ["v*"]);
    assert!(
        on.get("pull_request").is_none(),
        "no pull-request trigger: CI capacity is scarce"
    );
    assert_eq!(str_of(&wf["permissions"]["contents"]), "read");
    assert_eq!(
        wf["permissions"].as_mapping().unwrap().len(),
        1,
        "read-only token"
    );
    // The live (non-comment) text: comments name some of the banned words.
    // The attach job (decision H, approved 2026-11-26 by operator, relayed by
    // fm-mgr) is the one job allowed to write a release; everything before it is
    // held to "nothing writes anything" and the job itself is pinned below.
    let (before_attach, attach_text) = text
        .split_once("\n  attach-release-checksums:")
        .expect("the attach job is the last job of the workflow");
    let live_all: Vec<&str> = text.lines().filter(|l| !l.trim_start().starts_with('#')).collect();
    let live: Vec<&str> =
        before_attach.lines().filter(|l| !l.trim_start().starts_with('#')).collect();
    for banned in [
        "id-token",
        "gh release",
        "gh workflow",
        "git push",
        "aws ",
        "gcloud ",
        "az ",
        "hcloud ",
        "packer build",
        // Nothing but the attach job may write a GitHub Release.
        "softprops",
        "create-release",
        "upload-release-asset",
        "action-gh-release",
        "contents: write",
        "write-all",
    ] {
        assert!(
            !live.iter().any(|l| l.contains(banned)),
            "workflow contains {banned:?}"
        );
    }
    // No `write` permission anywhere (workflow or job level), and no
    // provider-credential name or marketplace token.
    assert!(
        !live
            .iter()
            .any(|l| l.trim_start().starts_with("permissions:") && !l.trim_end().ends_with(':')),
        "inline permissions are not allowed"
    );
    assert!(
        !live.iter().any(|l| {
            let l = l.trim();
            l.ends_with(": write") || l.ends_with(": write-all")
        }),
        "no write permission anywhere"
    );
    for provider_word in [
        "AWS_",
        "GCP_",
        "GOOGLE_",
        "AZURE_",
        "ARM_CLIENT",
        "OCI_",
        "HCLOUD",
        "HETZNER_",
        "DIGITALOCEAN_",
        "MARKETPLACE",
    ] {
        assert!(
            !live.iter().any(|l| l.contains(provider_word)),
            "workflow names a provider credential ({provider_word})"
        );
    }
    // SECRETS ALLOW-LIST (spec: Release Pipeline & Documentation, amended
    // 2026-11-23). The image job may reference exactly these secrets: the two
    // that mint the read-only (`permission-contents: read`) checkout token of
    // the CI token provider app, the attic pull token and the attic push token.
    // They appear in no other job.
    let allowed_secrets = BTreeSet::from([
        "ATTIC_PULL_TOKEN".to_string(),
        "ATTIC_TOKEN".to_string(),
        "CI_TOKEN_PROVIDER_APP_ID".to_string(),
        "CI_TOKEN_PROVIDER_PRIVATE_KEY".to_string(),
    ]);
    fn secrets_in(text: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut rest = text;
        while let Some(i) = rest.find("secrets.") {
            rest = &rest[i + "secrets.".len()..];
            let name: String =
                rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            found.insert(name);
        }
        found
    }
    assert_eq!(
        secrets_in(&live_all.join("\n")),
        allowed_secrets,
        "the workflow's secrets are exactly the allow-list (the attach job holds none)"
    );
    assert!(
        !live.iter().any(|l| l.contains("secrets[")
            || l.contains("secrets:")
            || l.contains("secrets)")
            || l.contains("toJSON(secrets")),
        "secrets are named one by one"
    );
    assert!(
        !live.iter().any(|l| l.contains("inherit")),
        "no secrets: inherit"
    );
    let jobs = wf["jobs"].as_mapping().unwrap();
    assert_eq!(
        jobs.keys().map(str_of).collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "artifacts".to_string(),
            "image-plan".to_string(),
            "attach-release-checksums".to_string(),
            "oss-hub-images".to_string(),
            "release-ref-check".to_string()
        ])
    );
    for (name, job) in jobs {
        let name = str_of(name);
        let job_text = serde_yaml::to_string(job).unwrap();
        if name != "oss-hub-images" && name != "attach-release-checksums" {
            assert!(
                secrets_in(&job_text).is_empty(),
                "{name} references a secret"
            );
            let runs_on: Vec<String> =
                job["runs-on"].as_sequence().unwrap().iter().map(str_of).collect();
            assert_eq!(
                runs_on,
                ["self-hosted", "linux", "x64"],
                "{name} uses the default runner class"
            );
            assert!(job["timeout-minutes"].as_u64().unwrap() <= 10);
            assert!(job.get("permissions").is_none());
        }
    }
    // THE ATTACH JOB (decision H): the only writer of a release. It holds
    // `contents: write` and nothing else: no secret (so no attic token and no
    // provider credential), no checkout, no build; it runs on release-tag
    // pushes only, after the two jobs whose artifacts it uploads, and it only
    // ever uploads (never creates, edits or deletes a release or an asset).
    let attach = &jobs["attach-release-checksums"];
    let perms = attach["permissions"]
        .as_mapping()
        .expect("the attach job sets its own permissions");
    assert_eq!(
        perms.len(),
        1,
        "the attach job has exactly one permission: {perms:?}"
    );
    assert_eq!(str_of(&attach["permissions"]["contents"]), "write");
    assert!(
        secrets_in(&serde_yaml::to_string(attach).unwrap()).is_empty()
            && !attach_text.contains("secrets."),
        "the attach job references no secret"
    );
    let attach_live: Vec<&str> =
        attach_text.lines().filter(|l| !l.trim_start().starts_with('#')).collect();
    for banned in [
        "ATTIC",
        "CI_TOKEN_PROVIDER",
        "actions/checkout",
        "create-github-app-token",
        "nix ",
        "AWS_",
        "AZURE_",
        "GOOGLE_",
        "HCLOUD",
        "HETZNER_",
        "DIGITALOCEAN_",
        "OCI_",
        "MARKETPLACE",
        "gh release create",
        "gh release edit",
        "gh release delete",
        "gh release delete-asset",
        "gh api",
        "git push",
        "softprops",
        "action-gh-release",
        "id-token",
        "write-all",
    ] {
        assert!(
            !attach_live.iter().any(|l| l.contains(banned)),
            "the attach job contains {banned:?}"
        );
    }
    assert!(
        attach_live.iter().any(|l| l.contains("gh release upload")),
        "the attach job uploads with `gh release upload`"
    );
    assert_eq!(
        str_of(&attach["env"]["GH_TOKEN"]),
        "${{ github.token }}",
        "the upload authenticates with the run's own token, narrowed by the job's permissions"
    );
    let attach_cond = str_of(&attach["if"]);
    assert!(
        attach_cond.contains("github.event_name == 'push'")
            && attach_cond.contains("startsWith(github.ref, 'refs/tags/v')")
            && !attach_cond.contains("||"),
        "the attach job runs on release-tag pushes only: {attach_cond}"
    );
    let needs: BTreeSet<String> =
        attach["needs"].as_sequence().unwrap().iter().map(str_of).collect();
    assert_eq!(
        needs,
        BTreeSet::from(["artifacts".to_string(), "oss-hub-images".to_string()])
    );
    let attach_runs_on: Vec<String> =
        attach["runs-on"].as_sequence().unwrap().iter().map(str_of).collect();
    assert_eq!(attach_runs_on, ["self-hosted", "linux", "x64"]);
    assert!(attach["timeout-minutes"].as_u64().unwrap() <= 30);
    // The image job stays on the read-only allow-list (checked below), and no
    // other job may carry a write permission.
    for (name, job) in jobs {
        if str_of(name) != "attach-release-checksums" {
            assert!(
                !serde_yaml::to_string(job).unwrap().contains("write"),
                "{} names a write permission",
                str_of(name)
            );
        }
    }
    // THE IMAGE JOB (spec: Release Pipeline & Documentation, amended
    // 2026-11-23): release-tag pushes only, never a branch, pull request or an
    // untagged manual run; a bounded timeout; both architectures, the arm64
    // leg on `eph-linux-arm64` and off until the repository variable says the
    // m3 guest is verified.
    let img = &jobs["oss-hub-images"];
    assert!(
        img.get("permissions").is_none(),
        "the job inherits contents: read"
    );
    assert_eq!(
        secrets_in(&serde_yaml::to_string(img).unwrap()),
        allowed_secrets,
        "the allow-listed secrets all live in the image job"
    );
    let cond: String = str_of(&img["if"]);
    assert!(
        cond.contains("github.event_name == 'push'")
            && cond.contains("startsWith(github.ref, 'refs/tags/v')"),
        "image job runs on release-tag pushes only: {cond}"
    );
    assert!(
        !cond.contains("workflow_dispatch") && !cond.contains("||"),
        "{cond}"
    );
    // RELEASE-REF ANCESTRY (same guard as release.yml's `release-ref-check`,
    // pinned for both by tests/release_channel_ancestry_contract.py): the image
    // job builds with AH_BUILD_CHANNEL=release, so it may only run once a
    // secret-free job has proven, with full history, that the tagged commit is
    // an ancestor of a release ref and that the checkout is clean.
    assert_eq!(
        job_needs(img),
        ["release-ref-check"],
        "the image job waits for the ancestry check, and only for it"
    );
    let guard = &jobs["release-ref-check"];
    assert!(
        job_needs(guard).is_empty(),
        "the ancestry check waits for no other job"
    );
    assert_eq!(
        str_of(&guard["if"]),
        cond,
        "the ancestry check runs under the image job's own condition"
    );
    let guard_steps = guard["steps"].as_sequence().unwrap();
    let guard_checkout = guard_steps
        .iter()
        .find(|s| s.get("uses").map(str_of).is_some_and(|u| u.starts_with("actions/checkout@")))
        .expect("the ancestry check has a checkout");
    assert_eq!(
        str_of(&guard_checkout["with"]["fetch-depth"]),
        "0",
        "ancestry needs full history"
    );
    assert_eq!(
        str_of(&guard_checkout["with"]["persist-credentials"]),
        "false"
    );
    assert!(
        guard_checkout["with"].get("submodules").is_none()
            && guard_checkout["with"].get("token").is_none(),
        "the ancestry check needs neither submodules nor a token"
    );
    assert!(
        guard_steps
            .iter()
            .any(|s| s.get("run").map(str_of).is_some_and(
                |r| r.contains("scripts/check-release-ref-ancestry.sh --require-clean")
            )),
        "the ancestry check runs the ancestry script with --require-clean"
    );
    let timeout = img["timeout-minutes"].as_u64().unwrap();
    assert!((30..=360).contains(&timeout), "timeout {timeout}");
    assert_eq!(
        str_of(&wf["concurrency"]["cancel-in-progress"]),
        "false",
        "a tag run is never cancelled by another"
    );
    assert!(str_of(&wf["concurrency"]["group"]).contains("cloud-launcher-release"));
    let runs_on = str_of(&img["runs-on"]);
    assert!(
        runs_on.contains("matrix.system == 'aarch64-linux'"),
        "{runs_on}"
    );
    assert!(runs_on.contains("'eph-linux-arm64'"), "{runs_on}");
    assert!(
        runs_on.contains("[\"self-hosted\",\"linux\",\"x64\"]"),
        "{runs_on}"
    );
    let matrix_systems = str_of(&img["strategy"]["matrix"]["system"]);
    assert!(matrix_systems.contains("x86_64-linux"));
    assert!(
        matrix_systems.contains("vars.OSS_HUB_IMAGE_ARM64 == 'true'")
            && matrix_systems.contains("aarch64-linux"),
        "the arm64 leg is gated by OSS_HUB_IMAGE_ARM64 (default off): {matrix_systems}"
    );
    let img_steps = img["steps"].as_sequence().unwrap();
    let step_with = |uses: &str| {
        img_steps
            .iter()
            .find(|s| s.get("uses").map(str_of).is_some_and(|u| u.starts_with(uses)))
            .unwrap_or_else(|| panic!("image job has no {uses} step"))
    };
    // Read-only checkout token, minted from the two app secrets.
    let mint = step_with("actions/create-github-app-token@");
    assert_eq!(str_of(&mint["with"]["permission-contents"]), "read");
    assert_eq!(
        mint["with"]
            .as_mapping()
            .unwrap()
            .keys()
            .filter(|k| str_of(k).starts_with("permission-"))
            .count(),
        1,
        "the minted token has the contents permission only"
    );
    let checkout = step_with("actions/checkout@");
    assert!(str_of(&checkout["with"]["token"]).contains("steps."));
    assert_eq!(str_of(&checkout["with"]["persist-credentials"]), "false");
    // The pull token goes to setup-nix; the push token only to the build step.
    let setup = step_with("metacraft-labs/devops-modules/.github/setup-nix@");
    assert_eq!(
        str_of(&setup["with"]["attic-token"]),
        "${{ secrets.ATTIC_PULL_TOKEN }}"
    );
    let build = img_steps
        .iter()
        .find(|s| s.get("run").map(str_of).is_some_and(|r| r.contains("nix-pkg-build.sh build")))
        .expect("a step builds through scripts/nix-pkg-build.sh");
    assert_eq!(
        str_of(&build["env"]["ATTIC_TOKEN"]),
        "${{ secrets.ATTIC_TOKEN }}",
        "the cache push uses the push token"
    );
    assert_eq!(
        img_steps
            .iter()
            .filter(|s| s.get("env").is_some_and(|e| e.get("ATTIC_TOKEN").is_some()))
            .count(),
        1,
        "only the build step holds the push token"
    );
    assert_eq!(str_of(&img["env"]["AH_BUILD_CHANNEL"]), "release");
    let build_run = str_of(&build["run"]);
    assert!(
        build_run.contains("ah-oss-hub-images-channel-release")
            && build_run.contains("matrix.system"),
        "the build is the release-channel image collection of the leg's system: {build_run}"
    );
    assert!(!build_run.contains("--no-push"));
    // The checksums (not the images) are uploaded as a workflow artifact.
    let upload = step_with("actions/upload-artifact@");
    assert!(str_of(&upload["with"]["path"]).contains("SHA256SUMS"));
    assert!(str_of(&upload["with"]["name"]).contains("matrix.system"));
    assert!(!str_of(&upload["with"]["path"]).contains("qcow2"));
    // The plan loop covers each launcher image exactly once: the legs are the
    // `provider:arch` words of the single plan step.
    let steps = jobs["image-plan"]["steps"].as_sequence().unwrap();
    let run: String = steps.iter().filter_map(|s| s.get("run")).map(str_of).collect();
    let legs: Vec<(String, String)> = run
        .split_whitespace()
        .filter_map(|w| w.split_once(':'))
        .filter(|(p, _)| p.chars().all(|c| c.is_ascii_lowercase()))
        .map(|(p, a)| (p.to_string(), a.trim_end_matches(';').to_string()))
        .collect();
    let want: Vec<(String, String)> = LAUNCHER_IMAGES
        .iter()
        .map(|r| {
            (
                provider_name(r.platform).to_string(),
                arch_name(r.arch).to_string(),
            )
        })
        .collect();
    assert_eq!(
        legs.iter().collect::<BTreeSet<_>>().len(),
        legs.len(),
        "a leg is listed twice"
    );
    assert_eq!(
        legs.iter().collect::<BTreeSet<_>>(),
        want.iter().collect::<BTreeSet<_>>(),
        "the plan loop must cover exactly the launcher images"
    );
    assert!(jobs["image-plan"].get("strategy").is_none());
    // Every script it names exists, and the plan step can only dry-run.
    for script in [
        "release/build_release_artifacts.py",
        "release/publish-images.sh",
    ] {
        let rel = format!("packaging/cloud-launchers/{script}");
        assert!(text.contains(&rel), "workflow runs {rel}");
        assert!(repo_root().join(&rel).is_file());
    }
    assert!(text.contains("--dry-run"));
}

/// Every relative link of a documentation file that points into
/// `packaging/cloud-launchers`, the workflow or the spec resolves to a file or
/// directory that exists.
#[cfg(unix)]
fn check_doc_links(doc_rel: &str) -> BTreeSet<String> {
    let doc = repo_root().join(doc_rel);
    let text = std::fs::read_to_string(&doc).unwrap();
    let base = doc.parent().unwrap();
    let mut targets = BTreeSet::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("](") {
        rest = &rest[i + 2..];
        let end = rest.find(')').unwrap();
        let target = rest[..end].split('#').next().unwrap().to_string();
        rest = &rest[end..];
        if target.starts_with("http") || target.is_empty() {
            continue;
        }
        let resolved = base.join(&target);
        assert!(
            resolved.exists(),
            "{doc_rel}: link target {target} does not exist"
        );
        if target.contains("packaging/cloud-launchers") {
            targets.insert(
                target.split("packaging/cloud-launchers/").nth(1).unwrap_or("").to_string(),
            );
        }
    }
    targets
}

/// The one Google Cloud launch link (2026-11-23: Deployment Manager is
/// replaced by Terraform opened in Cloud Shell). The repository is not owned
/// by Google, so Cloud Shell opens it WITHOUT the user's credentials.
#[cfg(unix)]
const GCP_CLOUD_SHELL_LINK: &str = "https://shell.cloud.google.com/cloudshell/editor?cloudshell_git_repo=https://github.com/agent-harbor/agent-harbor&cloudshell_git_branch=stable&cloudshell_workspace=packaging/cloud-launchers/terraform/gcp&cloudshell_tutorial=tutorial.md";

/// The browser-button URLs of the docs name only artifacts the release builds,
/// and each follows the console format the provider documents (retrieved
/// 2026-11-21; none of them was followed, see the milestone's Verification):
/// - AWS: <https://docs.aws.amazon.com/AWSCloudFormation/latest/UserGuide/cfn-console-create-stacks-quick-create-links.html>
///   (`#/stacks/create/review?templateURL=<S3 URL>&stackName=`; the template
///   must be in S3, so it is NOT a GitHub release URL).
/// - Google: <https://docs.cloud.google.com/shell/docs/open-in-cloud-shell>
///   (`shell.cloud.google.com/cloudshell/editor?cloudshell_git_repo=`,
///   `cloudshell_git_branch` (default master), `cloudshell_workspace`).
/// - Azure: <https://learn.microsoft.com/en-us/azure/azure-resource-manager/templates/deploy-to-azure-button>
///   (`portal.azure.com/#create/Microsoft.Template/uri/<URL-encoded ARM JSON>`).
/// - Oracle: <https://docs.oracle.com/en-us/iaas/Content/ResourceManager/Tasks/deploybutton.htm>
///   (`cloud.oracle.com/resourcemanager/stacks/create?zipUrl=<zip URL>`).
#[cfg(unix)]
fn check_button_urls(doc_rel: &str) {
    let original = std::fs::read_to_string(repo_root().join(doc_rel)).unwrap();
    // Percent-encoded and plain spellings of the same URL are scanned alike.
    let text = original.replace("%2F", "/");
    let mut seen = BTreeSet::new();
    for part in text.split("releases/latest/download/").skip(1) {
        let name: String =
            part.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '.').collect();
        assert!(
            RELEASE_ARTIFACTS.contains(&name.as_str()),
            "{doc_rel}: button loads unknown artifact {name}"
        );
        seen.insert(name);
    }
    // Azure and OCI load a GitHub release artifact; AWS loads an S3 mirror of
    // cloudformation.yaml (the pipeline does not publish that mirror yet).
    assert_eq!(
        seen,
        BTreeSet::from(["azuredeploy.json", "stack.zip"].map(String::from)),
        "{doc_rel}"
    );
    for expected in [
        "https://us-east-1.console.aws.amazon.com/cloudformation/home?region=us-east-1#/stacks/create/review?templateURL=https%3A%2F%2Fagent-harbor-releases.s3.us-east-1.amazonaws.com%2Flatest%2Fcloudformation.yaml&stackName=agent-harbor-hub",
        GCP_CLOUD_SHELL_LINK,
        "https://portal.azure.com/#create/Microsoft.Template/uri/https%3A%2F%2Fgithub.com%2Fagent-harbor%2Fagent-harbor%2Freleases%2Flatest%2Fdownload%2Fazuredeploy.json",
        "https://cloud.oracle.com/resourcemanager/stacks/create?zipUrl=https://github.com/agent-harbor/agent-harbor/releases/latest/download/stack.zip",
    ] {
        assert!(
            original.contains(expected),
            "{doc_rel} lacks the documented link {expected}"
        );
    }
    assert!(
        !original.contains("#/stacks/quickcreate"),
        "{doc_rel}: the pre-2025 quick-create fragment is not the documented one"
    );
    assert!(repo_root().join("packaging/cloud-launchers/terraform/gcp").is_dir());
    // The Cloud Shell link's parameters and target are exactly these (the
    // Google doc names `cloudshell_workspace`; `cloudshell_working_dir` is
    // documented as deprecated, so it must not appear).
    assert!(!original.contains("cloudshell_working_dir"), "{doc_rel}");
    assert!(
        !original.contains("deployment-manager deployments"),
        "{doc_rel}"
    );
    // The links that cannot work before the first release say so.
    assert!(
        text.contains("provisional"),
        "{doc_rel} must mark its launch links provisional"
    );
}

#[cfg(unix)]
fn check_docs(manifest: &serde_json::Value) {
    for doc in ["README.md", "docs/guides/self-hosted-cloud-launchers.md"] {
        let targets = check_doc_links(doc);
        // Each provider's launcher entrypoint is linked, and the manifest's
        // entrypoint list is the set of things the docs may link to.
        for (provider, files) in manifest["entrypoints"].as_object().unwrap() {
            // At least one of the provider's non-Terraform launcher files is linked.
            let launchers: Vec<&str> = files
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f.as_str().unwrap())
                .filter(|f| *f != format!("terraform/{provider}"))
                .collect();
            assert!(
                launchers.iter().any(|l| targets.contains(*l)),
                "{doc} does not link a {provider} launcher entrypoint ({launchers:?})"
            );
            // The guide has a Terraform quickstart per provider; the README
            // links the Terraform tree and shows one.
            let text = std::fs::read_to_string(repo_root().join(doc)).unwrap();
            if doc == "README.md" {
                assert!(text.contains("](./packaging/cloud-launchers/terraform/)"));
                assert!(text.contains("terraform apply"));
            } else {
                assert!(
                    targets.contains(&format!("terraform/{provider}/")),
                    "{doc} has no Terraform quickstart for {provider}"
                );
            }
        }
        check_button_urls(doc);
    }
    let guide =
        std::fs::read_to_string(repo_root().join("docs/guides/self-hosted-cloud-launchers.md"))
            .unwrap();
    // The guide's snippets name the variables the modules require (the ones
    // without a default), so a quickstart cannot drift from variables.tf.
    for (provider, vars) in [
        (
            "aws",
            &["vpc_id", "subnet_id", "ssh_cidr", "ssh_public_key"][..],
        ),
        (
            "gcp",
            &["project", "ssh_source_ranges", "ssh_public_key"][..],
        ),
        ("azure", &["ssh_source_ranges", "ssh_public_key"][..]),
        (
            "oci",
            &["compartment_ocid", "ssh_source_ranges", "ssh_public_key"][..],
        ),
        ("hetzner", &["ssh_source_ranges", "ssh_public_key"][..]),
        ("digitalocean", &["ssh_source_ranges", "ssh_public_key"][..]),
    ] {
        let body = tf::parse(&format!("terraform/{provider}/variables.tf"));
        for v in vars {
            assert_required_variable(&body, v);
            assert!(
                guide.contains(&format!("-var {v}="))
                    || guide.contains(&format!("-var '{v}="))
                    || guide.contains(&format!("-var \"{v}=")),
                "guide quickstart for {provider} omits required variable {v}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn test_cloud_launcher_release_manifest_and_doc_links() {
    let manifest = check_image_manifest();
    check_release_assembly();
    check_publish_plans();
    check_release_workflow();
    check_docs(&manifest);
}

// --- The image-id feed: published ids -> manifest -> template defaults -------
//
// `release/build_release_artifacts.py --apply-ids` is run for real, on a COPY
// of packaging/cloud-launchers (the repository tree is never written), with
// FIXTURE ids. No mock is involved and nothing is published: the real ids come
// from the external publish step, which this file does not establish.

/// The id-feed schema and the fixture rows: one id per `LAUNCHER_IMAGES` row.
#[cfg(unix)]
const IDS_SCHEMA: &str = "agent-harbor.cloud-launchers.image-ids.v1";

#[cfg(unix)]
fn fixture_id(provider: &str, arch: &str) -> &'static str {
    match (provider, arch) {
        ("aws", "x86_64") => "ami-0123456789abcdef0",
        ("aws", "arm64") => "ami-0fedcba9876543210",
        ("gcp", "x86_64") => {
            "https://www.googleapis.com/compute/v1/projects/agent-harbor-images/global/images/ah-oss-hub-x86-64-1-2-3"
        }
        ("gcp", "arm64") => {
            "https://www.googleapis.com/compute/v1/projects/agent-harbor-images/global/images/ah-oss-hub-arm64-1-2-3"
        }
        ("azure", "x86_64") => {
            "/CommunityGalleries/agent-harbor-images/Images/AgentHarborOssHub/Versions/1.2.3"
        }
        ("azure", "arm64") => {
            "/CommunityGalleries/agent-harbor-images/Images/AgentHarborOssHub-arm64/Versions/1.2.3"
        }
        ("oci", "x86_64") => "ocid1.image.oc1.eu-frankfurt-1.aaaaaaaaexamplex86",
        ("oci", "arm64") => "ocid1.image.oc1.eu-frankfurt-1.aaaaaaaaexamplearm",
        ("hetzner", "x86_64") => "123456789",
        ("hetzner", "arm64") => "123456790",
        ("digitalocean", "x86_64") => "200000001",
        other => panic!("no fixture id for {other:?}"),
    }
}

/// An ids document for every launcher image row: the fixture id (or null).
#[cfg(unix)]
fn ids_doc(release: &str, published: bool) -> serde_json::Value {
    let rows: Vec<_> = LAUNCHER_IMAGES
        .iter()
        .map(|r| {
            let (p, a) = (provider_name(r.platform), arch_name(r.arch));
            serde_json::json!({
                "provider": p,
                "arch": a,
                "id": if published { serde_json::json!(fixture_id(p, a)) } else { serde_json::Value::Null },
            })
        })
        .collect();
    serde_json::json!({"schema": IDS_SCHEMA, "release": release, "images": rows})
}

#[cfg(unix)]
fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.path().is_dir() {
            copy_tree(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), &dest).unwrap();
        }
    }
}

/// path -> sha256 of every file below `dir`.
#[cfg(unix)]
fn digests(dir: &std::path::Path) -> BTreeMap<String, String> {
    files_below(dir)
        .into_iter()
        .map(|f| {
            let d = sha256_hex(&std::fs::read(dir.join(&f)).unwrap());
            (f, d)
        })
        .collect()
}

/// Run the copy's generator with `args`.
#[cfg(unix)]
fn run_copy_generator(
    copy: &std::path::Path,
    args: &[&std::ffi::OsStr],
) -> (Option<i32>, String, String) {
    let script = copy.join("release/build_release_artifacts.py");
    let mut all: Vec<&std::ffi::OsStr> = vec!["-I".as_ref(), script.as_os_str()];
    all.extend_from_slice(args);
    run_tool("python3", &all)
}

#[cfg(unix)]
fn write_ids(dir: &std::path::Path, name: &str, text: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

/// Everything the feed must refuse writes nothing, and says why.
#[cfg(unix)]
fn check_image_ids_refusals() {
    let work = tempfile::tempdir().unwrap();
    let copy = work.path().join("cl");
    copy_tree(&root(), &copy);
    let before = digests(&copy);

    let mutate = |f: &dyn Fn(&mut serde_json::Value)| {
        let mut d = ids_doc("v1.2.3", true);
        f(&mut d);
        d.to_string()
    };
    let set_id = |d: &mut serde_json::Value, idx: usize, id: serde_json::Value| {
        d["images"][idx]["id"] = id;
    };
    let idx = |p: &str, a: &str| {
        LAUNCHER_IMAGES
            .iter()
            .position(|r| provider_name(r.platform) == p && arch_name(r.arch) == a)
            .unwrap()
    };

    let mut cases: Vec<(&str, String, &str)> = vec![
        ("not json", "{".into(), "not valid JSON"),
        ("json array", "[]".into(), "exactly"),
        (
            "nan",
            mutate(&|_| {}).replace("\"v1.2.3\"", "NaN"),
            "not valid JSON",
        ),
        (
            "wrong schema",
            mutate(&|d| d["schema"] = "x.v2".into()),
            "unsupported ids schema",
        ),
        (
            "extra top key",
            mutate(&|d| d["extra"] = 1.into()),
            "exactly",
        ),
        (
            "bad release tag",
            mutate(&|d| d["release"] = "1.2.3".into()),
            "release tag",
        ),
        (
            "ids with unreleased",
            mutate(&|d| d["release"] = "unreleased".into()),
            "real release tag",
        ),
        (
            "unknown row",
            mutate(&|d| {
                d["images"].as_array_mut().unwrap().push(
                    serde_json::json!({"provider": "digitalocean", "arch": "arm64", "id": "1"}),
                )
            }),
            "unknown image row",
        ),
        (
            "unknown provider",
            mutate(&|d| d["images"][0]["provider"] = "ovh".into()),
            "unknown image row",
        ),
        (
            "missing row",
            mutate(&|d| {
                d["images"].as_array_mut().unwrap().pop();
            }),
            "missing rows",
        ),
        (
            "duplicate row",
            mutate(&|d| {
                let first = d["images"][0].clone();
                d["images"].as_array_mut().unwrap().push(first);
            }),
            "duplicate row",
        ),
        (
            "partial (one null)",
            mutate(&|d| set_id(d, 0, serde_json::Value::Null)),
            "partial ids file",
        ),
        (
            "row with extra key",
            mutate(&|d| d["images"][0]["note"] = "x".into()),
            "exactly",
        ),
        (
            "numeric id",
            mutate(&|d| set_id(d, idx("hetzner", "x86_64"), 123.into())),
            "ASCII string or null",
        ),
        (
            "azure id of the other architecture's definition",
            mutate(&|d| {
                set_id(
                    d,
                    idx("azure", "x86_64"),
                    fixture_id("azure", "arm64").into(),
                )
            }),
            "not a version of",
        ),
        (
            "azure id of another gallery",
            mutate(&|d| {
                set_id(
                    d,
                    idx("azure", "x86_64"),
                    "/CommunityGalleries/evil/Images/AgentHarborOssHub/Versions/1.2.3".into(),
                )
            }),
            "not a version of",
        ),
    ];
    // A malformed id per provider, including injection attempts: quote,
    // newline (also trailing), whitespace, shell and HCL metacharacters.
    let bad: [(&str, &[&str]); 6] = [
        (
            "aws",
            &[
                "ami-xyz",
                "ami-0123456789abcdef0\n",
                "AMI-0123456789abcdef0",
                "ami-0123456789abcdef0 ",
            ],
        ),
        (
            "gcp",
            &[
                "ah-oss-hub",
                "https://www.googleapis.com/compute/v1/projects/p/global/images/x",
                "https://www.googleapis.com/compute/v1/projects/agent-harbor-images/global/images/a\";x",
            ],
        ),
        (
            "azure",
            &[
                "latest",
                "/CommunityGalleries/agent-harbor-images/Images/AgentHarborOssHub/Versions/latest",
                "/CommunityGalleries/agent-harbor-images/Images/AgentHarborOssHub/Versions/1.2.3\"\n  x = 1",
            ],
        ),
        (
            "oci",
            &[
                "agent-harbor-oss-hub-x86_64",
                "ocid1.instance.oc1..aaaa",
                "ocid1.image.oc1..aaaa$(id)",
            ],
        ),
        ("hetzner", &["abc", "12 3", "1\"; rm -rf /", "123\n", ""]),
        (
            "digitalocean",
            &[
                "agent-harbor-oss-hub",
                "12${var.x}",
                "2000000010000000000000",
                "٣",
            ],
        ),
    ];
    for (provider, values) in bad {
        let arch_rows: Vec<&str> = if provider == "digitalocean" {
            vec!["x86_64"]
        } else {
            vec!["x86_64", "arm64"]
        };
        for arch in arch_rows {
            for v in values {
                let i = idx(provider, arch);
                cases.push((
                    "bad id syntax",
                    mutate(&|d| set_id(d, i, (*v).into())),
                    "image id",
                ));
            }
        }
    }
    // Azure rows get the ref-prefix message for ids that are well formed but
    // foreign; the syntax message covers the rest, so accept either wording.
    for (name, text, needle) in &cases {
        let f = write_ids(work.path(), "ids.json", text);
        let (code, out, err) = run_copy_generator(&copy, &["--apply-ids".as_ref(), f.as_os_str()]);
        assert_eq!(code, Some(2), "{name}: must be refused ({out}{err})");
        assert!(out.is_empty(), "{name}: a refusal prints no report: {out}");
        let hint_ok = err.contains(needle)
            || (*needle == "image id" && (err.contains("is not a ") || err.contains("ASCII")));
        assert!(hint_ok, "{name}: stderr lacks {needle:?}: {err}");
        assert_eq!(
            digests(&copy),
            before,
            "{name}: a refusal must write nothing"
        );
        // The same input in assembly mode creates no output directory.
        let out_dir = work.path().join("out");
        let (code, _, _) = run_copy_generator(
            &copy,
            &[
                "--ids".as_ref(),
                f.as_os_str(),
                "--out".as_ref(),
                out_dir.as_os_str(),
            ],
        );
        assert_eq!(code, Some(2), "{name}: assembly must refuse too");
        assert!(!out_dir.exists(), "{name}: assembly created its output");
    }

    // A missing file, and --apply-ids with another option.
    let missing = work.path().join("nope.json");
    let (code, _, err) = run_copy_generator(&copy, &["--apply-ids".as_ref(), missing.as_os_str()]);
    assert_eq!(code, Some(2), "{err}");
    let good = write_ids(
        work.path(),
        "good.json",
        &ids_doc("v1.2.3", true).to_string(),
    );
    let (code, _, _) = run_copy_generator(
        &copy,
        &[
            "--apply-ids".as_ref(),
            good.as_os_str(),
            "--tag".as_ref(),
            "v1.2.3".as_ref(),
        ],
    );
    assert_eq!(code, Some(2));
    // --tag must agree with the file's release.
    let out_dir = work.path().join("out2");
    let (code, _, err) = run_copy_generator(
        &copy,
        &[
            "--ids".as_ref(),
            good.as_os_str(),
            "--tag".as_ref(),
            "v9.9.9".as_ref(),
            "--out".as_ref(),
            out_dir.as_os_str(),
        ],
    );
    assert_eq!(code, Some(2), "{err}");
    assert!(!out_dir.exists());
    assert_eq!(digests(&copy), before);

    // A template default someone edited is neither the committed value nor an
    // id: valid input is still refused, and nothing (not even the manifest)
    // is written.
    let tf = copy.join("terraform/digitalocean/variables.tf");
    let edited = std::fs::read_to_string(&tf).unwrap().replace(
        "default     = \"agent-harbor-oss-hub\"",
        "default     = \"evil\"",
    );
    std::fs::write(&tf, edited).unwrap();
    let before_edit = digests(&copy);
    let (code, _, err) = run_copy_generator(&copy, &["--apply-ids".as_ref(), good.as_os_str()]);
    assert_eq!(code, Some(2), "{err}");
    assert!(
        err.contains("neither the committed value nor an image id"),
        "{err}"
    );
    assert_eq!(
        digests(&copy),
        before_edit,
        "a refused apply wrote something"
    );
}

/// The hcl default of `variable "<name>"` in a Terraform file.
#[cfg(unix)]
fn tf_variable_default(text: &str, name: &str) -> String {
    let body = hcl::parse(text).expect("valid HCL");
    let var = body
        .blocks()
        .find(|b| b.identifier() == "variable" && b.labels().iter().any(|l| l.as_str() == name))
        .unwrap_or_else(|| panic!("variable {name}"));
    match var.body().attributes().find(|a| a.key() == "default").unwrap().expr() {
        hcl::Expression::String(s) => s.clone(),
        other => panic!("default of {name} is {other:?}"),
    }
}

/// Applying fixture ids fills the manifest and exactly the template defaults
/// that take an id; the rest of the tree stays byte-identical.
#[cfg(unix)]
fn check_image_ids_apply() {
    let work = tempfile::tempdir().unwrap();
    let copy = work.path().join("cl");
    copy_tree(&root(), &copy);
    let before = digests(&copy);
    let repo_before = digests(&root());
    let ids = write_ids(
        work.path(),
        "ids.json",
        &ids_doc("v1.2.3", true).to_string(),
    );

    let (code, out, err) = run_copy_generator(&copy, &["--apply-ids".as_ref(), ids.as_os_str()]);
    assert_eq!(code, Some(0), "{err}");

    // The manifest: the unreleased one with the release and every id filled in.
    let m: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(copy.join("image-manifest.json")).unwrap())
            .unwrap();
    assert_eq!(m["release"], "v1.2.3");
    let mut unreleased = json("image-manifest.json");
    for row in unreleased["images"].as_array_mut().unwrap() {
        let id = fixture_id(
            row["provider"].as_str().unwrap(),
            row["arch"].as_str().unwrap(),
        );
        row["id"] = id.into();
    }
    unreleased["release"] = "v1.2.3".into();
    assert_eq!(
        m, unreleased,
        "the manifest differs from the committed one only in release and ids"
    );
    // The assembly path writes the same manifest, byte for byte.
    let asm = work.path().join("asm");
    let (code, asm_out, err) = run_copy_generator(
        &copy,
        &[
            "--ids".as_ref(),
            ids.as_os_str(),
            "--out".as_ref(),
            asm.as_os_str(),
            "--manifest-only".as_ref(),
        ],
    );
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(
        std::fs::read(asm.join("image-manifest.json")).unwrap(),
        std::fs::read(copy.join("image-manifest.json")).unwrap()
    );
    assert_eq!(asm_out, out, "both modes print the same report");

    // Exactly the manifest and the two template defaults changed.
    let after = digests(&copy);
    let changed: BTreeSet<&str> = after
        .iter()
        .filter(|(f, d)| before.get(*f) != Some(*d))
        .map(|(f, _)| f.as_str())
        .collect();
    assert_eq!(
        changed,
        BTreeSet::from([
            "image-manifest.json",
            "terraform/azure/variables.tf",
            "terraform/digitalocean/variables.tf",
        ])
    );
    assert_eq!(
        after.keys().collect::<Vec<_>>(),
        before.keys().collect::<Vec<_>>()
    );

    // Those two files differ from the committed ones in the default line only,
    // and the new default is the x86_64 fixture id.
    let az_id = fixture_id("azure", "x86_64");
    let az_old = read("terraform/azure/variables.tf");
    let az_new = std::fs::read_to_string(copy.join("terraform/azure/variables.tf")).unwrap();
    assert_eq!(
        az_new,
        az_old.replace(
            "\"/communityGalleries/agent-harbor-images/images/AgentHarborOssHub/versions/latest\"",
            &format!("\"{az_id}\"")
        )
    );
    assert_eq!(tf_variable_default(&az_new, "image_id"), az_id);
    let do_old = read("terraform/digitalocean/variables.tf");
    let do_new = std::fs::read_to_string(copy.join("terraform/digitalocean/variables.tf")).unwrap();
    assert_eq!(
        do_new,
        do_old.replacen(
            "default     = \"agent-harbor-oss-hub\"",
            "default     = \"200000001\"",
            1
        )
    );
    assert_eq!(tf_variable_default(&do_new, "image"), "200000001");
    // The name-based paths of every other template are untouched (byte-identical,
    // per the changed set): spell out the ones the spec names.
    for rel in [
        "aws/cloudformation.yaml",
        "terraform/aws/variables.tf",
        "terraform/gcp/variables.tf",
        "azure/main.bicep",
        "azure/azuredeploy.json",
        "oci/main.tf",
        "terraform/oci/variables.tf",
        "terraform/hetzner/variables.tf",
        "hetzner/launch-hcloud.sh",
    ] {
        assert_eq!(before[rel], after[rel], "{rel} must not change");
    }

    // The report names what consumes each id; AWS gets the SSM command for the
    // external publish step, rows without a default say how to pass the id.
    assert_eq!(out.lines().count(), LAUNCHER_IMAGES.len(), "{out}");
    assert!(out.contains(
        "aws/x86_64: external: aws ssm put-parameter --name /agent-harbor/oss-hub/ami/x86_64/latest \
         --type String --data-type aws:ec2:image --overwrite --value ami-0123456789abcdef0"
    ), "{out}");
    assert!(out.contains("aws/arm64: external: aws ssm put-parameter --name /agent-harbor/oss-hub/ami/arm64/latest"), "{out}");
    assert!(
        out.contains(&format!(
            "azure/x86_64: default of terraform/azure/variables.tf = {az_id}"
        )),
        "{out}"
    );
    assert!(
        out.contains("azure/arm64: no default: pass -var image_id="),
        "{out}"
    );
    assert!(
        out.contains(
            "digitalocean/x86_64: default of terraform/digitalocean/variables.tf = 200000001"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "oci/x86_64: no default (an OCID is per region): pass -var image_ocid=ocid1.image."
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "hetzner/arm64: no default (a snapshot id is per project): pass -var image_id=123456790"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "gcp/x86_64: no default: the image family agent-harbor-oss-hub resolves to https://"
        ),
        "{out}"
    );

    // Applying again is a no-op.
    let (code, out2, err) = run_copy_generator(&copy, &["--apply-ids".as_ref(), ids.as_os_str()]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out2, out);
    assert_eq!(digests(&copy), after, "apply is idempotent");

    // A full assembly with ids ships the same artifacts as without (no shipped
    // artifact carries a rewritten default) plus the manifest with the ids.
    let plain = work.path().join("plain");
    let full = work.path().join("full");
    let pristine = work.path().join("pristine");
    copy_tree(&root(), &pristine);
    let (c1, _, e1) = run_copy_generator(
        &pristine,
        &[
            "--tag".as_ref(),
            "v1.2.3".as_ref(),
            "--out".as_ref(),
            plain.as_os_str(),
        ],
    );
    let (c2, _, e2) = run_copy_generator(
        &copy,
        &[
            "--ids".as_ref(),
            ids.as_os_str(),
            "--out".as_ref(),
            full.as_os_str(),
        ],
    );
    assert_eq!((c1, c2), (Some(0), Some(0)), "{e1}{e2}");
    for f in RELEASE_ARTIFACTS {
        assert_eq!(
            std::fs::read(plain.join(f)).unwrap(),
            std::fs::read(full.join(f)).unwrap(),
            "{f}: ids change no shipped artifact"
        );
    }
    assert!(
        std::fs::read_to_string(full.join("image-manifest.json"))
            .unwrap()
            .contains("ami-0123456789abcdef0")
    );

    // The rewritten copy still passes the real offline validators when they
    // are installed (`bicep build` must still equal azuredeploy.json,
    // `tofu validate`, `cfn-lint`, `packer validate`; a missing tool skips
    // unless AH_REQUIRE_CLOUD_VALIDATORS is set). The cloud-init renderer
    // comparison is not repeated: the first-boot documents are in files the
    // feed leaves byte-identical (asserted above).
    let tools = ["tofu", "cfn-lint", "bicep", "packer"].map(validator);
    if tools.iter().all(Option::is_some) {
        let (code, out, err) = run_tool("bash", &[copy.join("validate-offline.sh").as_os_str()]);
        assert_eq!(
            code,
            Some(0),
            "validate-offline.sh on the rewritten copy: {out}{err}"
        );
    }

    // The repository tree was never touched.
    assert_eq!(digests(&root()), repo_before);
}

/// Applying all-null ids restores the committed state byte for byte, from any
/// state the feed can produce.
#[cfg(unix)]
fn check_image_ids_round_trip() {
    let work = tempfile::tempdir().unwrap();
    let copy = work.path().join("cl");
    copy_tree(&root(), &copy);
    let before = digests(&copy);
    let applied = write_ids(work.path(), "a.json", &ids_doc("v1.2.3", true).to_string());
    let reverted = write_ids(
        work.path(),
        "r.json",
        &ids_doc("unreleased", false).to_string(),
    );

    // The unreleased no-ids output is the committed tree: reverting a pristine
    // tree changes nothing.
    let (code, out, err) =
        run_copy_generator(&copy, &["--apply-ids".as_ref(), reverted.as_os_str()]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.lines().all(|l| l.ends_with("unpublished")), "{out}");
    assert_eq!(digests(&copy), before);

    for _ in 0..2 {
        let (code, _, err) =
            run_copy_generator(&copy, &["--apply-ids".as_ref(), applied.as_os_str()]);
        assert_eq!(code, Some(0), "{err}");
        assert_ne!(digests(&copy), before);
        let (code, _, err) =
            run_copy_generator(&copy, &["--apply-ids".as_ref(), reverted.as_os_str()]);
        assert_eq!(code, Some(0), "{err}");
        assert_eq!(
            digests(&copy),
            before,
            "apply then revert is byte-identical"
        );
    }
    // The committed manifest is also what an all-null `unreleased` assembly writes.
    assert_eq!(
        std::fs::read_to_string(copy.join("image-manifest.json")).unwrap(),
        read("image-manifest.json")
    );
}

#[cfg(unix)]
#[test]
fn test_cloud_launcher_image_ids_refusals_write_nothing() {
    check_image_ids_refusals();
}

#[cfg(unix)]
#[test]
fn test_cloud_launcher_image_ids_fill_manifest_and_template_defaults() {
    check_image_ids_apply();
}

#[cfg(unix)]
#[test]
fn test_cloud_launcher_image_ids_round_trip_to_committed_files() {
    check_image_ids_round_trip();
}

/// One-Click-Cloud-Launchers § Runtime Selection, section 7 (decision A,
/// stage 7): one image per architecture serves every launch, so the separate
/// PostgreSQL image variant must not exist anywhere a launcher, the release
/// job or the flake could reach it. The test reads the real committed files
/// (no mock): the launcher templates and scripts, the release workflow and
/// the flake module that defines the images.
#[test]
fn test_no_postgresql_image_variant_exists() {
    fn files_under(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files_under(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    files_under(&repo.join("packaging/cloud-launchers"), &mut files);
    files.push(repo.join(".github/workflows/cloud-launcher-release.yml"));
    files.push(repo.join("nix/ah-oss-hub-images.nix"));
    let mut offenders = Vec::new();
    for path in files {
        // Generated or binary files cannot name the variant in a way that
        // matters; skip what is not UTF-8 text.
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (n, line) in text.lines().enumerate() {
            if line.contains("ah-oss-hub-postgresql")
                || line.contains("ah-oss-hub-image-postgresql")
            {
                offenders.push(format!("{}:{}: {line}", path.display(), n + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "the PostgreSQL image variant is retired (one image selects the database at boot):\n{}",
        offenders.join("\n")
    );
    // The release manifest has one row per provider and architecture.
    let manifest = json("image-manifest.json");
    let text = manifest.to_string();
    assert!(
        !text.contains("postgres"),
        "image-manifest.json names a PostgreSQL image"
    );
}

// ---------------------------------------------------------------------------
// M8: recovering a hub onto a retained data volume
// (specs/One-Click-Cloud-Launchers.md § "Recovering a hub onto a retained data
// volume")
// ---------------------------------------------------------------------------

/// How a module attaches its data volume to the instance.
enum VolumeAttach {
    /// A resource of its own: `(type, name, attribute naming the volume)`.
    Resource(&'static str, &'static str, &'static str),
    /// A nested block of the instance resource: `(block, attribute)`.
    InstanceBlock(&'static str, &'static str),
    /// A list attribute of the instance resource naming the volumes.
    InstanceList(&'static str),
}

/// One provider module, as the M8 test plans it.
struct RetainedVolumeCase {
    cloud: &'static str,
    /// The resource that creates the data volume: `(type, name)`.
    volume: (&'static str, &'static str),
    /// The instance resource: `(type, name)`.
    instance: (&'static str, &'static str),
    attach: VolumeAttach,
    /// A well-formed ID of an existing volume, in the provider's format.
    existing_id: &'static str,
    /// The data source that reads the named volume (always named `existing`)
    /// and the attribute of it that the instance's precondition compares with
    /// the instance's region or zone (DigitalOcean's data source finds a
    /// volume by name in a region, so there the ID of the volume found is
    /// compared with the input; Hetzner's reads the project's volumes, whose
    /// computed objects carry each volume's location, because the
    /// single-volume data source declares `location` an argument only).
    check: (&'static str, &'static str),
    /// The data source `(type, name, attribute)` whose attribute tells whether
    /// the named volume is attached to an instance, which a precondition of
    /// the instance refuses. `None`: the provider exposes no attachment state
    /// (Azure's `azurerm`), so the attachment itself fails, after the VM is
    /// created (the spec's recovery section says so).
    detached: Option<(&'static str, &'static str, &'static str)>,
}

fn retained_volume_cases() -> Vec<RetainedVolumeCase> {
    use VolumeAttach::*;
    vec![
        RetainedVolumeCase {
            cloud: "aws",
            volume: ("aws_ebs_volume", "data"),
            instance: ("aws_instance", "hub"),
            attach: Resource("aws_volume_attachment", "data", "volume_id"),
            existing_id: "vol-0123456789abcdef0",
            check: ("aws_ebs_volume", "availability_zone"),
            detached: Some(("aws_ebs_volumes", "existing_detached", "ids")),
        },
        RetainedVolumeCase {
            cloud: "gcp",
            volume: ("google_compute_disk", "data"),
            instance: ("google_compute_instance", "hub"),
            attach: InstanceBlock("attached_disk", "source"),
            existing_id: "projects/ah-project/zones/europe-west1-b/disks/agent-harbor-hub-data",
            check: ("google_compute_disk", "zone"),
            detached: Some(("google_compute_disk", "existing", "users")),
        },
        RetainedVolumeCase {
            cloud: "azure",
            volume: ("azurerm_managed_disk", "data"),
            instance: ("azurerm_linux_virtual_machine", "hub"),
            attach: Resource(
                "azurerm_virtual_machine_data_disk_attachment",
                "data",
                "managed_disk_id",
            ),
            existing_id: "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Compute/disks/agent-harbor-hub-data",
            // The region comes from data.azurerm_resources.existing_disk
            // (azurerm_managed_disk has no `location` at the module's minimum
            // provider release); the zones from the disk itself.
            check: ("azurerm_managed_disk", "zones"),
            detached: None,
        },
        RetainedVolumeCase {
            cloud: "oci",
            volume: ("oci_core_volume", "data"),
            instance: ("oci_core_instance", "hub"),
            attach: Resource("oci_core_volume_attachment", "data", "volume_id"),
            existing_id: "ocid1.volume.oc1.eu-frankfurt-1.abtheljexampleexampleexample",
            check: ("oci_core_volume", "availability_domain"),
            detached: Some((
                "oci_core_volume_attachments",
                "existing",
                "volume_attachments",
            )),
        },
        RetainedVolumeCase {
            cloud: "hetzner",
            volume: ("hcloud_volume", "data"),
            instance: ("hcloud_server", "hub"),
            attach: Resource("hcloud_volume_attachment", "data", "volume_id"),
            existing_id: "100123456",
            check: ("hcloud_volumes", "volumes"),
            detached: Some(("hcloud_volumes", "existing", "volumes")),
        },
        RetainedVolumeCase {
            cloud: "digitalocean",
            volume: ("digitalocean_volume", "data"),
            instance: ("digitalocean_droplet", "hub"),
            attach: InstanceList("volume_ids"),
            existing_id: "506f78a4-e098-11e5-ad9f-000f53306ae1",
            check: ("digitalocean_volume", "id"),
            detached: Some(("digitalocean_volume", "existing", "droplet_ids")),
        },
    ]
}

/// What a module plans for one set of inputs, worked out from its text with
/// hcl-rs's expression evaluator: the number of instances of every `resource`
/// and `data` block (its `count`, or one), and the values of the expressions
/// the test asks about.
///
/// This is the part of `terraform plan` the M8 obligation is about (which
/// resources exist and which volume the attachment names), done offline: a
/// real plan needs the provider plugins and, for the data sources, a cloud
/// account. Variables take their defaults unless given; a variable without a
/// default is given its own name as a string. Locals are evaluated as far as
/// they can be without the providers. A resource stands for its planned
/// instances as objects with a symbolic `id` (`<type>.<name>[<i>].id`, the
/// value Terraform knows only after apply), so an expression that picks the
/// created volume evaluates to that symbol. Any `count` that cannot be
/// evaluated fails the test, because a real plan could not decide it either.
struct StaticPlan {
    main: hcl::Body,
    vars: hcl::Map<String, hcl::Value>,
    locals: hcl::Map<String, hcl::Value>,
    resources: hcl::Map<String, hcl::Value>,
    data: hcl::Map<String, hcl::Value>,
    counts: BTreeMap<(String, String, String), u64>,
}

impl StaticPlan {
    fn new(dir: &str, inputs: &[(&str, &str)]) -> StaticPlan {
        let main = tf::parse(&format!("{dir}/main.tf"));
        let variables = tf::parse(&format!("{dir}/variables.tf"));
        let mut plan = StaticPlan {
            main,
            vars: hcl::Map::new(),
            locals: hcl::Map::new(),
            resources: hcl::Map::new(),
            data: hcl::Map::new(),
            counts: BTreeMap::new(),
        };
        for v in tf::blocks(&variables, "variable") {
            let name = v.labels()[0].as_str().to_string();
            let value = match inputs.iter().find(|(k, _)| *k == name) {
                Some((_, given)) => hcl::Value::String(given.to_string()),
                None if tf::has_attr(v.body(), "default") => plan
                    .eval(tf::attr(v.body(), "default"))
                    .unwrap_or_else(|e| panic!("{dir}: default of {name} does not evaluate: {e}")),
                None => hcl::Value::String(name.clone()),
            };
            plan.vars.insert(name, value);
        }
        for (k, _) in inputs {
            assert!(plan.vars.contains_key(*k), "{dir} declares variable {k}");
        }
        plan.settle_locals();
        let blocks: Vec<hcl::Block> = plan.main.blocks().cloned().collect();
        for b in &blocks {
            let kind = b.identifier().to_string();
            if kind != "resource" && kind != "data" {
                continue;
            }
            let ty = b.labels()[0].as_str().to_string();
            let name = b.labels()[1].as_str().to_string();
            let counted = tf::has_attr(b.body(), "count");
            assert!(
                !tf::has_attr(b.body(), "for_each"),
                "{dir}: {kind} {ty}.{name} uses for_each, which this plan does not evaluate"
            );
            let n = if counted {
                match plan.eval(tf::attr(b.body(), "count")) {
                    Ok(hcl::Value::Number(n)) => n.as_u64().expect("count is a whole number"),
                    Ok(other) => panic!("{dir}: count of {ty}.{name} is {other:?}"),
                    Err(e) => panic!("{dir}: count of {ty}.{name} does not evaluate: {e}"),
                }
            } else {
                1
            };
            let prefix = if kind == "data" { "data." } else { "" };
            let instance = |i: Option<u64>| {
                let at = i.map(|i| format!("[{i}]")).unwrap_or_default();
                let mut o = hcl::Map::new();
                o.insert(
                    "id".to_string(),
                    hcl::Value::String(format!("{prefix}{ty}.{name}{at}.id")),
                );
                hcl::Value::Object(o)
            };
            let value = if counted {
                hcl::Value::Array((0..n).map(|i| instance(Some(i))).collect())
            } else {
                instance(None)
            };
            let table = if kind == "data" {
                &mut plan.data
            } else {
                &mut plan.resources
            };
            match table.entry(ty.clone()).or_insert_with(|| hcl::Value::Object(hcl::Map::new())) {
                hcl::Value::Object(by_name) => {
                    by_name.insert(name.clone(), value);
                }
                _ => unreachable!(),
            }
            plan.counts.insert((kind, ty, name), n);
        }
        plan.settle_locals();
        plan
    }

    fn context(&self) -> hcl::eval::Context<'_> {
        let mut ctx = hcl::eval::Context::new();
        ctx.declare_var("var", hcl::Value::Object(self.vars.clone()));
        ctx.declare_var("local", hcl::Value::Object(self.locals.clone()));
        ctx.declare_var("data", hcl::Value::Object(self.data.clone()));
        for (ty, by_name) in &self.resources {
            ctx.declare_var(ty.as_str(), by_name.clone());
        }
        ctx
    }

    fn eval(&self, e: &hcl::Expression) -> Result<hcl::Value, String> {
        use hcl::eval::Evaluate;
        e.evaluate(&self.context()).map_err(|e| e.to_string())
    }

    /// Evaluates every local that can be evaluated now, until no more can.
    fn settle_locals(&mut self) {
        let attrs: Vec<hcl::Attribute> = tf::blocks(&self.main, "locals")
            .iter()
            .flat_map(|b| b.body().attributes().cloned().collect::<Vec<_>>())
            .collect();
        loop {
            let mut progressed = false;
            for a in &attrs {
                if self.locals.contains_key(a.key()) {
                    continue;
                }
                if let Ok(v) = self.eval(a.expr()) {
                    self.locals.insert(a.key().to_string(), v);
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
    }

    fn count(&self, kind: &str, ty: &str, name: &str) -> u64 {
        *self
            .counts
            .get(&(kind.to_string(), ty.to_string(), name.to_string()))
            .unwrap_or(&0)
    }

    /// Planned instances of every resource of type `ty`, whatever its name.
    fn count_of_type(&self, ty: &str) -> u64 {
        self.counts
            .iter()
            .filter(|((kind, t, _), _)| kind == "resource" && t == ty)
            .map(|(_, n)| n)
            .sum()
    }

    fn block(&self, ty: &str, name: &str) -> &hcl::Block {
        tf::labeled(&self.main, "resource", &[ty, name])
    }

    /// The volume IDs the module attaches to the instance.
    fn attached(&self, case: &RetainedVolumeCase) -> Vec<String> {
        let string = |v: hcl::Value| match v {
            hcl::Value::String(s) => s,
            other => panic!("{}: an attached volume is {other:?}", case.cloud),
        };
        let eval = |e: &hcl::Expression| {
            self.eval(e)
                .unwrap_or_else(|err| panic!("{}: attachment does not evaluate: {err}", case.cloud))
        };
        let instance = self.block(case.instance.0, case.instance.1);
        match case.attach {
            VolumeAttach::Resource(ty, name, attr) => {
                let n = self.count("resource", ty, name);
                assert!(n <= 1, "{}: {ty}.{name} plans {n} attachments", case.cloud);
                if n == 0 {
                    return vec![];
                }
                let att = self.block(ty, name);
                // Never a forced detach: the volume fences the former instance
                // by being attached to it.
                assert!(
                    !tf::has_attr(att.body(), "force_detach")
                        || tf::text(tf::attr(att.body(), "force_detach")) == "false",
                    "{}: the attachment never force-detaches",
                    case.cloud
                );
                vec![string(eval(tf::attr(att.body(), attr)))]
            }
            VolumeAttach::InstanceBlock(block, attr) => tf::blocks(instance.body(), block)
                .into_iter()
                .map(|b| string(eval(tf::attr(b.body(), attr))))
                .collect(),
            VolumeAttach::InstanceList(attr) => match eval(tf::attr(instance.body(), attr)) {
                hcl::Value::Array(items) => items.into_iter().map(string).collect(),
                other => panic!("{}: {attr} is {other:?}", case.cloud),
            },
        }
    }
}

/// M8 verification: every provider module and every 1-click template takes an
/// existing data volume. With `existing_data_volume_id` set a module plans no
/// data-volume resource and one attachment, of the named volume, and reads the
/// volume to check its region and zone, and (except on Azure) that it is not
/// attached, in preconditions of the instance; without it the module plans its
/// volume as before. Each template exposes the equivalent parameter and creates
/// no volume when it is set. The mock-provider plans that exercise those
/// preconditions are terraform-tests/<cloud>.tftest.hcl, run by
/// validate-offline.sh (this test checks that they exist).
#[test]
fn test_cloud_launcher_existing_data_volume_input() {
    for case in retained_volume_cases() {
        let dir = format!("terraform/{}", case.cloud);
        let (vty, vname) = case.volume;

        // The input exists and is unset by default.
        let vars = tf::parse(&format!("{dir}/variables.tf"));
        let input = tf::blocks(&vars, "variable")
            .into_iter()
            .find(|b| b.labels()[0].as_str() == "existing_data_volume_id")
            .unwrap_or_else(|| panic!("{dir}: no variable existing_data_volume_id"));
        assert_eq!(
            tf::text(tf::attr(input.body(), "default")),
            "",
            "{dir}: existing_data_volume_id is unset by default"
        );
        assert!(
            !tf::blocks(input.body(), "validation").is_empty(),
            "{dir}: existing_data_volume_id is validated"
        );

        // Without the input: the volume is planned as today, attached once.
        let fresh = StaticPlan::new(&dir, &[]);
        assert_eq!(
            fresh.count("resource", vty, vname),
            1,
            "{dir}: without existing_data_volume_id the module creates its volume"
        );
        assert_eq!(fresh.count_of_type(vty), 1, "{dir}: one data volume");
        assert!(
            prevent_destroy(fresh.block(vty, vname)),
            "{dir}: the created volume keeps prevent_destroy"
        );
        assert_eq!(
            fresh.attached(&case),
            [format!("{vty}.{vname}[0].id")],
            "{dir}: without the input the created volume is attached"
        );

        // With the input: no volume resource, one attachment of the named ID.
        let recover = StaticPlan::new(&dir, &[("existing_data_volume_id", case.existing_id)]);
        assert_eq!(
            recover.count_of_type(vty),
            0,
            "{dir}: with existing_data_volume_id no data volume is planned"
        );
        assert_eq!(
            recover.attached(&case),
            [case.existing_id.to_string()],
            "{dir}: with existing_data_volume_id the named volume is attached, once"
        );

        // The named volume is read, and its region or zone is checked against
        // the instance's in a precondition of the instance, so a volume
        // elsewhere fails the plan before anything is created. So is a volume
        // still attached to an instance, where the provider can tell.
        let (data_ty, attr) = case.check;
        assert_eq!(
            fresh.count("data", data_ty, "existing"),
            0,
            "{dir}: no lookup"
        );
        assert_eq!(
            recover.count("data", data_ty, "existing"),
            1,
            "{dir}: the named volume is read"
        );
        let instance = recover.block(case.instance.0, case.instance.1);
        let preconditions: Vec<String> = tf::blocks(instance.body(), "lifecycle")
            .iter()
            .flat_map(|l| tf::blocks(l.body(), "precondition"))
            .map(|p| tf::text(tf::attr(p.body(), "condition")))
            .collect();
        let reference = format!("data.{data_ty}.existing[0].{attr}");
        assert!(
            preconditions.iter().any(|c| c.contains(&reference)),
            "{dir}: the instance checks {reference} in a precondition: {preconditions:?}"
        );
        match case.detached {
            Some((ty, name, attr)) => {
                assert_eq!(fresh.count("data", ty, name), 0, "{dir}: no lookup");
                assert_eq!(
                    recover.count("data", ty, name),
                    1,
                    "{dir}: the named volume's attachment state is read"
                );
                let reference = format!("data.{ty}.{name}[0].{attr}");
                assert!(
                    preconditions.iter().any(|c| c.contains(&reference)),
                    "{dir}: the instance refuses an attached volume through {reference}: {preconditions:?}"
                );
            }
            None => assert_eq!(case.cloud, "azure"),
        }

        // The mock-provider plans of terraform-tests/ (run by
        // validate-offline.sh) cover the module and its refusals.
        let tests = read(&format!("terraform-tests/{}.tftest.hcl", case.cloud));
        for run in ["run \"fresh\"", "run \"recover"] {
            assert!(
                tests.contains(run),
                "{}: the tofu test has {run}",
                case.cloud
            );
        }
        assert!(
            tests.contains(&format!(
                "expect_failures = [{}.{}]",
                case.instance.0, case.instance.1
            )),
            "{}: the tofu test has a refusal before the instance",
            case.cloud
        );
        if case.detached.is_some() {
            assert!(
                tests.contains("run \"attached\""),
                "{}: the tofu test refuses an attached volume",
                case.cloud
            );
        }
    }

    check_cloudformation_existing_data_volume();
    check_azure_existing_data_volume();
    check_oci_stack_existing_data_volume();
}

/// CloudFormation: `ExistingDataVolumeId` (a `List<AWS::EC2::Volume::Id>`,
/// empty by default, so CloudFormation itself checks that a given ID names a
/// volume of the account in the stack's region), with which the stack creates
/// neither the volume nor its key, attaches the named volume, and a rule
/// refuses a volume outside the subnet's availability zone before any
/// resource is created.
fn check_cloudformation_existing_data_volume() {
    let t = yaml("aws/cloudformation.yaml");
    let p = at(&t, "Parameters.ExistingDataVolumeId");
    assert_eq!(str_of(&p["Type"]), "List<AWS::EC2::Volume::Id>");
    assert_eq!(str_of(&p["Default"]), "");
    // A rule cannot count a list's members, so the description says what
    // happens to a second ID (VolumeId selects the first, below).
    assert!(str_of(&p["Description"]).contains("Only the first ID of a list is used"));
    let env = |id: &str| {
        let mut e = cfn_env(&scenarios()[0], "ah-hub-1");
        e.insert("ExistingDataVolumeId".into(), id.into());
        e.insert("DataVolume".into(), "<DataVolume>".into());
        e
    };
    for (id, creates) in [("", true), ("vol-0123456789abcdef0", false)] {
        let cfn = Cfn {
            template: &t,
            env: env(id),
        };
        for r in ["DataVolume", "DataKey"] {
            let cond = str_of(at(&t, &format!("Resources.{r}.Condition")));
            assert_eq!(
                cfn.cond(&cond),
                creates,
                "{r} is created iff no volume is given"
            );
        }
        let attached =
            str_of(&cfn.ev(at(&t, "Resources.DataVolumeAttachment.Properties.VolumeId")));
        let output = str_of(&cfn.ev(at(&t, "Outputs.DataVolumeId.Value")));
        let want = if creates { "<DataVolume>" } else { id };
        assert_eq!(attached, want, "the attachment names the volume");
        assert_eq!(output, want, "the output names the attached volume");
    }
    // The zone check: every given volume is in the subnet's zone. Fn::ValueOf
    // takes the parameter's logical name and, for a list parameter, gives the
    // attribute of every member; Fn::ValueOfAll would take a parameter TYPE
    // (https://docs.aws.amazon.com/AWSCloudFormation/latest/UserGuide/rules-section-structure.html#rules-parameter-functions).
    let rules = t["Rules"].as_mapping().unwrap();
    let zone_rule = rules.values().any(|r| {
        r["Assertions"].as_sequence().into_iter().flatten().any(|a| {
            let each = &a["Assert"]["Fn::EachMemberEquals"];
            each[0]["Fn::ValueOf"]
                == serde_yaml::from_str::<Value>("[ExistingDataVolumeId, AvailabilityZone]")
                    .unwrap()
                && each[1]["Fn::ValueOf"]
                    == serde_yaml::from_str::<Value>("[SubnetId, AvailabilityZone]").unwrap()
        })
    });
    assert!(
        zone_rule,
        "a rule checks the volume's zone against the subnet's"
    );
}

/// ARM and Bicep: `existingDataVolumeId`, empty by default; with it the disk
/// resource is not deployed, the VM attaches the named disk, and the disk's
/// region, that it is not zonal (the VM is regional) and that its diskState is
/// Unattached are checked where the VM's properties are evaluated, failing the
/// VM's deployment before the VM is created. The ARM expressions are not
/// evaluated here (see the file header).
fn check_azure_existing_data_volume() {
    let t = json("azure/azuredeploy.json");
    let bicep = read("azure/main.bicep");
    assert!(bicep.contains("param existingDataVolumeId string = ''"));
    assert_eq!(t["parameters"]["existingDataVolumeId"]["defaultValue"], "");
    let disk = azure_resource(&t, "Microsoft.Compute/disks");
    assert_eq!(
        t["variables"]["createDataDisk"],
        "[empty(parameters('existingDataVolumeId'))]"
    );
    assert_eq!(
        disk["condition"], "[variables('createDataDisk')]",
        "the disk is deployed only when no disk is given"
    );
    let vm = azure_resource(&t, "Microsoft.Compute/virtualMachines");
    let attached = vm["properties"]["storageProfile"]["dataDisks"][0]["managedDisk"]["id"]
        .as_str()
        .unwrap();
    assert!(
        attached.starts_with("[if(variables('createDataDisk'), resourceId('Microsoft.Compute/disks', variables('dataDiskName'))")
            && attached.contains("reference(")
            && attached.contains("'location'")
            && attached.contains("'zones'")
            && attached.contains("'diskState'")
            && attached.contains("'Unattached'")
            && attached.contains("parameters('existingDataVolumeId'), string(int('launcher-input-rejected'))"),
        "the VM attaches the given disk after checking its region: {attached}"
    );
}

/// The OCI Resource Manager stack passes the module's input through, and its
/// Console form offers it as an optional, validated field.
fn check_oci_stack_existing_data_volume() {
    let main = tf::parse("oci/main.tf");
    let v = tf::labeled(&main, "variable", &["existing_data_volume_id"]);
    assert_eq!(tf::text(tf::attr(v.body(), "default")), "");
    let module = tf::labeled(&main, "module", &["hub"]);
    assert_eq!(
        tf::text(tf::attr(module.body(), "existing_data_volume_id")),
        "var.existing_data_volume_id"
    );
    let schema = yaml("oci/schema.yaml");
    let f = &schema["variables"]["existing_data_volume_id"];
    assert_eq!(f["required"], Value::Bool(false));
    assert!(f["pattern"].is_string());
}
