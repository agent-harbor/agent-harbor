// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The three Legal, Ops & Knowledge connectors served by the built
//! `ah-mcp-connector` binary over real pipes (milestone M6;
//! `specs/Department-SaaS-Connectors.md` § Legal and knowledge connector
//! handlers): each lists exactly the tools its packaged Extension's tiers
//! name; Google Docs come back as Markdown with suggestions and comment
//! threads, Notion pages as a one-way Markdown mirror, PandaDoc documents as
//! contract records; the clause diff runs in the connector and sends
//! nothing; DocuSign, which has no API base until the per-tenant host
//! template is approved, is never reached; and the write tools whose slice
//! is not built yet are listed in no mode and never run. Notion's write
//! tools (M6 S1), PandaDoc's (M6 S2) and DocuSign's (M6 S3a) are driven by
//! `legal_write_functions.rs` and, for DocuSign's requests,
//! `legal_docusign_in_process.rs`.
//!
//! What is a stand-in, and why:
//!
//! - **The SaaS APIs are fixture replays** inside an `InterceptingProxy`. A
//!   test cannot hold a live Google, Notion or PandaDoc credential, and the
//!   claims are about what request reaches the provider and how its answer
//!   is normalised, which only a recorder at the receiving end with a known
//!   answer can show. The answers are **hand-authored** from each provider's
//!   public API reference (`tests/fixtures/legal/*.json`, each entry citing
//!   its page and marked `hand_authored`), not captured traffic.
//! - **The proxy stands in for the egress broker** (M7c), terminating TLS
//!   with a per-test CA for the connector's real production host. The binary
//!   is the production one, its API bases are the compile-time constants,
//!   and it reaches them only because `HTTPS_PROXY` and `SSL_CERT_FILE` say
//!   so.
//! - **The credentials are placeholders** (`ah_broker_ref:…`), which is also
//!   what a brokered session would hold.

mod common;

use ah_mcp_connector::connectors::{docusign_pandadoc, google_workspace, notion};
use ah_mcp_connector::test_support::{FixtureSet, RecordedRequest};
use common::{Session, TestLog, assert_reads, legal_fixtures, manifest_tiers};
use serde_json::{Value, json};

const SUITE: &str = "legal_connectors";

const GOOGLE_TOKEN: &str = "ah_broker_ref:google-workspace:google-workspace-oauth";
const NOTION_TOKEN: &str = "ah_broker_ref:notion:notion-integration-token";
const PANDADOC_TOKEN: &str = "ah_broker_ref:pandadoc:pandadoc-oauth";
const DOCUSIGN_TOKEN: &str = "ah_broker_ref:docusign:docusign-oauth";

const NOTION_PAGE: &str = "5c6a28f4-1d2e-4f3a-9b8c-7d6e5f4a3b21";
const NOTION_DATABASE: &str = "0f1e2d3c-4b5a-4968-8776-5a4b3c2d1e0f";
const DOCUSIGN_ACCOUNT: &str = "8f1c2d3e-4a5b-4c6d-8e7f-9a0b1c2d3e4f";

/// The rows of `tests/fixtures/legal/notion-resume.json`.
const ACME_ROW: &str = "2b6f0c9e-8d1a-4c3b-9e7f-1a2b3c4d5e01";
const GLOBEX_ROW: &str = "2b6f0c9e-8d1a-4c3b-9e7f-1a2b3c4d5e02";
const INITECH_ROW: &str = "2b6f0c9e-8d1a-4c3b-9e7f-1a2b3c4d5e03";

/// Acme's `last_edited_time` in that fixture.
const ACME_EDITED: &str = "2026-11-12T10:00:00.000Z";

/// Globex's `last_edited_time` in that fixture: the newest the first poll
/// returns, so its checkpoint. Initech is added at that instant after the
/// first poll.
const CHECKPOINT: &str = "2026-11-12T10:05:00.000Z";

/// The Markdown `gdocs.documents.markdown` renders from the fixture document.
const MSA_MARKDOWN: &str = "# Acme Master Services Agreement\n\n## 1. Pricing and Fees\n\n\
     Fees are a flat annual cap of {--USD 120,000--}{++USD 150,000++}.\n\n\
     ## 2. Limitation of Liability\n\n**Liability is capped at fees paid.**\n\nBy: Jordan Blake\n";

async fn start_session(
    name: &str,
    args: &[&str],
    fixtures: FixtureSet,
    env: &[(&str, &str)],
) -> Session {
    Session::start(SUITE, name, args, fixtures, env).await
}

/// The three handlers and their packaged Extensions.
const CONNECTORS: [(&str, &str); 3] = [
    ("google-workspace", "google-workspace-docs"),
    ("notion", "notion-knowledge"),
    ("docusign-pandadoc", "docusign-pandadoc-legal"),
];

fn invalid(answer: &Value) -> bool {
    answer["error"]["code"] == -32602
}

/// The parsed JSON body of a request the proxy recorded.
fn body_json(request: &RecordedRequest) -> Value {
    serde_json::from_slice(&request.body)
        .unwrap_or_else(|error| panic!("a JSON body ({error}): {request:?}"))
}

/// The rows of a `notion.databases.query` answer as a mirror keys them,
/// `(source_id, last_edited_at)`, in answer order.
fn row_keys(answer: &Value) -> Vec<(String, String)> {
    answer["records"]
        .as_array()
        .unwrap_or_else(|| panic!("records: {answer}"))
        .iter()
        .map(|row| {
            let field = |name: &str| {
                row[name].as_str().unwrap_or_else(|| panic!("{name}: {row}")).to_string()
            };
            (field("source_id"), field("last_edited_at"))
        })
        .collect()
}

fn row_key(id: &str, edited: &str) -> (String, String) {
    (id.to_string(), edited.to_string())
}

