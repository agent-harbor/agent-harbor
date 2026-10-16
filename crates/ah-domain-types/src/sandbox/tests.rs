// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for [`super::SandboxSpec`] and its value types.
//!
//! No mocks: every test drives the real parsers and the real canonicalizer on
//! literal JSON documents.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::*;
use crate::canonical_json;

/// A fully populated, valid spec document: every optional field is set (the
/// devcontainer backend carries an image; the network is an allowlist with
/// both hosts and CIDRs; every limit is set; a confinement profile is named).
fn valid_fixture() -> Value {
    json!({
        "schema_version": 1,
        "origin": {
            "profile": "public-intake",
            "revision": format!("sha256:{}", "ab".repeat(32)),
        },
        "backend": { "kind": "devcontainer", "image": "ghcr.io/agent-harbor/dev:1" },
        "filesystem": {
            "access": "static",
            "host_view": "system",
            "rw_paths": ["/work/cache"],
            "overlay_paths": ["~/.cargo"],
            "hidden_paths": ["~/.ssh", "~/.aws"],
            "tmpfs_size": "256m",
        },
        "network": {
            "mode": "allowlist",
            "hosts": ["api.github.com", "*.githubusercontent.com"],
            "cidrs": ["10.0.0.0/8", "2001:db8::/32"],
        },
        "nesting": { "containers": false, "vms": false, "kvm": false },
        "process": {
            "debug": false,
            "mmap_exec": { "policy": "deny-with-allowlist", "allowlist": ["/usr/bin/node"] },
        },
        "escape": "denied",
        "limits": {
            "pids_max": 512,
            "memory_max": "4g",
            "memory_high": "2g",
            "cpu_max": { "quota_us": 80000, "period_us": 100000 },
            "io_max": [ { "major": 8, "minor": 0, "rbps": 1048576, "wbps": 1048576 } ],
        },
        "confinement": { "name": "third_party_native_minimal", "version": "1.0.0" },
    })
}

/// Set the value at a JSON pointer, creating the final key if absent.
fn set_at(doc: &mut Value, pointer: &str, value: Value) {
    let (parent, key) = pointer.rsplit_once('/').expect("pointer has a parent");
    let parent = doc.pointer_mut(parent).unwrap_or_else(|| panic!("no parent at {pointer}"));
    match parent {
        Value::Object(map) => {
            map.insert(key.to_string(), value);
        }
        Value::Array(items) => {
            let index: usize = key.parse().expect("array index");
            items[index] = value;
        }
        other => panic!("cannot set {pointer} inside {other}"),
    }
}

/// Every leaf of a document, keyed by JSON pointer.
fn leaves(value: &Value, prefix: String, out: &mut BTreeMap<String, Value>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                leaves(v, format!("{prefix}/{k}"), out);
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                leaves(v, format!("{prefix}/{i}"), out);
            }
        }
        scalar => {
            out.insert(prefix, scalar.clone());
        }
    }
}

fn differing_leaves(a: &Value, b: &Value) -> Vec<String> {
    let (mut la, mut lb) = (BTreeMap::new(), BTreeMap::new());
    leaves(a, String::new(), &mut la);
    leaves(b, String::new(), &mut lb);
    let keys: BTreeSet<&String> = la.keys().chain(lb.keys()).collect();
    keys.into_iter().filter(|k| la.get(*k) != lb.get(*k)).cloned().collect()
}

