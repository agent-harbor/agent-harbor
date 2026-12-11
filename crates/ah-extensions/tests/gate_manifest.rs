// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Department SaaS Connectors M9: the `gate_schema = 1` manifest tables of
//! "Drop-In Gated Executors" (`specs/Department-SaaS-Connectors.md`, "The
//! manifest") and their validation rules 1 to 9.
//!
//! Nothing is mocked or stubbed: every case parses a real manifest text
//! through `Extension::from_str`, the same entry point the installer and the
//! Marketplace upload use, and asserts the refusal text names the entry.
//!
//! Each case starts from [`ACME`], a manifest that must be accepted, and
//! changes one thing, so a refusal can only come from that change.

use ah_extensions::Extension;

/// A manifest of a route-only gated executor (surface 1) that every rule
/// accepts. Operations: two reads, one write with an amount and one forbidden.
const ACME: &str = r#"
name = "acme-billing"
version = "1.0.0"
description = "Acme billing, gated."
categories = ["saas-connector", "gated-executor"]
gate_schema = 1

[[credentials]]
name = "acme-read-key"
service = "acme"
kind = "api_key"
scopes = ["read"]
inject_as = { env = "ACME_API_KEY" }
auth = "bearer"

[[executor_credentials]]
name = "acme-write-key"
service = "acme"
kind = "api_key"
scopes = ["write"]
inject_as = { env = "ACME_WRITE_KEY" }
auth = "bearer"

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.acme.example"]
read_only_tools = [
  { tool = "acme.invoices.list", capability = "payments.read" },
  { tool = "acme.invoices.get", capability = "payments.read" },
]
write_gated_tools = [
  { tool = "acme.refunds.create", capability = "payments.refund", amount_field = "$.body.amount", artifact_dir = "departments/finance/outbox/refunds", idempotent = true },
]
forbidden_tools = ["acme.account.delete"]

[[gate_routes]]
host = "api.acme.example"
method = "GET"
path = "/v1/invoices"
operation = "acme.invoices.list"

[[gate_routes]]
host = "api.acme.example"
method = "GET"
path = "/v1/invoices/{id}"
operation = "acme.invoices.get"

[[gate_routes]]
host = "api.acme.example"
method = "POST"
path = "/v1/refunds"
body_format = "json"
operation = "acme.refunds.create"
idempotency = { header = "Idempotency-Key", value = "{proposal_id}" }
pending = { content_type = "application/json", body = '{"error":{"message":"{message}"}}' }

[[gate_routes]]
host = "api.acme.example"
method = "DELETE"
path = "/v1/account"
operation = "acme.account.delete"
"#;

/// The same service on Path B: every route carries `action` and `risk`.
fn acme_path_b() -> String {
    let tagged = [
        (
            "operation = \"acme.invoices.list\"",
            "operation = \"acme.invoices.list\"\naction = \"invoices.list\"\nrisk = \"read\"",
        ),
        (
            "operation = \"acme.invoices.get\"",
            "operation = \"acme.invoices.get\"\naction = \"invoices.get\"\nrisk = \"read\"\nresource = \"invoice:{id}\"",
        ),
        (
            "operation = \"acme.refunds.create\"",
            "operation = \"acme.refunds.create\"\naction = \"refunds.create\"\nrisk = \"money\"\nresource = \"charge:{body.charge}\"",
        ),
        (
            "operation = \"acme.account.delete\"",
            "operation = \"acme.account.delete\"\naction = \"account.delete\"\nrisk = \"delete\"",
        ),
    ];
    let mut text = ACME.to_string();
    for (from, to) in tagged {
        text = text.replacen(from, to, 1);
    }
    text
}

/// The refusal of `text`, or a panic naming the manifest that was accepted.
fn refusal(text: &str) -> String {
    match Extension::from_str(text) {
        Ok(_) => panic!("manifest was accepted but must be refused:\n{text}"),
        Err(error) => error.to_string(),
    }
}