/// Each connector lists exactly its packaged Extension's tiers in each mode:
/// the read tier in `read-only` mode, and the read tier followed by the write
/// tier in `write-gated` mode. `notion` (M6 S1) and `docusign-pandadoc`
/// (its two PandaDoc tools, M6 S2, and its two DocuSign tools, M6 S3a) have
/// a write tier (§ Legal and knowledge
/// connector handlers, "Write tools"); `google-workspace` has none yet, so
/// its `write-gated` mode lists nothing more. No forbidden
/// tool is listed, no manifest forbids the `"*"` catch-all, and nothing
/// touches the network. What the write tools do when called is
/// `legal_write_functions.rs`.
#[tokio::test]
async fn each_legal_connector_lists_exactly_its_manifest_tiers_in_each_mode() {
    for (handler, extension) in CONNECTORS {
        let (read, write, forbidden) = manifest_tiers(extension);
        assert!(!read.is_empty(), "{extension}");
        match handler {
            "notion" => assert_eq!(write, notion::WRITE_TOOLS, "{extension}"),
            "docusign-pandadoc" => {
                assert_eq!(write, docusign_pandadoc::WRITE_TOOLS, "{extension}");
            }
            _ => assert!(
                write.is_empty(),
                "{extension} has no write tier until its slice is built: {write:?}"
            ),
        }
        assert!(
            !forbidden.iter().any(|tool| tool == "*"),
            "{extension}: no catch-all, so the decision-O tools stay unclassified"
        );
        for mode in ["read-only", "write-gated"] {
            let mut session = start_session(
                &format!("tiers-{handler}-{mode}"),
                &[handler, "--mode", mode],
                FixtureSet::default(),
                &[],
            )
            .await;
            let listed = session.list().await;
            let mut expected = read.clone();
            if mode == "write-gated" {
                expected.extend(write.iter().cloned());
            }
            assert_eq!(listed, expected, "{handler} --mode {mode}");
            for tool in &forbidden {
                assert!(!listed.contains(tool), "{handler} lists forbidden {tool}");
            }
            let requests = session.finish().await;
            assert!(requests.is_empty(), "{handler}: {requests:?}");
        }
    }
}

/// The write tools whose approval category the catalog makes conditional
/// (Google Docs suggestions and comment replies "`legal.approve` for legal
/// folders"; DocuSign and PandaDoc drafts and sends, whose column reads
/// "`legal.approve` / `publication.approve`") wait on their slice of M6's
/// write tools (and `gdocs.suggestions.create` on an operator question). No
/// manifest tier names them, no mode lists them, and a call with valid
/// arguments is an unknown tool (-32602) that sends nothing, even with the
/// credentials present. The Notion writes left this list with M6 S1, the
/// PandaDoc writes with M6 S2 and the DocuSign writes with M6 S3a (changed
/// with S3a: the `docusign-pandadoc` case is gone, and the test now asserts
/// instead that both DocuSign writes are in the manifest's write tier and
/// the handler's [`docusign_pandadoc::WRITE_TOOLS`], and that
/// `docusign-pandadoc` has no tool left in no tier).
#[tokio::test]
async fn decision_o_tools_are_in_no_tier_and_never_run() {
    /// One connector's decision-O tools: the handler, its Extension, the
    /// tools, the credentials present and, per tool, valid arguments.
    type Case<'a> = (
        &'a str,
        &'a str,
        &'a [&'a str],
        Vec<(&'a str, &'a str)>,
        fn(&str) -> Value,
    );
    let cases: [Case<'_>; 1] = [(
        "google-workspace",
        "google-workspace-docs",
        google_workspace::BLOCKED_ON_DECISION_O,
        vec![("GOOGLE_WORKSPACE_ACCESS_TOKEN", GOOGLE_TOKEN)],
        |_| json!({"document_id": "doc-msa-1", "comment_id": "AAAA1", "content": "Agreed"}),
    )];
    assert_eq!(
        google_workspace::BLOCKED_ON_DECISION_O,
        ["gdocs.comments.reply", "gdocs.suggestions.create"]
    );
    // The DocuSign drafts and sends left this list with M6 S3a: both are in
    // the manifest's write tier and the handler's, and the connector has no
    // tool its manifest leaves unclassified.
    let (_, write, _) = manifest_tiers("docusign-pandadoc-legal");
    for tool in ["docusign.envelopes.create_draft", "docusign.envelopes.send"] {
        assert!(write.iter().any(|t| t == tool), "{tool} is write-gated");
        assert!(
            docusign_pandadoc::WRITE_TOOLS.contains(&tool),
            "the handler runs {tool}"
        );
    }
    for (handler, extension, tools, env, arguments) in cases {
        let (read, write, forbidden) = manifest_tiers(extension);
        for mode in ["read-only", "write-gated"] {
            let mut session = start_session(
                &format!("decision-o-{handler}-{mode}"),
                &[handler, "--mode", mode],
                FixtureSet::default(),
                &env,
            )
            .await;
            let listed = session.list().await;
            for tool in tools {
                let tool = (*tool).to_string();
                assert!(
                    !read.contains(&tool) && !write.contains(&tool) && !forbidden.contains(&tool),
                    "{extension} classifies {tool}"
                );
                assert!(
                    !listed.contains(&tool),
                    "{handler} --mode {mode} lists {tool}"
                );
                let answer = session.call(&tool, arguments(&tool)).await;
                assert!(invalid(&answer), "{tool}: {answer}");
            }
            let requests = session.finish().await;
            assert!(requests.is_empty(), "{handler}: {requests:?}");
        }
    }
}