/// SBP-M1: a table of invalid inputs, one or more rows per validation rule the
/// spec lists, each differing from a valid fixture in exactly one field, each
/// failing with exactly one error that names that field and that rule.
#[test]
fn test_sandbox_spec_rejects_each_invalid_field() {
    // Negative control: the fully populated fixture parses, and round-trips.
    let fixture = valid_fixture();
    let spec = SandboxSpec::from_json_value(&fixture).expect("the fixture is a valid spec");
    let reparsed = SandboxSpec::from_json_value(&spec.to_json_value()).expect("round trip");
    assert_eq!(spec, reparsed);

    // (pointer to change, new value, field the error must name, rule it must cite)
    let rows: Vec<(&str, Value, &str, ValidationRule)> = vec![
        (
            "/network/hosts/0",
            json!("bad_host.example"),
            "network.hosts.0",
            ValidationRule::HostPattern,
        ),
        (
            "/network/hosts/1",
            json!("*.*.example"),
            "network.hosts.1",
            ValidationRule::HostPattern,
        ),
        (
            "/network/cidrs/0",
            json!("10.0.0.0/33"),
            "network.cidrs.0",
            ValidationRule::Cidr,
        ),
        (
            "/network/cidrs/1",
            json!("2001:db8::1/32"),
            "network.cidrs.1",
            ValidationRule::Cidr,
        ),
        (
            "/limits/memory_high",
            json!("8g"),
            "limits.memory_high",
            ValidationRule::MemoryHighNotAboveMax,
        ),
        (
            "/limits/cpu_max/quota_us",
            json!(0),
            "limits.cpu_max",
            ValidationRule::CpuQuota,
        ),
        (
            "/limits/cpu_max/period_us",
            json!(0),
            "limits.cpu_max",
            ValidationRule::CpuQuota,
        ),
        (
            "/backend/kind",
            json!("local"),
            "backend.image",
            ValidationRule::BackendSpecificField,
        ),
        (
            "/backend/orchestrator",
            json!("qemu"),
            "backend.orchestrator",
            ValidationRule::BackendSpecificField,
        ),
        (
            "/filesystem/tmpfs_size",
            json!("256x"),
            "filesystem.tmpfs_size",
            ValidationRule::ByteSize,
        ),
        (
            "/limits/memory_max",
            json!("4gb"),
            "limits.memory_max",
            ValidationRule::ByteSize,
        ),
    ];

    // Vacuity guard: every validation rule Sandbox-Spec lists has a row.
    let covered: BTreeSet<ValidationRule> = rows.iter().map(|r| r.3).collect();
    let listed: BTreeSet<ValidationRule> =
        ValidationRule::SANDBOX_SPEC_RULES.iter().copied().collect();
    assert_eq!(
        covered, listed,
        "one row (or more) per validation rule in Sandbox-Spec"
    );

    for (pointer, value, field, rule) in rows {
        let mut doc = fixture.clone();
        set_at(&mut doc, pointer, value);
        // Each row differs from the valid fixture in exactly one field.
        assert_eq!(
            differing_leaves(&fixture, &doc),
            vec![pointer.to_string()],
            "row {pointer} must change exactly one leaf"
        );
        let errors = SandboxSpec::from_json_value(&doc)
            .expect_err(&format!("row {pointer} must be rejected"))
            .errors;
        assert_eq!(
            errors.len(),
            1,
            "row {pointer}: exactly one error, got {errors:?}"
        );
        assert_eq!(
            errors[0].field, field,
            "row {pointer} names the wrong field"
        );
        assert_eq!(errors[0].rule, rule, "row {pointer} cites the wrong rule");
        // The named field is the changed one or the object that contains it.
        assert!(
            pointer.trim_start_matches('/').replace('/', ".").starts_with(field)
                || rule == ValidationRule::BackendSpecificField,
            "row {pointer}: {field} is not where the change was made"
        );
    }
}

/// Several broken fields at once are all reported, not just the first.
#[test]
fn every_error_in_a_document_is_reported() {
    let mut doc = valid_fixture();
    set_at(&mut doc, "/network/hosts/0", json!("bad host"));
    set_at(&mut doc, "/filesystem/tmpfs_size", json!("1q"));
    set_at(&mut doc, "/nesting/kvm", json!("yes"));
    set_at(&mut doc, "/process/surprise", json!(true));
    let errors = SandboxSpec::from_json_value(&doc).expect_err("invalid").errors;
    let fields: BTreeSet<&str> = errors.iter().map(|e| e.field.as_str()).collect();
    assert_eq!(
        fields,
        BTreeSet::from([
            "network.hosts.0",
            "filesystem.tmpfs_size",
            "nesting.kvm",
            "process.surprise",
        ]),
        "{errors:?}"
    );
}