/// `base` with the first `from` replaced by `to` (asserting `from` exists).
fn change(base: &str, from: &str, to: &str) -> String {
    assert!(
        base.contains(from),
        "test bug: {from:?} not in the manifest"
    );
    base.replacen(from, to, 1)
}

#[test]
fn test_gate_manifest_validation_refuses_each_rule() {
    // The base manifests are accepted: a route-only service and the same one on Path B.
    let parsed = Extension::from_str(ACME).expect("the route-only manifest is valid");
    assert_eq!(parsed.manifest.gate_routes.len(), 4);
    assert_eq!(parsed.manifest.gate_schema, Some(1));
    Extension::from_str(&acme_path_b()).expect("the Path B manifest is valid");

    // Rule 1: `gate_schema` present and supported.
    let no_schema = change(ACME, "gate_schema = 1\n", "");
    assert!(
        refusal(&no_schema).contains("gate_schema"),
        "{}",
        refusal(&no_schema)
    );
    let future = change(ACME, "gate_schema = 1", "gate_schema = 2");
    assert!(
        refusal(&future).contains("gate_schema"),
        "{}",
        refusal(&future)
    );
    // Rule 1: the category pair.
    let no_category = change(
        ACME,
        "categories = [\"saas-connector\", \"gated-executor\"]",
        "categories = [\"saas-connector\"]",
    );
    assert!(
        refusal(&no_category).contains("gated-executor"),
        "{}",
        refusal(&no_category)
    );
    let only_gated = change(
        ACME,
        "categories = [\"saas-connector\", \"gated-executor\"]",
        "categories = [\"gated-executor\"]",
    );
    assert!(
        refusal(&only_gated).contains("saas-connector"),
        "{}",
        refusal(&only_gated)
    );
    // Rule 1: an unknown key in a gate table.
    let unknown_key = change(
        ACME,
        "path = \"/v1/invoices\"\n",
        "path = \"/v1/invoices\"\nbogus = 1\n",
    );
    assert!(
        refusal(&unknown_key).contains("bogus"),
        "{}",
        refusal(&unknown_key)
    );

    // Rule 2: an operation listed in no tier, naming the route.
    let unlisted = change(
        ACME,
        "operation = \"acme.invoices.get\"",
        "operation = \"acme.invoices.unlisted\"",
    );
    let error = refusal(&unlisted);
    assert!(
        error.contains("acme.invoices.unlisted") && error.contains("tier"),
        "{error}"
    );
    // Rule 2: an operation of two tiers is refused by the existing tier rule, which the gate relies on.
    let two_tiers = change(
        ACME,
        "forbidden_tools = [\"acme.account.delete\"]",
        "forbidden_tools = [\"acme.account.delete\", \"acme.invoices.get\"]",
    );
    assert!(
        refusal(&two_tiers).contains("acme.invoices.get"),
        "{}",
        refusal(&two_tiers)
    );

    // Rule 3: a route host outside `allowed_egress_hosts`, and a wildcard.
    let other_host = change(
        ACME,
        "host = \"api.acme.example\"\nmethod = \"GET\"\npath = \"/v1/invoices\"",
        "host = \"evil.example\"\nmethod = \"GET\"\npath = \"/v1/invoices\"",
    );
    assert!(
        refusal(&other_host).contains("evil.example"),
        "{}",
        refusal(&other_host)
    );
    let wildcard = change(
        ACME,
        "host = \"api.acme.example\"\nmethod = \"GET\"\npath = \"/v1/invoices\"",
        "host = \"*.acme.example\"\nmethod = \"GET\"\npath = \"/v1/invoices\"",
    );
    assert!(
        refusal(&wildcard).contains("*.acme.example"),
        "{}",
        refusal(&wildcard)
    );

    // Rule 4: two routes of equal specificity that can match one request.
    let ambiguous = format!(
        "{ACME}\n[[gate_routes]]\nhost = \"api.acme.example\"\nmethod = \"GET\"\npath = \"/v1/invoices/{{other}}\"\noperation = \"acme.invoices.list\"\n"
    );
    let error = refusal(&ambiguous);
    assert!(
        error.contains("/v1/invoices/{other}") && error.contains("ambiguous"),
        "{error}"
    );
    // Rule 4: a literal beats a capture, so these two are accepted.
    let specific = format!(
        "{ACME}\n[[gate_routes]]\nhost = \"api.acme.example\"\nmethod = \"GET\"\npath = \"/v1/invoices/export\"\noperation = \"acme.invoices.list\"\n"
    );
    Extension::from_str(&specific).expect("a literal route beats a capture");
    // Rule 4: a non-safe method on a read operation needs `read_via_post`.
    let post_read = change(
        ACME,
        "method = \"POST\"\npath = \"/v1/refunds\"\nbody_format = \"json\"\noperation = \"acme.refunds.create\"",
        "method = \"POST\"\npath = \"/v1/refunds\"\nbody_format = \"json\"\noperation = \"acme.invoices.list\"",
    );
    let error = refusal(&post_read);
    assert!(
        error.contains("read_via_post") && error.contains("acme.invoices.list"),
        "{error}"
    );
    let allowed = change(
        &post_read,
        "body_format = \"json\"\noperation = \"acme.invoices.list\"",
        "body_format = \"json\"\nread_via_post = true\noperation = \"acme.invoices.list\"",
    );
    Extension::from_str(&allowed).expect("read_via_post admits a POST read");
    // Rule 4: a multipart route names no operation with an `amount_field`.
    let multipart = change(
        ACME,
        "body_format = \"json\"",
        "body_format = \"multipart\"",
    );
    let error = refusal(&multipart);
    assert!(
        error.contains("multipart") && error.contains("acme.refunds.create"),
        "{error}"
    );

    // Rule 5: a route carries no amount, tier, credential or capability of its own.
    for member in [
        "amount_field = \"$.body.amount\"",
        "tier = \"read\"",
        "capability = \"payments.read\"",
        "credential = \"acme-read-key\"",
    ] {
        let with = change(
            ACME,
            "path = \"/v1/invoices\"\n",
            &format!("path = \"/v1/invoices\"\n{member}\n"),
        );
        let error = refusal(&with);
        assert!(
            error.contains(member.split(' ').next().unwrap()),
            "{member}: {error}"
        );
    }

    // Rule 6: each credential of a gated executor declares `auth`.
    let no_auth = change(
        ACME,
        "scopes = [\"read\"]\ninject_as = { env = \"ACME_API_KEY\" }\nauth = \"bearer\"",
        "scopes = [\"read\"]\ninject_as = { env = \"ACME_API_KEY\" }",
    );
    assert!(
        refusal(&no_auth).contains("auth") && refusal(&no_auth).contains("acme-read-key"),
        "{}",
        refusal(&no_auth)
    );
    let bad_auth = change(
        ACME,
        "auth = \"bearer\"\n\n[[executor_credentials]]",
        "auth = \"digest\"\n\n[[executor_credentials]]",
    );
    assert!(
        refusal(&bad_auth).contains("digest"),
        "{}",
        refusal(&bad_auth)
    );
    for good in ["basic", "header:X-Api-Key"] {
        let ok = change(
            ACME,
            "auth = \"bearer\"\n\n[[executor_credentials]]",
            &format!("auth = \"{good}\"\n\n[[executor_credentials]]"),
        );
        Extension::from_str(&ok).unwrap_or_else(|e| panic!("auth {good}: {e}"));
    }
    // Rule 6: a placeholder shape has exactly one `{ref}`.
    for shape in ["key_prefix_", "{ref}{ref}"] {
        let bad = change(
            ACME,
            "auth = \"bearer\"\n\n[[executor_credentials]]",
            &format!(
                "auth = \"bearer\"\nplaceholder_shape = \"{shape}\"\n\n[[executor_credentials]]"
            ),
        );
        let error = refusal(&bad);
        assert!(
            error.contains("placeholder_shape") && error.contains("{ref}"),
            "{shape}: {error}"
        );
    }
    let shaped = change(
        ACME,
        "auth = \"bearer\"\n\n[[executor_credentials]]",
        "auth = \"bearer\"\nplaceholder_shape = \"sk_live_{ref}\"\n\n[[executor_credentials]]",
    );
    Extension::from_str(&shaped).expect("one {ref} is a valid shape");
    // Rule 6: a write route needs an executor credential, a read route a session credential.
    let no_executor = ACME.split("[[executor_credentials]]").next().unwrap().to_string()
        + "[connector_policy]"
        + ACME.split("[connector_policy]").nth(1).unwrap();
    let error = refusal(&no_executor);
    assert!(error.contains("executor_credentials"), "{error}");

    // Rule 7: counts.
    let mut many = ACME.to_string();
    for i in 0..2_000 {
        many.push_str(&format!("\n[[gate_routes]]\nhost = \"api.acme.example\"\nmethod = \"GET\"\npath = \"/v2/r{i}\"\noperation = \"acme.invoices.list\"\n"));
    }
    let error = refusal(&many);
    assert!(error.contains("2000") || error.contains("2,000"), "{error}");
}