#[tokio::test]
async fn google_docs_come_back_as_markdown_with_suggestions_and_comment_threads() {
    let mut s = start_session(
        "google-workspace",
        &["google-workspace", "--mode", "read-only"],
        legal_fixtures("google-workspace-reads.json"),
        &[("GOOGLE_WORKSPACE_ACCESS_TOKEN", GOOGLE_TOKEN)],
    )
    .await;

    let files = s
        .read(
            "gdrive.files.list",
            json!({"folder_id": "fold-legal-intake", "page_size": 2}),
        )
        .await;
    assert_eq!(files["kind"], "file");
    assert_eq!(
        files["records"][0],
        json!({"source": "google-drive", "kind": "file", "source_id": "doc-msa-1",
               "name": "Acme MSA (counterparty draft)", "mime_type": "application/vnd.google-apps.document",
               "is_google_doc": true, "modified_at": "2026-11-12T09:30:00.000Z",
               "web_view_link": "https://docs.google.com/document/d/doc-msa-1/edit"})
    );
    assert_eq!(files["records"][1]["is_google_doc"], false);
    assert_eq!(
        files["page"],
        json!({"has_more": true, "next_page_token": "~!!~AI9FV7Q-page2"})
    );
    // The opaque page token travels percent-encoded, with the Docs-only filter.
    let next = s
        .read(
            "gdrive.files.list",
            json!({"folder_id": "fold-legal-intake", "page_size": 2, "page_token": "~!!~AI9FV7Q-page2", "google_docs_only": true}),
        )
        .await;
    assert_eq!(next["count"], 0);
    assert_eq!(next["page"]["has_more"], false);

    let document = s
        .read(
            "gdocs.documents.markdown",
            json!({"document_id": "doc-msa-1"}),
        )
        .await;
    let record = &document["record"];
    assert_eq!(record["source_id"], "doc-msa-1");
    assert_eq!(record["revision_id"], "ALm37BV_rev7");
    assert_eq!(record["markdown"], MSA_MARKDOWN);
    assert_eq!(
        record["suggestion_ids"],
        json!(["suggest.k1", "suggest.k2"])
    );
    // The deleted comment is dropped; the thread keeps its quote and reply.
    assert_eq!(record["comments"].as_array().unwrap().len(), 1);
    assert_eq!(
        record["comments"][0]["author"],
        json!({"full_name": "Dana Lee", "email": "dana@example.com"})
    );
    assert_eq!(record["comments"][0]["quoted_text"], "USD 150,000");
    assert_eq!(record["comments_truncated"], false);
    assert_eq!(
        record["comments_markdown"],
        "## Comment threads\n\n### 1. Dana Lee, 2026-11-12T10:00:00.000Z\n\n> USD 150,000\n\n\
         Our cap is 120k.\n\n- Jordan Blake: Can we meet at 135k?\n"
    );

    let comments = s
        .read(
            "gdocs.comments.list",
            json!({"document_id": "doc-msa-1", "page_size": 1}),
        )
        .await;
    assert_eq!(comments["records"][0]["resolved"], true);
    assert_eq!(comments["page"]["next_page_token"], "c-token-2");

    let sheet = s
        .read(
            "gsheets.values.get",
            json!({"spreadsheet_id": "sheet-vendors", "range": "'Vendors'!A1:C3"}),
        )
        .await;
    assert_eq!(
        sheet["record"],
        json!({"source": "google-sheets", "kind": "sheet_range", "source_id": "sheet-vendors",
               "range": "Vendors!A1:C3", "columns": ["Vendor", "Renewal", "Spend"],
               "rows": [["Acme", "2026-12-01", "$120,000"], ["Globex"]], "truncated": false})
    );

    // A provider error is a tool error with Google's status and body.
    let missing = s
        .call(
            "gdocs.documents.markdown",
            json!({"document_id": "doc-missing", "include_comments": false}),
        )
        .await;
    assert_eq!(missing["result"]["isError"], true, "{missing}");
    assert_eq!(
        missing["result"]["structuredContent"]["details"]["status"],
        404
    );

    // Malformed arguments are refused before anything is sent.
    let sent_before = s.proxy.requests().len();
    for (tool, arguments) in [
        ("gdrive.files.list", json!({"folder_id": "x' or '1'='1"})),
        (
            "gdrive.files.list",
            json!({"folder_id": "f", "page_token": "has space"}),
        ),
        (
            "gdrive.files.list",
            json!({"folder_id": "f", "page_size": 101}),
        ),
        ("gdocs.documents.markdown", json!({"document_id": "../etc"})),
        (
            "gdocs.comments.list",
            json!({"document_id": "d", "extra": 1}),
        ),
        (
            "gsheets.values.get",
            json!({"spreadsheet_id": "s", "range": "A".repeat(257)}),
        ),
        (
            "gsheets.values.get",
            json!({"spreadsheet_id": "s", "range": "A1\tB2"}),
        ),
    ] {
        let answer = s.call(tool, arguments.clone()).await;
        assert!(invalid(&answer), "{tool} {arguments}: {answer}");
    }
    assert_eq!(s.proxy.requests().len(), sent_before);

    let requests = s.finish().await;
    let drive: Vec<_> = requests
        .iter()
        .filter(|r| r.tunnel.as_deref() == Some("www.googleapis.com:443"))
        .cloned()
        .collect();
    let docs: Vec<_> = requests
        .iter()
        .filter(|r| r.tunnel.as_deref() == Some("docs.googleapis.com:443"))
        .cloned()
        .collect();
    let sheets: Vec<_> = requests
        .iter()
        .filter(|r| r.tunnel.as_deref() == Some("sheets.googleapis.com:443"))
        .cloned()
        .collect();
    assert_eq!(
        drive.len() + docs.len() + sheets.len(),
        requests.len(),
        "{requests:#?}"
    );
    assert_eq!(
        assert_reads(&drive, "www.googleapis.com", GOOGLE_TOKEN).len(),
        4
    );
    let docs_paths = assert_reads(&docs, "docs.googleapis.com", GOOGLE_TOKEN);
    assert!(
        docs_paths[0].ends_with("?suggestionsViewMode=SUGGESTIONS_INLINE"),
        "{docs_paths:?}"
    );
    assert_eq!(
        assert_reads(&sheets, "sheets.googleapis.com", GOOGLE_TOKEN),
        [
            "/v4/spreadsheets/sheet-vendors/values/%27Vendors%27%21A1%3AC3?majorDimension=ROWS&valueRenderOption=FORMATTED_VALUE"
        ]
    );
}