/// The schema version is checked, and a missing required key names itself.
#[test]
fn schema_version_and_required_keys_are_enforced() {
    let mut doc = valid_fixture();
    set_at(&mut doc, "/schema_version", json!(2));
    let errors = SandboxSpec::from_json_value(&doc).expect_err("v2").errors;
    assert_eq!(errors[0].field, "schema_version");

    let mut doc = valid_fixture();
    doc.as_object_mut().expect("object").remove("escape");
    let errors = SandboxSpec::from_json_value(&doc).expect_err("missing").errors;
    assert_eq!(errors[0].field, "escape");
    assert_eq!(errors[0].rule, ValidationRule::Shape);
}

/// One variant per top-level field of the spec, each changing that field only.
fn top_level_variants(spec: &SandboxSpec) -> BTreeMap<&'static str, SandboxSpec> {
    let mut variants = BTreeMap::new();
    let mut v = spec.clone();
    v.origin.revision = Digest::parse(&format!("sha256:{}", "cd".repeat(32))).unwrap();
    variants.insert("origin", v);
    let mut v = spec.clone();
    v.backend = SandboxBackend::Local;
    variants.insert("backend", v);
    let mut v = spec.clone();
    v.filesystem.tmpfs_size = ByteSize::parse("128m").unwrap();
    variants.insert("filesystem", v);
    let mut v = spec.clone();
    v.network = NetworkPolicy::None;
    variants.insert("network", v);
    let mut v = spec.clone();
    v.nesting.kvm = true;
    variants.insert("nesting", v);
    let mut v = spec.clone();
    v.process.debug = true;
    variants.insert("process", v);
    let mut v = spec.clone();
    v.escape = EscapePolicy::Allowed;
    variants.insert("escape", v);
    let mut v = spec.clone();
    v.limits = ResourceLimits::new(Some(513), None, None, None, Vec::new()).unwrap();
    variants.insert("limits", v);
    let mut v = spec.clone();
    v.confinement = None;
    variants.insert("confinement", v);
    variants
}