#[test]
fn test_gate_manifest_risk_tags_agree_with_tiers() {
    // Rule 8: an untagged Path B entry is refused, naming it.
    let missing = change(
        &acme_path_b(),
        "action = \"invoices.list\"\nrisk = \"read\"",
        "action = \"invoices.list\"",
    );
    let error = refusal(&missing);
    assert!(
        error.contains("risk") && error.contains("acme.invoices.list"),
        "{error}"
    );
    // ... and an entry with a risk but no action.
    let no_action = change(
        &acme_path_b(),
        "action = \"invoices.list\"\nrisk = \"read\"",
        "risk = \"read\"",
    );
    assert!(
        refusal(&no_action).contains("action"),
        "{}",
        refusal(&no_action)
    );
    // An unknown tag.
    let unknown = change(
        &acme_path_b(),
        "risk = \"read\"\nresource = \"invoice:{id}\"",
        "risk = \"look\"\nresource = \"invoice:{id}\"",
    );
    assert!(refusal(&unknown).contains("look"), "{}", refusal(&unknown));
    // A read operation tagged other than `read`.
    let read_as_write = change(
        &acme_path_b(),
        "action = \"invoices.list\"\nrisk = \"read\"",
        "action = \"invoices.list\"\nrisk = \"write\"",
    );
    let error = refusal(&read_as_write);
    assert!(
        error.contains("read_only") && error.contains("acme.invoices.list"),
        "{error}"
    );
    // A non-read operation tagged `read`.
    let write_as_read = change(&acme_path_b(), "risk = \"money\"", "risk = \"read\"");
    let error = refusal(&write_as_read);
    assert!(
        error.contains("read") && error.contains("acme.refunds.create"),
        "{error}"
    );
    // An operation with an `amount_field` is `money`.
    let not_money = change(&acme_path_b(), "risk = \"money\"", "risk = \"write\"");
    let error = refusal(&not_money);
    assert!(
        error.contains("money") && error.contains("acme.refunds.create"),
        "{error}"
    );
    // Every one of the seven tags is accepted where the tier allows it.
    for tag in ["write", "money", "send", "publish", "delete", "admin"] {
        let moved = change(
            &acme_path_b(),
            "action = \"account.delete\"\nrisk = \"delete\"",
            &format!("action = \"account.delete\"\nrisk = \"{tag}\""),
        );
        Extension::from_str(&moved).unwrap_or_else(|e| panic!("tag {tag}: {e}"));
    }
}