#[tokio::test]
async fn notion_pages_mirror_to_markdown_and_database_rows_flatten() {
    let mut s = start_session(
        "notion",
        &["notion", "--mode", "read-only"],
        legal_fixtures("notion-reads.json"),
        &[("NOTION_ACCESS_TOKEN", NOTION_TOKEN)],
    )
    .await;

    let found = s.read("notion.search", json!({"query": "vendor", "page_size": 10})).await;
    assert_eq!(found["records"][0]["kind"], "page");
    assert_eq!(found["records"][0]["title"], "Vendor policy");
    assert_eq!(found["records"][1]["kind"], "database");
    assert_eq!(found["records"][1]["title"], "Vendor registry");
    assert_eq!(found["records"][1]["columns"], json!(["Name", "Status"]));
    assert_eq!(
        found["records"][1]["parent"],
        json!({"type": "page_id", "id": NOTION_PAGE})
    );

    let page = s.read("notion.pages.get", json!({"page_id": NOTION_PAGE})).await;
    assert_eq!(
        page["record"]["parent"],
        json!({"type": "workspace", "id": null})
    );

    let mirror = s.read("notion.pages.markdown", json!({"page_id": NOTION_PAGE})).await;
    let record = &mirror["record"];
    assert_eq!(
        record["markdown"],
        "# Vendor policy\n\n## Approved vendors\n\n- Acme\n   **SOC 2 Type II**\n- [x] Signed DPA on file\n"
    );
    assert_eq!(record["blocks_read"], 4);
    assert_eq!(record["blocks_truncated"], false);

    let rows = s
        .read(
            "notion.databases.query",
            json!({"database_id": NOTION_DATABASE, "edited_after": "2026-11-01T02:00:00+02:00"}),
        )
        .await;
    assert_eq!(
        rows["records"][0]["properties"],
        json!({"Name": "Acme", "Status": "Active", "Renewal": {"start": "2026-12-01", "end": null},
               "Owner": [{"full_name": "Dana Lee", "email": "dana@example.com"}], "Annual spend": 120000})
    );
    assert_eq!(
        rows["page"],
        json!({"has_more": true, "next_cursor": "row-cursor-2"})
    );

    let sent_before = s.proxy.requests().len();
    for (tool, arguments) in [
        ("notion.search", json!({"object": "user"})),
        ("notion.pages.get", json!({"page_id": "a/b"})),
        (
            "notion.databases.query",
            json!({"database_id": NOTION_DATABASE, "edited_after": "yesterday"}),
        ),
        (
            "notion.databases.query",
            json!({"database_id": NOTION_DATABASE, "filter": {}}),
        ),
    ] {
        let answer = s.call(tool, arguments.clone()).await;
        assert!(invalid(&answer), "{tool} {arguments}: {answer}");
    }
    assert_eq!(s.proxy.requests().len(), sent_before);

    let requests = s.finish().await;
    for request in &requests {
        assert_eq!(
            request.tunnel.as_deref(),
            Some("api.notion.com:443"),
            "{request:?}"
        );
        assert_eq!(
            request.header("notion-version"),
            Some(notion::NOTION_VERSION)
        );
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {NOTION_TOKEN}").as_str())
        );
    }
    let targets: Vec<String> =
        requests.iter().map(|r| format!("{} {}", r.method, r.path)).collect();
    assert_eq!(
        targets,
        [
            "POST /v1/search".to_string(),
            format!("GET /v1/pages/{NOTION_PAGE}"),
            format!("GET /v1/pages/{NOTION_PAGE}"),
            format!("GET /v1/blocks/{NOTION_PAGE}/children?page_size=100"),
            format!(
                "GET /v1/blocks/{NOTION_PAGE}/children?page_size=100&start_cursor=a1b2c3d4-0000-4000-8000-000000000001"
            ),
            "GET /v1/blocks/9f8e7d6c-5b4a-4321-8fed-cba987654321/children?page_size=100"
                .to_string(),
            format!("POST /v1/databases/{NOTION_DATABASE}/query"),
        ]
    );
    // `edited_after` reached Notion as the inclusive `on_or_after`
    // (§ Legal and knowledge connector handlers, "Notion mirror"), at the
    // instant normalised to UTC.
    let query = requests.last().expect("the database query was sent");
    assert_eq!(
        body_json(query),
        json!({
            "page_size": 100,
            "sorts": [{"timestamp": "last_edited_time", "direction": "ascending"}],
            "filter": {"timestamp": "last_edited_time",
                       "last_edited_time": {"on_or_after": "2026-11-01T00:00:00Z"}},
        })
    );
}

/// A mirror that resumes from its checkpoint gets back every row edited at
/// that instant, each once (`specs/Department-SaaS-Connectors.md` § Legal and
/// knowledge connector handlers, "Notion mirror"). The first poll returns
/// Acme and Globex, and Globex's `last_edited_at` is its checkpoint; Initech
/// is then added at that same instant. The resumed poll passes the
/// checkpoint as `edited_after`, which the handler sends as Notion's
/// inclusive `on_or_after`, so Initech comes back. Globex comes back too,
/// once, with the id and `last_edited_at` the first poll returned: the key by
/// which the `notion-mirror` skill ("File") skips a row the mirror already
/// holds. The connector keeps no poll state; skipping is the mirror's. The
/// fixtures also answer the exclusive `after` the handler used to send, as
/// Notion would (no row is edited after the checkpoint), which is how a
/// resumed poll missed Initech.
#[tokio::test]
async fn a_resumed_notion_poll_returns_rows_edited_at_its_checkpoint_once() {
    let mut s = start_session(
        "notion-resume",
        &["notion", "--mode", "read-only"],
        legal_fixtures("notion-resume.json"),
        &[("NOTION_ACCESS_TOKEN", NOTION_TOKEN)],
    )
    .await;

    // The first poll reads every row, oldest edit first; its checkpoint is
    // the newest `last_edited_at` among them.
    let first = s
        .read(
            "notion.databases.query",
            json!({"database_id": NOTION_DATABASE}),
        )
        .await;
    let saved = row_keys(&first);
    assert_eq!(
        saved,
        [
            row_key(ACME_ROW, ACME_EDITED),
            row_key(GLOBEX_ROW, CHECKPOINT)
        ]
    );
    let checkpoint = saved.iter().map(|(_, edited)| edited.clone()).max().expect("saved rows");

    // Resumed from the checkpoint: the row added at that instant since the
    // first poll is returned, and the checkpoint's own row once, unchanged.
    let resumed = s
        .read(
            "notion.databases.query",
            json!({"database_id": NOTION_DATABASE, "edited_after": checkpoint}),
        )
        .await;
    let fetched = row_keys(&resumed);
    assert_eq!(
        fetched,
        [
            row_key(GLOBEX_ROW, CHECKPOINT),
            row_key(INITECH_ROW, CHECKPOINT)
        ],
        "{resumed}"
    );
    assert_eq!(resumed["count"], 2);

    // What reached Notion: the full query, then the inclusive filter at the
    // checkpoint, normalised to UTC.
    let requests = s.finish().await;
    let query = format!("/v1/databases/{NOTION_DATABASE}/query");
    for request in &requests {
        assert_eq!(
            request.tunnel.as_deref(),
            Some("api.notion.com:443"),
            "{request:?}"
        );
        assert_eq!(
            (request.method.as_str(), request.path.as_str()),
            ("POST", query.as_str())
        );
    }
    let sorts = json!([{"timestamp": "last_edited_time", "direction": "ascending"}]);
    assert_eq!(
        requests.iter().map(body_json).collect::<Vec<_>>(),
        [
            json!({"page_size": 100, "sorts": sorts}),
            json!({"page_size": 100, "sorts": sorts,
                   "filter": {"timestamp": "last_edited_time",
                              "last_edited_time": {"on_or_after": "2026-11-12T10:05:00Z"}}}),
        ]
    );
}