/// SBP-M1: the digest ignores key order and whitespace, the canonicalizer
/// matches RFC 8785's published vectors, and every top-level field
/// discriminates.
#[test]
fn test_sandbox_spec_canonical_digest_is_stable_and_discriminating() {
    // --- RFC 8785 published test vectors -----------------------------------
    // §3.2.2 (the "numbers / string / literals" sample) and its expected output.
    // The numbers are read with Rust's correctly rounded `f64` parser: serde_json's
    // default float reader is not correctly rounded (it reads 333333333.33333329
    // as the neighbouring double), and these vectors test the canonicalizer, not
    // a JSON reader.
    let numbers: Vec<Value> = [
        "333333333.33333329",
        "1E30",
        "4.50",
        "2e-3",
        "0.000000000000000000000000001",
    ]
    .iter()
    .map(|text| Value::Number(serde_json::Number::from_f64(text.parse().unwrap()).unwrap()))
    .collect();
    let mut sample: Value = serde_json::from_str(
        r#"{
            "string": "\u20ac$\u000F\u000aA'\u0042\u0022\u005c\\\"\/",
            "literals": [null, true, false]
        }"#,
    )
    .expect("RFC sample parses");
    sample["numbers"] = Value::Array(numbers);
    assert_eq!(
        canonical_json::canonicalize(&sample).unwrap(),
        "{\"literals\":[null,true,false],\"numbers\":[333333333.3333333,1e+30,4.5,0.002,1e-27],\
         \"string\":\"\u{20ac}$\\u000f\\nA'B\\\"\\\\\\\\\\\"/\"}"
    );
    // §3.2.3 (property sorting by UTF-16 code units).
    let sorting: Value = serde_json::from_str(
        r#"{
            "\u20ac": "Euro Sign",
            "\r": "Carriage Return",
            "\ufb33": "Hebrew Letter Dalet With Dagesh",
            "1": "One",
            "\ud83d\ude00": "Emoji: Grinning Face",
            "\u0080": "Control",
            "\u00f6": "Latin Small Letter O With Diaeresis"
        }"#,
    )
    .expect("RFC sorting sample parses");
    assert_eq!(
        canonical_json::canonicalize(&sorting).unwrap(),
        "{\"\\r\":\"Carriage Return\",\"1\":\"One\",\"\u{80}\":\"Control\",\
         \"\u{f6}\":\"Latin Small Letter O With Diaeresis\",\"\u{20ac}\":\"Euro Sign\",\
         \"\u{1f600}\":\"Emoji: Grinning Face\",\"\u{fb33}\":\"Hebrew Letter Dalet With Dagesh\"}"
    );
    // Appendix B (IEEE-754 doubles, as hex bit patterns, and their rendering).
    let numbers: &[(u64, &str)] = &[
        (0x0000000000000000, "0"),
        (0x8000000000000000, "0"),
        (0x0000000000000001, "5e-324"),
        (0x8000000000000001, "-5e-324"),
        (0x7fefffffffffffff, "1.7976931348623157e+308"),
        (0xffefffffffffffff, "-1.7976931348623157e+308"),
        (0x4340000000000000, "9007199254740992"),
        (0xc340000000000000, "-9007199254740992"),
        (0x4430000000000000, "295147905179352830000"),
        (0x44b52d02c7e14af5, "9.999999999999997e+22"),
        (0x44b52d02c7e14af6, "1e+23"),
        (0x44b52d02c7e14af7, "1.0000000000000001e+23"),
        (0x444b1ae4d6e2ef4e, "999999999999999700000"),
        (0x444b1ae4d6e2ef4f, "999999999999999900000"),
        (0x444b1ae4d6e2ef50, "1e+21"),
        (0x3eb0c6f7a0b5ed8c, "9.999999999999997e-7"),
        (0x3eb0c6f7a0b5ed8d, "0.000001"),
        (0x41b3de4355555553, "333333333.3333332"),
        (0x41b3de4355555554, "333333333.33333325"),
        (0x41b3de4355555555, "333333333.3333333"),
        (0x41b3de4355555556, "333333333.3333334"),
        (0x41b3de4355555557, "333333333.33333343"),
        (0xbecbf647612f3696, "-0.0000033333333333333333"),
        (0x43143ff3c1cb0959, "1424953923781206.2"),
    ];
    for (bits, expected) in numbers {
        let value = Value::Number(
            serde_json::Number::from_f64(f64::from_bits(*bits)).expect("finite vector"),
        );
        assert_eq!(
            canonical_json::canonicalize(&value).unwrap(),
            *expected,
            "RFC 8785 Appendix B vector {bits:#018x}"
        );
    }

    // --- Invariance under key order and whitespace -------------------------
    let spec = SandboxSpec::from_json_value(&valid_fixture()).expect("fixture");
    let compact = serde_json::to_string(&spec.to_json_value()).unwrap();
    // The same document with every object's keys reversed and pretty-printed.
    fn reversed(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                let mut entries: Vec<_> = map.iter().collect();
                entries.reverse();
                for (k, v) in entries {
                    out.insert(k.clone(), reversed(v));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(reversed).collect()),
            other => other.clone(),
        }
    }
    let shuffled_text = serde_json::to_string_pretty(&reversed(&spec.to_json_value())).unwrap();
    assert_ne!(compact, shuffled_text, "the two texts must actually differ");
    let from_shuffled = SandboxSpec::from_json_str(&shuffled_text).expect("shuffled parses");
    assert_eq!(from_shuffled.digest(), spec.digest());
    assert_eq!(
        canonical_json::sha256_digest(&serde_json::from_str(&shuffled_text).unwrap()).unwrap(),
        spec.digest().as_str(),
        "the digest is SHA-256 over the canonical form of the JSON text"
    );
    assert!(Digest::parse(spec.digest().as_str()).is_ok());

    // --- Discrimination: every top-level field changes the digest ----------
    let variants = top_level_variants(&spec);
    // Vacuity guard: the variants cover every top-level field of the JSON form.
    let top_level: BTreeSet<String> = spec
        .to_json_value()
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| *k != "schema_version")
        .cloned()
        .collect();
    let varied: BTreeSet<String> = variants.keys().map(|k| k.to_string()).collect();
    assert_eq!(varied, top_level, "one variant per top-level field");
    let mut digests: BTreeSet<Digest> = BTreeSet::from([spec.digest()]);
    for (field, variant) in &variants {
        assert_ne!(variant, &spec, "variant {field} must differ");
        digests.insert(variant.digest());
    }
    assert_eq!(
        digests.len(),
        variants.len() + 1,
        "every variant has its own digest"
    );
}