#[test]
fn test_gate_manifest_resource_template_never_reads_a_multipart_body() {
    // Rule 9: a Path B route whose resource reads the body cannot be multipart.
    // (The refund route names an `amount_field` too, so use a write with none.)
    let base = change(
        &acme_path_b(),
        "write_gated_tools = [\n  { tool = \"acme.refunds.create\", capability = \"payments.refund\", amount_field = \"$.body.amount\", artifact_dir = \"departments/finance/outbox/refunds\", idempotent = true },\n]",
        "write_gated_tools = [\n  { tool = \"acme.refunds.create\", capability = \"crm.record.update\", artifact_dir = \"departments/finance/outbox/refunds\", idempotent = true },\n]",
    );
    let base = change(&base, "risk = \"money\"", "risk = \"write\"");
    Extension::from_str(&base).expect("the JSON body template is valid");
    let multipart = change(
        &base,
        "body_format = \"json\"",
        "body_format = \"multipart\"",
    );
    let error = refusal(&multipart);
    assert!(
        error.contains("multipart")
            && error.contains("resource")
            && error.contains("acme.refunds.create"),
        "{error}"
    );
    // A multipart route whose resource reads only the path is accepted.
    let path_only = change(
        &multipart,
        "resource = \"charge:{body.charge}\"",
        "resource = \"refund:{id}\"",
    );
    let path_only = change(
        &path_only,
        "path = \"/v1/refunds\"",
        "path = \"/v1/refunds/{id}\"",
    );
    Extension::from_str(&path_only).expect("a path-only resource may be multipart");
}