/// PandaDoc's intake queue and a document's details are read with the
/// bearer token; the clause diff of the ingested MSA against the shipped
/// playbook runs in the connector and sends nothing; a DocuSign read checks
/// its arguments and sends nothing, since there is no DocuSign API base.
#[tokio::test]
async fn pandadoc_intake_and_clause_diffs_run_and_docusign_is_never_reached() {
    let mut s = start_session(
        "docusign-pandadoc",
        &["docusign-pandadoc", "--mode", "read-only"],
        legal_fixtures("pandadoc-reads.json"),
        &[
            ("PANDADOC_ACCESS_TOKEN", PANDADOC_TOKEN),
            ("DOCUSIGN_ACCESS_TOKEN", DOCUSIGN_TOKEN),
        ],
    )
    .await;

    let queue = s
        .read(
            "pandadoc.documents.list",
            json!({"status": "draft", "query": "MSA", "count": 2}),
        )
        .await;
    assert_eq!(
        queue["records"][0],
        json!({"source": "pandadoc", "kind": "contract", "source_id": "msFYActMfJHqNTKH8YSvF1",
               "name": "Acme MSA", "status": "draft", "created_at": "2026-11-10T10:00:00.000000Z",
               "modified_at": "2026-11-12T10:00:00.000000Z", "expires_at": null})
    );
    assert_eq!(queue["page"], json!({"has_more": true, "next_page": 2}));

    let details = s
        .read(
            "pandadoc.documents.details",
            json!({"document_id": "msFYActMfJHqNTKH8YSvF1"}),
        )
        .await;
    let record = &details["record"];
    assert_eq!(record["status"], "sent");
    assert_eq!(
        (&record["total"], &record["currency"]),
        (&json!("120000.00"), &json!("USD"))
    );
    assert_eq!(record["template_id"], "tmplMSA2026");
    assert_eq!(
        record["signers"],
        json!([
            {"signer_name": "Jordan Blake", "email": "jordan@acme.example", "role": "Client", "completed": false, "signing_order": 1},
            {"signer_name": "Dana", "email": "dana@example.com", "role": "Vendor", "completed": true, "signing_order": null},
        ])
    );
    assert_eq!(
        record["tokens"],
        json!([{"name": "Client.Company", "value": "Acme Corp"}])
    );

    let revoked = s
        .call(
            "pandadoc.documents.details",
            json!({"document_id": "revokedDoc"}),
        )
        .await;
    assert_eq!(revoked["result"]["isError"], true, "{revoked}");
    assert_eq!(
        revoked["result"]["structuredContent"]["details"]["status"],
        403
    );

    let sent_before = s.proxy.requests().len();
    let diff = s
        .read(
            "legal.clauses.diff",
            json!({"document_markdown": MSA_MARKDOWN}),
        )
        .await;
    let record = &diff["record"];
    assert_eq!(
        record["playbook"],
        "ah-lib/templates/Commercial-Terms-Quote-And-SLA.md"
    );
    assert_eq!(record["document_title"], "Acme Master Services Agreement");
    assert_eq!(
        record["summary"],
        json!({"playbook_clauses": 6, "document_clauses": 2, "matched": 1, "changed": 1, "missing": 5, "extra": 1})
    );
    let pricing = &record["clauses"][0];
    assert_eq!(pricing["status"], "matched");
    assert_eq!(pricing["document_clause"], "1. Pricing and Fees");
    let redline = pricing["redline"].as_str().unwrap();
    assert!(
        redline.contains("{++Fees are a flat annual cap of {--USD 120,000--}{++USD 150,000++}.++}"),
        "{redline}"
    );
    let extra = record["clauses"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(extra["status"], "extra");
    assert_eq!(extra["document_clause"], "2. Limitation of Liability");
    // A given playbook replaces the template.
    let own = s
        .read(
            "legal.clauses.diff",
            json!({"document_markdown": MSA_MARKDOWN, "playbook_markdown": "## Limitation of liability\n\nLiability is capped at fees paid.\n"}),
        )
        .await;
    assert_eq!(own["record"]["playbook"], "provided");
    assert_eq!(own["record"]["clauses"][0]["status"], "matched");

    // DocuSign: a valid read is a tool error that sends nothing; a bad one
    // is -32602.
    let envelopes = s
        .call(
            "docusign.envelopes.list",
            json!({"account_id": DOCUSIGN_ACCOUNT, "from_date": "2026-11-01"}),
        )
        .await;
    assert_eq!(envelopes["result"]["isError"], true, "{envelopes}");
    let message = envelopes["result"]["content"][0]["text"].as_str().unwrap();
    assert!(message.contains("Nothing was sent"), "{message}");
    for (tool, arguments) in [
        (
            "docusign.envelopes.list",
            json!({"account_id": DOCUSIGN_ACCOUNT}),
        ),
        (
            "docusign.envelopes.list",
            json!({"account_id": "a?b", "from_date": "2026-11-01"}),
        ),
        (
            "pandadoc.documents.list",
            json!({"status": "document.draft"}),
        ),
        ("pandadoc.documents.details", json!({"document_id": "x#y"})),
        ("legal.clauses.diff", json!({"document_markdown": ""})),
        (
            "legal.clauses.diff",
            json!({"document_markdown": "x".repeat(512 * 1024 + 1)}),
        ),
    ] {
        let answer = s.call(tool, arguments.clone()).await;
        assert!(invalid(&answer), "{tool}: {answer}");
    }
    assert_eq!(
        s.proxy.requests().len(),
        sent_before,
        "the diff and DocuSign sent nothing"
    );

    let connects = s.proxy.connects();
    let requests = s.finish().await;
    assert!(
        connects.iter().all(|host| host == "api.pandadoc.com:443"),
        "only PandaDoc is reached: {connects:?}"
    );
    let paths = assert_reads(&requests, "api.pandadoc.com", PANDADOC_TOKEN);
    assert_eq!(
        paths,
        [
            "/public/v1/documents?count=2&page=1&order_by=-date_modified&status=0&q=MSA",
            "/public/v1/documents/msFYActMfJHqNTKH8YSvF1/details",
            "/public/v1/documents/revokedDoc/details",
        ]
    );
}

/// Without a credential the connector still lists its tools; a call is a
/// tool error naming the variable and opens no tunnel. The PandaDoc and
/// DocuSign credentials are independent.
#[tokio::test]
async fn a_missing_legal_credential_is_a_tool_error_and_sends_nothing() {
    for (handler, tool, arguments, var) in [
        (
            "google-workspace",
            "gdocs.documents.markdown",
            json!({"document_id": "doc-msa-1"}),
            google_workspace::CREDENTIAL_ENV,
        ),
        (
            "notion",
            "notion.pages.get",
            json!({"page_id": NOTION_PAGE}),
            notion::CREDENTIAL_ENV,
        ),
        (
            "docusign-pandadoc",
            "pandadoc.documents.list",
            json!({}),
            docusign_pandadoc::PANDADOC_CREDENTIAL_ENV,
        ),
    ] {
        let env: Vec<(&str, &str)> = if handler == "docusign-pandadoc" {
            vec![("DOCUSIGN_ACCESS_TOKEN", DOCUSIGN_TOKEN)]
        } else {
            Vec::new()
        };
        let mut s = start_session(
            &format!("no-credential-{handler}"),
            &[handler, "--mode", "read-only"],
            FixtureSet::default(),
            &env,
        )
        .await;
        assert!(!s.list().await.is_empty());
        let answer = s.call(tool, arguments).await;
        assert_eq!(answer["result"]["isError"], true, "{answer}");
        let message = answer["result"]["content"][0]["text"].as_str().unwrap();
        assert!(message.contains(&format!("{var} is not set")), "{message}");
        // The clause diff needs no credential.
        if handler == "docusign-pandadoc" {
            let diff = s
                .read(
                    "legal.clauses.diff",
                    json!({"document_markdown": "## Pricing\n\nx\n"}),
                )
                .await;
            assert_eq!(diff["record"]["summary"]["matched"], 1);
        }
        let connects = s.proxy.connects();
        let requests = s.finish().await;
        assert!(
            requests.is_empty() && connects.is_empty(),
            "{handler}: {connects:?}"
        );
    }
}

/// The `tools/list` entry of `tool` as the session's server lists it.
async fn listed_tool(s: &mut Session, tool: &str) -> Value {
    let answer = s
        .connector
        .request(
            &json!({"jsonrpc": "2.0", "id": 1000, "method": "tools/list"}),
            &mut s.log,
        )
        .await;
    answer["result"]["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|entry| entry["name"] == tool))
        .cloned()
        .unwrap_or_else(|| panic!("{tool} is listed: {answer}"))
}

/// `tools/call` of `tool` with `arguments` too large to log (the log notes
/// their size only); the whole answer.
async fn call_unlogged(s: &mut Session, id: u64, tool: &str, arguments: Value) -> Value {
    let mut line = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": tool, "arguments": arguments}}))
    .expect("serialize");
    line.push(b'\n');
    s.log.note(&format!(
        ">> tools/call {tool}: {} bytes, not logged",
        line.len()
    ));
    s.connector.write_raw_unlogged(&line).await;
    s.connector.answer(&mut s.log).await
}

/// Fail with a short message when `actual` is not `expected`, both written
/// to the test log (they can be tens of kilobytes).
fn assert_same(log: &mut TestLog, what: &str, actual: &Value, expected: &Value) {
    if actual != expected {
        log.note(&format!("{what}\nactual:   {actual}\nexpected: {expected}"));
        panic!("{what}: the answer differs from the expected one (both are in the test log)");
    }
}

/// `legal.clauses.diff` takes each Markdown text up to 512 KiB
/// ([`docusign_pandadoc::MAX_DIFF_MARKDOWN`] characters) and its input schema
/// says so (§ Legal and knowledge connector handlers, "Clause diff": "each at
/// most 512 KiB"): each text is a string of 1 to 524288 characters, only
/// `document_markdown` is required and no other key is accepted. A text of
/// exactly that length is accepted, as the document or as the playbook; one
/// character more is `-32602`. Nothing is sent.
#[tokio::test]
async fn the_clause_diff_takes_each_text_up_to_its_advertised_bound() {
    let mut s = start_session(
        "clause-diff-bounds",
        &["docusign-pandadoc", "--mode", "read-only"],
        FixtureSet::default(),
        &[],
    )
    .await;
    assert_eq!(docusign_pandadoc::MAX_DIFF_MARKDOWN, 512 * 1024);
    let tool = listed_tool(&mut s, "legal.clauses.diff").await;
    let schema = &tool["inputSchema"];
    assert_eq!(schema["required"], json!(["document_markdown"]), "{tool}");
    assert_eq!(schema["additionalProperties"], false, "{tool}");
    for key in ["document_markdown", "playbook_markdown"] {
        let field = &schema["properties"][key];
        assert_eq!(
            (&field["type"], &field["minLength"], &field["maxLength"]),
            (
                &json!("string"),
                &json!(1),
                &json!(docusign_pandadoc::MAX_DIFF_MARKDOWN)
            ),
            "{key}: {tool}"
        );
    }

    let at_most = "x".repeat(docusign_pandadoc::MAX_DIFF_MARKDOWN);
    let over = "x".repeat(docusign_pandadoc::MAX_DIFF_MARKDOWN + 1);
    // The document at the bound: one unsegmented clause, against the template.
    let answer = call_unlogged(
        &mut s,
        2000,
        "legal.clauses.diff",
        json!({"document_markdown": at_most}),
    )
    .await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let record = &answer["result"]["structuredContent"]["record"];
    assert_eq!(
        (
            &record["document_segmented"],
            &record["summary"]["document_clauses"]
        ),
        (&json!(false), &json!(1)),
        "{answer}"
    );
    // The playbook at the bound replaces the template.
    let answer = call_unlogged(
        &mut s,
        2001,
        "legal.clauses.diff",
        json!({"document_markdown": "## Pricing\n\nOne flat cap.\n", "playbook_markdown": at_most}),
    )
    .await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let record = &answer["result"]["structuredContent"]["record"];
    assert_eq!(record["playbook"], "provided", "{answer}");
    assert_eq!(record["summary"]["playbook_clauses"], 1, "{answer}");
    // One character more, either text: refused.
    for (id, arguments) in [
        (2002, json!({"document_markdown": over})),
        (
            2003,
            json!({"document_markdown": "## Pricing\n", "playbook_markdown": over}),
        ),
    ] {
        let answer = call_unlogged(&mut s, id, "legal.clauses.diff", arguments).await;
        assert!(invalid(&answer), "{answer}");
    }
    let connects = s.proxy.connects();
    let requests = s.finish().await;
    assert!(requests.is_empty() && connects.is_empty(), "{connects:?}");
}

/// Body lines `"{prefix} 1."` to `"{prefix} {count}."`.
fn numbered_lines(prefix: &str, count: usize) -> Vec<String> {
    (1..=count).map(|i| format!("{prefix} {i}.")).collect()
}

/// A Markdown text of `## ` clauses, each heading followed by its body lines.
fn clauses_markdown(clauses: &[(&str, &[String])]) -> String {
    clauses
        .iter()
        .map(|(heading, lines)| format!("## {heading}\n\n{}\n", lines.join("\n")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The clause diff (§ Legal and knowledge connector handlers, "Clause diff";
/// [`ah_mcp_connector::connectors::contract_clauses`]) pairs clauses by
/// heading and, for each pair, diffs the bodies line by line:
///
/// - the line diff is minimal, a longest common subsequence: as many lines
///   are unchanged as the two bodies share in order (a line inserted before
///   two repeated lines leaves both unchanged; two lines dropped from the
///   front leave the two that follow unchanged), each run of removals before
///   the additions that replace it, and the counts are those of the redline;
/// - a pair with more than 1500 body lines on either side
///   ([`ah_mcp_connector::connectors::contract_clauses::MAX_DIFF_LINES`]) is
///   reported with its line counts only, `diffed: false`, and counted as
///   changed (its line counts differ); a pair of exactly 1500 lines is still
///   diffed.
///
/// The whole record is asserted, summary included. The tool sends nothing.
#[tokio::test]
async fn clause_diffs_are_minimal_and_bounded_at_1500_lines_a_clause() {
    use ah_mcp_connector::connectors::contract_clauses::MAX_DIFF_LINES;
    assert_eq!(MAX_DIFF_LINES, 1500);
    let lines = |items: &[&str]| -> Vec<String> { items.iter().map(|s| s.to_string()).collect() };
    let cap = "Liability is capped at fees paid.";
    let carve_outs = numbered_lines("Carve-out", MAX_DIFF_LINES - 1);
    let liability: Vec<String> =
        std::iter::once(cap.to_string()).chain(carve_outs.clone()).collect();
    // Each clause: its heading, the playbook's body, the document's body.
    let clauses: [(&str, Vec<String>, Vec<String>); 5] = [
        (
            "Payment",
            lines(&["Reserved.", "Reserved."]),
            lines(&["Late fee 2%.", "Reserved.", "Reserved."]),
        ),
        (
            "Renewal",
            lines(&["Reserved.", "Late fee 2%.", "Net 30.", "Reserved."]),
            lines(&["Net 30.", "Reserved."]),
        ),
        (
            "Warranty",
            numbered_lines("Warranty term", MAX_DIFF_LINES + 1),
            lines(&["Warranty term 1."]),
        ),
        (
            "Indemnity",
            lines(&["Each party indemnifies the other."]),
            numbered_lines("Indemnity term", MAX_DIFF_LINES + 1),
        ),
        ("Liability", lines(&[cap]), liability),
    ];
    let playbook =
        clauses_markdown(&clauses.iter().map(|(h, p, _)| (*h, p.as_slice())).collect::<Vec<_>>());
    let document =
        clauses_markdown(&clauses.iter().map(|(h, _, d)| (*h, d.as_slice())).collect::<Vec<_>>());

    let diffed =
        |heading: &str, sizes: (usize, usize), counts: (usize, usize, usize), redline: String| {
            json!({"status": "matched", "playbook_clause": heading, "document_clause": heading,
               "match_score": "1.00", "playbook_lines": sizes.0, "document_lines": sizes.1,
               "diffed": true, "unchanged_lines": counts.0, "removed_lines": counts.1,
               "added_lines": counts.2, "redline": redline})
        };
    let counted_only = |heading: &str, sizes: (usize, usize)| {
        json!({"status": "matched", "playbook_clause": heading, "document_clause": heading,
               "match_score": "1.00", "playbook_lines": sizes.0, "document_lines": sizes.1,
               "diffed": false})
    };
    let liability_redline = std::iter::once(cap.to_string())
        .chain(carve_outs.iter().map(|line| format!("{{++{line}++}}")))
        .collect::<Vec<_>>()
        .join("\n");
    let expected = json!({
        "playbook": "provided",
        "playbook_title": null,
        "document_title": null,
        "document_segmented": true,
        "clauses": [
            diffed("Payment", (2, 3), (2, 0, 1), "{++Late fee 2%.++}\nReserved.\nReserved.".into()),
            diffed("Renewal", (4, 2), (2, 2, 0), "{--Reserved.--}\n{--Late fee 2%.--}\nNet 30.\nReserved.".into()),
            counted_only("Warranty", (MAX_DIFF_LINES + 1, 1)),
            counted_only("Indemnity", (1, MAX_DIFF_LINES + 1)),
            diffed("Liability", (1, MAX_DIFF_LINES), (1, 0, MAX_DIFF_LINES - 1), liability_redline),
        ],
        "summary": {"playbook_clauses": 5, "document_clauses": 5, "matched": 5, "changed": 5,
                    "missing": 0, "extra": 0},
    });

    let mut s = start_session(
        "clause-diff-minimal-bounded",
        &["docusign-pandadoc", "--mode", "read-only"],
        FixtureSet::default(),
        &[],
    )
    .await;
    let answer = call_unlogged(
        &mut s,
        2000,
        "legal.clauses.diff",
        json!({"document_markdown": document, "playbook_markdown": playbook}),
    )
    .await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let record = answer["result"]["structuredContent"]["record"].clone();
    for (index, entry) in expected["clauses"].as_array().unwrap().iter().enumerate() {
        assert_same(
            &mut s.log,
            &format!("clause {index} ({})", entry["playbook_clause"]),
            &record["clauses"][index],
            entry,
        );
    }
    assert_same(&mut s.log, "the whole record", &record, &expected);
    let connects = s.proxy.connects();
    let requests = s.finish().await;
    assert!(requests.is_empty() && connects.is_empty(), "{connects:?}");
}

/// The Drive comments path `comment_page` reads, for one page.
fn comments_path(document: &str, token: Option<&str>) -> String {
    format!(
        "/drive/v3/files/{document}/comments?fields=comments%28id%2Cauthor%28displayName%2CemailAddress%29%2Ccontent%2CquotedFileContent%28value%29%2Cresolved%2Cdeleted%2CcreatedTime%2CmodifiedTime%2Creplies%28id%2Cauthor%28displayName%2CemailAddress%29%2Ccontent%2Caction%2Cdeleted%2CcreatedTime%29%29%2CnextPageToken&pageSize=100&includeDeleted=false{}",
        token.map(|token| format!("&pageToken={token}")).unwrap_or_default()
    )
}

/// `gdocs.documents.markdown` (§ Legal and knowledge connector handlers,
/// "Google Docs as Markdown"; [`google_workspace::document_markdown`]):
/// `TITLE` is a level-1 heading, `HEADING_1` to `HEADING_5` are levels 2 to
/// 6 and `HEADING_6` is level 6 too. Its comment threads are read at most
/// five pages of 100 ([`google_workspace::MAX_COMMENT_PAGES`]): a document
/// whose fifth page still names a next one is read five pages, never the
/// sixth, and says `comments_truncated: true`; one whose fifth page is its
/// last says `false`. The exchanges exist only for this test (an in-test
/// fixture set).
#[tokio::test]
async fn google_docs_keep_every_heading_level_and_read_at_most_five_comment_pages() {
    assert_eq!(google_workspace::MAX_COMMENT_PAGES, 5);
    let paragraph = |style: &str, text: &str| {
        json!({"paragraph": {"elements": [{"textRun": {"content": format!("{text}\n"), "textStyle": {}}}],
                             "paragraphStyle": {"namedStyleType": style}}})
    };
    let headed = json!({"documentId": "doc-headings", "title": "MSA", "revisionId": "rev1", "body": {"content": [
        paragraph("TITLE", "Master Services Agreement"),
        paragraph("HEADING_1", "Fees"),
        paragraph("HEADING_2", "Invoices"),
        paragraph("HEADING_3", "Late fees"),
        paragraph("HEADING_4", "Interest"),
        paragraph("HEADING_5", "Rate"),
        paragraph("HEADING_6", "Cap"),
        paragraph("NORMAL_TEXT", "Body."),
    ]}});
    let mut fixtures = vec![
        json!({"method": "GET", "path": "/v1/documents/doc-headings?suggestionsViewMode=SUGGESTIONS_INLINE", "body": headed}),
        json!({"method": "GET", "path": "/v1/documents/doc-five-pages?suggestionsViewMode=SUGGESTIONS_INLINE",
               "body": {"documentId": "doc-five-pages", "body": {"content": [paragraph("NORMAL_TEXT", "Short.")]}}}),
    ];
    // Five pages of one comment each; the fifth page of `doc-headings` still
    // names a sixth, the fifth of `doc-five-pages` does not.
    for document in ["doc-headings", "doc-five-pages"] {
        for page in 1..=5 {
            let token = (page > 1).then(|| format!("t{page}"));
            let next = (page < 5 || document == "doc-headings").then(|| format!("t{}", page + 1));
            fixtures.push(json!({"method": "GET", "path": comments_path(document, token.as_deref()),
                "body": {"comments": [{"id": format!("c{page}"), "author": {"displayName": "Dana Lee"},
                                       "content": format!("Comment {page}"), "resolved": false,
                                       "createdTime": "2026-11-12T10:00:00.000Z", "replies": []}],
                         "nextPageToken": next}}));
        }
    }
    let fixtures = FixtureSet::from_json(&Value::Array(fixtures).to_string()).expect("fixtures");
    let mut s = start_session(
        "google-headings-comment-pages",
        &["google-workspace", "--mode", "read-only"],
        fixtures,
        &[("GOOGLE_WORKSPACE_ACCESS_TOKEN", GOOGLE_TOKEN)],
    )
    .await;

    let ids = |record: &Value| -> Vec<Value> {
        record["comments"]
            .as_array()
            .map(|c| c.iter().map(|c| c["source_id"].clone()).collect())
            .unwrap_or_default()
    };
    let five = json!(["c1", "c2", "c3", "c4", "c5"]);
    let document = s
        .read(
            "gdocs.documents.markdown",
            json!({"document_id": "doc-headings"}),
        )
        .await;
    let record = &document["record"];
    assert_eq!(
        record["markdown"],
        "# Master Services Agreement\n\n## Fees\n\n### Invoices\n\n#### Late fees\n\n\
         ##### Interest\n\n###### Rate\n\n###### Cap\n\nBody.\n"
    );
    assert_eq!(Value::Array(ids(record)), five, "{document}");
    assert_eq!(record["comments_truncated"], true, "{document}");
    let document = s
        .read(
            "gdocs.documents.markdown",
            json!({"document_id": "doc-five-pages"}),
        )
        .await;
    let record = &document["record"];
    assert_eq!(record["markdown"], "Short.\n");
    assert_eq!(Value::Array(ids(record)), five, "{document}");
    assert_eq!(record["comments_truncated"], false, "{document}");

    let requests = s.finish().await;
    let drive: Vec<_> = requests
        .iter()
        .filter(|r| r.tunnel.as_deref() == Some("www.googleapis.com:443"))
        .cloned()
        .collect();
    let expected: Vec<String> = ["doc-headings", "doc-five-pages"]
        .iter()
        .flat_map(|document| {
            (1..=5).map(move |page| {
                comments_path(document, (page > 1).then(|| format!("t{page}")).as_deref())
            })
        })
        .collect();
    assert_eq!(
        assert_reads(&drive, "www.googleapis.com", GOOGLE_TOKEN),
        expected
    );
    assert_eq!(
        requests.len(),
        drive.len() + 2,
        "two document reads: {requests:#?}"
    );
}

/// A Notion block tree as Markdown (§ Legal and knowledge connector
/// handlers, "Notion mirror"; [`notion::blocks_markdown`]): a quote is a
/// `> ` block quote, and a code block is a fence that names its language as
/// Notion names it, `c++` and `objective-c` included.
#[test]
fn notion_quotes_and_code_languages_render_as_markdown() {
    let mut log = TestLog::new(SUITE, "notion-quotes-and-code");
    let rich = |text: &str| json!([{"type": "text", "plain_text": text, "annotations": {}}]);
    let block = |kind: &str, payload: Value| json!({"object": "block", "type": kind, kind: payload, "has_children": false});
    let blocks = [
        block(
            "quote",
            json!({"rich_text": rich("Time is of the essence.")}),
        ),
        block(
            "code",
            json!({"rich_text": rich("int cap = 120000;"), "language": "c++"}),
        ),
        block(
            "code",
            json!({"rich_text": rich("NSInteger cap;"), "language": "objective-c"}),
        ),
    ];
    let markdown = notion::blocks_markdown(&blocks);
    log.note(&markdown);
    assert_eq!(
        markdown,
        "> Time is of the essence.\n\n```c++\nint cap = 120000;\n```\n\n\
         ```objective-c\nNSInteger cap;\n```\n"
    );
}