/// The value parsers accept and reject what their rules say.
#[test]
fn value_parsers_follow_their_rules() {
    assert_eq!(ByteSize::parse("0").unwrap().bytes(), 0);
    assert_eq!(ByteSize::parse("1024").unwrap().bytes(), 1024);
    assert_eq!(ByteSize::parse("2K").unwrap().bytes(), 2048);
    assert_eq!(ByteSize::parse("256m").unwrap().bytes(), 256u64 << 20);
    assert_eq!(ByteSize::parse("2G").unwrap().bytes(), 2u64 << 30);
    for bad in [
        "",
        "m",
        "-1",
        "1.5g",
        "2gb",
        "99999999999999999999",
        "9007199254740992",
    ] {
        assert!(ByteSize::parse(bad).is_err(), "{bad:?}");
    }
    assert!(ByteSize::from_bytes(MAX_BYTE_SIZE).is_ok());
    assert!(ByteSize::from_bytes(MAX_BYTE_SIZE + 1).is_err());

    let quota = CpuQuota::parse("80000 100000").unwrap();
    assert!(quota.is_at_most(CpuQuota::new(4, 5).unwrap()));
    assert!(!CpuQuota::new(9, 10).unwrap().is_at_most(quota));
    for bad in ["80000", "a 100000", "80000 0", "0 100000", "max 100000"] {
        assert!(CpuQuota::parse(bad).is_err(), "{bad:?}");
    }

    assert_eq!(
        Cidr::parse("192.168.0.0/16").unwrap().to_string(),
        "192.168.0.0/16"
    );
    assert!(Cidr::parse("0.0.0.0/0").is_ok());
    assert!(Cidr::parse("::/0").is_ok());
    for bad in ["10.0.0.1/8", "10.0.0.0", "10.0.0.0/+8", "host/8", "::1/129"] {
        assert!(Cidr::parse(bad).is_err(), "{bad:?}");
    }

    let throttles = IoThrottle::parse_list("8:16 wiops=10; 8:0 rbps=1 wbps=max").unwrap();
    assert_eq!((throttles[0].major, throttles[0].minor), (8, 0));
    assert_eq!(throttles[0].wbps, None);
    assert_eq!(throttles[1].wiops, Some(10));
    assert!(IoThrottle::parse_list("").unwrap().is_empty());
    for bad in ["8:0", "8 rbps=1", "8:0 xbps=1", "8:0 rbps=1;8:0 wbps=2"] {
        assert!(IoThrottle::parse_list(bad).is_err(), "{bad:?}");
    }

    assert!(ProfileName::parse("third_party_native_minimal_v1").is_ok());
    for bad in ["", "-x", "a.b", "a b", "a".repeat(65).as_str()] {
        assert!(ProfileName::parse(bad).is_err(), "{bad:?}");
    }
    assert!(HostPath::parse("/a\nb").is_err());
    assert!(HostPath::parse("C:\\tools\\x.exe").unwrap().is_absolute());
    assert!(!HostPath::parse("~/.ssh").unwrap().is_absolute());
    assert!(ImageRef::parse("has space").is_err());
    assert!(ProfileVersion::parse("1.0").is_err());

    // Allowlist entries are sorted and de-duplicated, so equal sets are equal.
    let a = EgressAllowlist::parse_entries(&["b.example", "10.0.0.0/8", "A.example"]).unwrap();
    let b = EgressAllowlist::parse_entries(&["a.example", "b.example", "10.0.0.0/8", "b.example"])
        .unwrap();
    assert_eq!(a, b);
    let errs = EgressAllowlist::parse_entries(&["ok.example", "bad_", "1.2.3.4/40"]).unwrap_err();
    assert_eq!(errs.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![1, 2]);
}