/// Every surface's tables parse in one valid manifest, with the counts exposed
/// for the part adapters (GraphQL, batches, CLI shims, wrapped MCP tools).
#[test]
fn test_gate_manifest_every_surface_is_accepted() {
    let all = format!(
        r#"{ACME}
[[gate_graphql]]
host = "api.acme.example"
path = "/graphql"
fields = [
  {{ type = "query", field = "invoices", operation = "acme.invoices.list" }},
  {{ type = "mutation", field = "refundCreate", operation = "acme.refunds.create" }},
]

[[gate_batches]]
host = "api.acme.example"
path = "/v1/batch"
items = "$.requests"
max_items = 50

[[gate_clis]]
name = "acme"
mode = "shim"
no_local_credentials = true
global_flags = [{{ flag = "--api-key", arity = 1, forbidden = true }}]

[[gate_clis]]
name = "acme-proxied"
mode = "proxy"
env = ["ACME_API_KEY"]

[[gate_commands]]
cli = "acme"
argv = ["refunds", "create"]
operation = "acme.refunds.create"
file_args = []

[[mcp_servers]]
name = "acme-upstream"
type = "stdio"
command = "ah-mcp-connector"
args = ["acme"]

[[gate_mcp_tools]]
server = "acme-upstream"
upstream = "create_refund"
operation = "acme.refunds.create"
"#
    );
    let parsed = Extension::from_str(&all).unwrap_or_else(|e| panic!("{e}"));
    let m = &parsed.manifest;
    assert_eq!(m.gate_graphql.len(), 1);
    assert_eq!(m.gate_batches.len(), 1);
    assert_eq!(m.gate_clis.len(), 2);
    assert_eq!(m.gate_commands.len(), 1);
    assert_eq!(m.gate_mcp_tools.len(), 1);

    // A mode-S CLI declares `no_local_credentials = true` (rule 6).
    let local = change(
        &all,
        "mode = \"shim\"\nno_local_credentials = true",
        "mode = \"shim\"",
    );
    assert!(
        refusal(&local).contains("no_local_credentials"),
        "{}",
        refusal(&local)
    );
    // A command names a declared CLI; a tool names a declared server.
    let orphan = change(&all, "cli = \"acme\"", "cli = \"missing\"");
    assert!(refusal(&orphan).contains("missing"), "{}", refusal(&orphan));
    let orphan_tool = change(&all, "server = \"acme-upstream\"", "server = \"missing\"");
    assert!(
        refusal(&orphan_tool).contains("missing"),
        "{}",
        refusal(&orphan_tool)
    );
    // Operations of every table obey rule 2.
    let unlisted_field = change(
        &all,
        "operation = \"acme.refunds.create\" },\n]",
        "operation = \"acme.nothing\" },\n]",
    );
    assert!(
        refusal(&unlisted_field).contains("acme.nothing"),
        "{}",
        refusal(&unlisted_field)
    );
    // Batches are bounded at 100 items.
    let big = change(&all, "max_items = 50", "max_items = 101");
    assert!(refusal(&big).contains("max_items"), "{}", refusal(&big));
    // Command and tool counts (rule 7).
    let mut many = all.clone();
    for i in 0..501 {
        many.push_str(&format!(
            "\n[[gate_commands]]\ncli = \"acme\"\nargv = [\"x{i}\"]\noperation = \"acme.invoices.list\"\n"
        ));
    }
    assert!(refusal(&many).contains("500"), "{}", refusal(&many));
}

/// Findings of the independent review of the first M9 commit: each case below
/// was accepted by that commit and must be refused (or, for the last two,
/// accepted) now.
#[test]
fn test_gate_manifest_review_findings_are_refused() {
    // Two routes that are more specific in different positions can both match
    // `GET /y/x` with no defined winner: refused like equal specificity.
    let incomparable = format!(
        "{ACME}\n[[gate_routes]]\nhost = \"api.acme.example\"\nmethod = \"GET\"\npath = \"/{{a}}/x\"\noperation = \"acme.invoices.list\"\n\n[[gate_routes]]\nhost = \"api.acme.example\"\nmethod = \"GET\"\npath = \"/y/{{b}}\"\noperation = \"acme.invoices.get\"\n"
    );
    let error = refusal(&incomparable);
    assert!(
        error.contains("ambiguous") && error.contains("/y/{b}"),
        "{error}"
    );
    // ... while a route that is at least as specific everywhere still wins.
    let nested = format!(
        "{ACME}\n[[gate_routes]]\nhost = \"api.acme.example\"\nmethod = \"GET\"\npath = \"/{{a}}/{{b}}\"\noperation = \"acme.invoices.list\"\n\n[[gate_routes]]\nhost = \"api.acme.example\"\nmethod = \"GET\"\npath = \"/y/x\"\noperation = \"acme.invoices.get\"\n"
    );
    Extension::from_str(&nested).expect("a route that is more specific everywhere wins");

    // A multipart or body-less route cannot select among routes by its body.
    let selector = "body_match = [{ pointer = \"/method\", equals = \"x\" }]\n";
    for format in ["multipart", "none"] {
        let text = change(
            ACME,
            "method = \"POST\"\npath = \"/v1/refunds\"\nbody_format = \"json\"\n",
            &format!(
                "method = \"POST\"\npath = \"/v1/refunds\"\nbody_format = \"{format}\"\n{selector}"
            ),
        );
        let text = if format == "multipart" {
            // The refund names an amount_field; a multipart route may not, so use a read route.
            change(
                &text,
                "body_format = \"multipart\"\nbody_match",
                "read_via_post = true\nbody_format = \"multipart\"\nbody_match",
            )
            .replacen(
                "operation = \"acme.refunds.create\"",
                "operation = \"acme.invoices.list\"",
                1,
            )
        } else {
            text
        };
        let error = refusal(&text);
        assert!(
            error.contains("body_match") && error.contains(format),
            "{format}: {error}"
        );
    }

    // A malformed resource template is refused on every table, not only routes.
    for template in ["charge:{", "charge:{}", "charge:}x{"] {
        let text = change(
            ACME,
            "path = \"/v1/invoices/{id}\"\noperation",
            &format!("path = \"/v1/invoices/{{id}}\"\nresource = \"{template}\"\noperation"),
        );
        let error = refusal(&text);
        assert!(error.contains("resource"), "{template}: {error}");
    }
    let command_template = format!(
        r#"{ACME}
[[gate_clis]]
name = "acme"
mode = "shim"
no_local_credentials = true

[[gate_commands]]
cli = "acme"
argv = ["refunds", "create"]
operation = "acme.refunds.create"
resource = "charge:{{charge"
"#
    );
    let error = refusal(&command_template);
    assert!(
        error.contains("resource") && error.contains("gate_commands"),
        "{error}"
    );

    // Paths of the GraphQL and batch tables obey the route path grammar (rule 3).
    for table in ["gate_graphql", "gate_batches"] {
        let body = if table == "gate_graphql" {
            "fields = [{ type = \"query\", field = \"invoices\", operation = \"acme.invoices.list\" }]\n"
        } else {
            "items = \"$.requests\"\nmax_items = 5\n"
        };
        let text = format!(
            "{ACME}\n[[{table}]]\nhost = \"api.acme.example\"\npath = \"/v1/../admin\"\n{body}"
        );
        let error = refusal(&text);
        assert!(
            error.contains(table) && error.contains(".."),
            "{table}: {error}"
        );
    }

    // A persisted query on a Path B service carries `action` and `risk` like
    // every other entry, and is checked against its operation's tier.
    let persisted = format!(
        "{}\n[[gate_graphql]]\nhost = \"api.acme.example\"\npath = \"/graphql\"\nfields = []\npersisted = [{{ sha256 = \"{}\", operation = \"acme.invoices.list\" }}]\n",
        acme_path_b(),
        "a".repeat(64)
    );
    let error = refusal(&persisted);
    assert!(
        error.contains("persisted") && error.contains("risk"),
        "{error}"
    );
    let tagged = persisted.replace(
        "operation = \"acme.invoices.list\" }]",
        "operation = \"acme.invoices.list\", action = \"invoices.list\", risk = \"read\" }]",
    );
    Extension::from_str(&tagged).expect("a tagged persisted query is accepted");
    let mistagged = tagged.replace("risk = \"read\" }]", "risk = \"write\" }]");
    assert!(
        refusal(&mistagged).contains("read_only"),
        "{}",
        refusal(&mistagged)
    );
    let bad_hash = persisted.replace(&"a".repeat(64), "zz");
    assert!(
        refusal(&bad_hash).contains("sha256"),
        "{}",
        refusal(&bad_hash)
    );
}