/// The host-name rules are sandbox-core's (`hosts_only::validate_hostname`):
/// its own accept and reject tables, replayed here, plus the one extension
/// (a single leading `*.` label).
#[test]
fn host_patterns_follow_sandbox_core_host_name_rules() {
    for ok in [
        "mastodon.social",
        "localhost",
        "a-b.example.co.uk",
        "x1",
        "1.2.3.4",
    ] {
        assert!(HostPattern::parse(ok).is_ok(), "{ok}");
    }
    assert!(HostPattern::parse(&"a".repeat(63)).is_ok());
    for bad in [
        "",
        "bad host",
        "evil.com\n127.0.0.1 bank.com",
        "a#comment",
        "-lead.example",
        "trail-.example",
        "double..dot",
        "trailing.",
        ".leading",
        "under_score",
        "tab\tname",
    ] {
        assert!(HostPattern::parse(bad).is_err(), "{bad:?}");
    }
    assert!(HostPattern::parse(&"a".repeat(64)).is_err());
    assert!(HostPattern::parse(&vec!["a".repeat(60); 5].join(".")).is_err());
    // The extension: one leading wildcard label, nowhere else.
    let wild = HostPattern::parse("*.GitHubUserContent.com").unwrap();
    assert!(wild.is_wildcard());
    assert_eq!(wild.as_str(), "*.githubusercontent.com");
    for bad in ["*", "*.", "a.*.example", "**.example", "*example.com"] {
        assert!(HostPattern::parse(bad).is_err(), "{bad:?}");
    }
}

/// Every limit an `io.max` line can express survives the JSON form, including a
/// device whose limits are all `max` (each absent in the JSON form).
#[test]
fn io_throttles_round_trip_through_the_json_form() {
    for text in ["8:0 rbps=max", "8:0 rbps=1 wiops=max; 8:16 riops=7"] {
        let io = IoThrottle::parse_list(text).expect(text);
        let mut spec = SandboxSpec::from_json_value(&valid_fixture()).expect("fixture");
        spec.limits = ResourceLimits::new(None, None, None, None, io).expect("limits");
        let back = SandboxSpec::from_json_value(&spec.to_json_value())
            .unwrap_or_else(|e| panic!("{text}: {e}"));
        assert_eq!(back, spec, "{text}");
    }
}

/// Serde goes through the validating parser in both directions.
#[test]
fn serde_round_trips_and_validates() {
    let spec = SandboxSpec::from_json_value(&valid_fixture()).unwrap();
    let text = serde_json::to_string(&spec).unwrap();
    let back: SandboxSpec = serde_json::from_str(&text).unwrap();
    assert_eq!(back, spec);
    let mut bad = valid_fixture();
    set_at(&mut bad, "/limits/memory_high", json!("8g"));
    let err = serde_json::from_value::<SandboxSpec>(bad).unwrap_err().to_string();
    assert!(err.contains("limits.memory_high"), "{err}");
}