/// The rest of the review's findings: path grammar edges, JSON pointers and
/// JSONPaths, the counts of the GraphQL and batch tables, and the credential
/// and mode checks that had no refusal test.
#[test]
fn test_gate_manifest_remaining_review_gaps_are_refused() {
    let route = |path: &str| {
        format!(
            "{ACME}\n[[gate_routes]]\nhost = \"api.acme.example\"\nmethod = \"GET\"\npath = \"{path}\"\noperation = \"acme.invoices.list\"\n"
        )
    };
    // `**` only as the last segment; a capture name only once; no empty segment.
    for (path, reason) in [
        ("/v2/**/x", "**"),
        ("/v2/{a}/{a}", "twice"),
        ("/v2//x", "empty segment"),
    ] {
        let error = refusal(&route(path));
        assert!(error.contains(reason), "{path}: {error}");
    }

    // A batch carries at least one item and at most 100.
    let batch = |max: u32, items: &str, item_route: &str| {
        format!(
            "{ACME}\n[[gate_batches]]\nhost = \"api.acme.example\"\npath = \"/v1/batch\"\nitems = \"{items}\"\n{item_route}max_items = {max}\n"
        )
    };
    let error = refusal(&batch(0, "$.requests", ""));
    assert!(error.contains("max_items"), "{error}");
    Extension::from_str(&batch(100, "$.requests", "")).expect("100 items is the bound");
    // `items` is a JSONPath, the item_route members are JSON pointers.
    let error = refusal(&batch(5, "requests", ""));
    assert!(
        error.contains("items") && error.contains("JSONPath"),
        "{error}"
    );
    let error = refusal(&batch(
        5,
        "$.requests",
        "item_route = { method = \"method\" }\n",
    ));
    assert!(
        error.contains("item_route") && error.contains("JSON pointer"),
        "{error}"
    );
    Extension::from_str(&batch(
        5,
        "$.requests",
        "item_route = { method = \"/verb\", path = \"/url\", body = \"/payload\" }\n",
    ))
    .expect("three JSON pointers are accepted");

    // `body_match.pointer` and `failure_when` are JSON pointers.
    let bad_match = change(
        ACME,
        "method = \"POST\"\npath = \"/v1/refunds\"\nbody_format = \"json\"\n",
        "method = \"POST\"\npath = \"/v1/refunds\"\nbody_format = \"json\"\nbody_match = [{ pointer = \"method\", equals = \"x\" }]\n",
    );
    let error = refusal(&bad_match);
    assert!(
        error.contains("body_match") && error.contains("JSON pointer"),
        "{error}"
    );
    let bad_failure = change(
        ACME,
        "path = \"/v1/invoices\"\n",
        "path = \"/v1/invoices\"\nfailure_when = \"errors\"\n",
    );
    let error = refusal(&bad_failure);
    assert!(
        error.contains("failure_when") && error.contains("JSON pointer"),
        "{error}"
    );

    // The GraphQL and batch tables are bounded like the route table (rule 7).
    let mut many_fields = format!(
        "{ACME}\n[[gate_graphql]]\nhost = \"api.acme.example\"\npath = \"/graphql\"\nfields = [\n"
    );
    for i in 0..501 {
        many_fields.push_str(&format!(
            "  {{ type = \"query\", field = \"f{i}\", operation = \"acme.invoices.list\" }},\n"
        ));
    }
    many_fields.push_str("]\n");
    assert!(
        refusal(&many_fields).contains("500"),
        "{}",
        refusal(&many_fields)
    );
    let mut many_persisted = format!(
        "{ACME}\n[[gate_graphql]]\nhost = \"api.acme.example\"\npath = \"/graphql\"\nfields = []\npersisted = [\n"
    );
    for i in 0..2_001 {
        many_persisted.push_str(&format!(
            "  {{ sha256 = \"{i:064x}\", operation = \"acme.invoices.list\" }},\n"
        ));
    }
    many_persisted.push_str("]\n");
    assert!(
        refusal(&many_persisted).contains("2000"),
        "{}",
        refusal(&many_persisted)
    );
    let mut many_tables = ACME.to_string();
    for _ in 0..51 {
        many_tables.push_str(&batch(5, "$.requests", "").replace(ACME, ""));
    }
    assert!(
        refusal(&many_tables).contains("gate_batches"),
        "{}",
        refusal(&many_tables)
    );

    // A mode-P CLI is classified by the route map, so a command naming it is refused.
    let proxied = format!(
        "{ACME}\n[[gate_clis]]\nname = \"acme\"\nmode = \"proxy\"\nenv = [\"ACME_API_KEY\"]\n\n[[gate_commands]]\ncli = \"acme\"\nargv = [\"x\"]\noperation = \"acme.invoices.list\"\n"
    );
    let error = refusal(&proxied);
    assert!(
        error.contains("proxied") && error.contains("acme"),
        "{error}"
    );

    // A mapped read needs a session credential; a mapped write needs an executor credential.
    let no_session = change(
        ACME,
        "[[credentials]]\nname = \"acme-read-key\"\nservice = \"acme\"\nkind = \"api_key\"\nscopes = [\"read\"]\ninject_as = { env = \"ACME_API_KEY\" }\nauth = \"bearer\"\n",
        "",
    );
    let error = refusal(&no_session);
    assert!(error.contains("[[credentials]]"), "{error}");
}
