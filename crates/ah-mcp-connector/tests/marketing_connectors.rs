// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The four Marketing, Growth & CRM connectors served by the built
//! `ah-mcp-connector` binary over real pipes (milestone M5;
//! `specs/Department-SaaS-Connectors.md` § Marketing and CRM connector
//! handlers): each lists exactly the tools its packaged Extension's tiers
//! name, each read tool reaches the provider's documented endpoint with the
//! bearer credential and normalises the answer, no write tool is executed by
//! the server, and the Salesforce connector, which has no API base until the
//! per-tenant host template is approved, sends nothing at all.
//!
//! What is a stand-in, and why:
//!
//! - **The SaaS APIs are fixture replays** inside an `InterceptingProxy`. A
//!   test cannot hold a live HubSpot, Google, WordPress.com, Webflow, X or
//!   LinkedIn credential, and the claims are about what request reaches the
//!   provider and how its answer is normalised, which only a recorder at the
//!   receiving end with a known answer can show. The answers are
//!   **hand-authored** from each provider's public API reference
//!   (`tests/fixtures/marketing/*.json`, each entry citing its page and
//!   marked `hand_authored`), not captured traffic. Where one endpoint is
//!   called twice with different bodies (a search, two report periods) the
//!   fixture names the request body it answers.
//! - **The proxy stands in for the egress broker** (M7c), terminating TLS
//!   with a per-test CA for the connector's real production host. The binary
//!   is the production one, its API bases are the compile-time constants,
//!   and it reaches them only because `HTTPS_PROXY` and `SSL_CERT_FILE` say
//!   so.
//! - **The credentials are placeholders** (`ah_broker_ref:…`), which is also
//!   what a brokered session would hold. WordPress.com's is the executor's
//!   `wordpress-com-write-oauth`, in a process started as the approved-call
//!   executor starts one: the session holds no WordPress.com credential
//!   (operator option 2, 2026-11-23; § Marketing and CRM connector handlers,
//!   "WordPress.com: every call is an approved call").

mod common;

use ah_mcp_connector::test_support::FixtureSet;
use common::{Session, assert_reads, manifest_tiers, marketing_fixtures};
use serde_json::{Value, json};

const SUITE: &str = "marketing_connectors";

const HUBSPOT_TOKEN: &str = "ah_broker_ref:hubspot:hubspot-oauth";
const SALESFORCE_TOKEN: &str = "ah_broker_ref:salesforce:sf-oauth";
const GOOGLE_TOKEN: &str = "ah_broker_ref:google-analytics:google-analytics-oauth";
/// WordPress.com has no session credential: only the executor gives the
/// connector one (operator option 2).
const WORDPRESS_TOKEN: &str = "ah_broker_ref:wordpress-com:wordpress-com-write-oauth";
const WEBFLOW_TOKEN: &str = "ah_broker_ref:webflow:webflow-site-token";
const X_TOKEN: &str = "ah_broker_ref:x:x-oauth";
const LINKEDIN_TOKEN: &str = "ah_broker_ref:linkedin:linkedin-oauth";

/// [`Session::start`] in this suite.
async fn start_session(
    name: &str,
    args: &[&str],
    fixtures: FixtureSet,
    env: &[(&str, &str)],
) -> Session {
    Session::start(SUITE, name, args, fixtures, env).await
}

/// WordPress.com serves a read only as the approved call of a process the
/// executor started, once per process (operator option 2). Each call here
/// therefore runs in a process of its own, started with
/// `AH_CONNECTOR_APPROVED_CALL` and the executor's WordPress.com token as the
/// executor starts it, and carries that key; the whole answer and what the
/// process sent.
async fn approved_wordpress_call(
    name: &str,
    arguments: Value,
    env: &[(&str, &str)],
) -> (Value, Vec<ah_mcp_connector::test_support::RecordedRequest>) {
    let key = "prop_01JE0000000000000000WP0001";
    let mut env = env.to_vec();
    env.push((ah_mcp_connector::APPROVED_CALL_ENV, key));
    let mut s = start_session(
        name,
        &["cms-social", "--mode", "write-gated"],
        marketing_fixtures("cms-social-reads.json"),
        &env,
    )
    .await;
    let answer = s.call_keyed("wordpress.posts.list", arguments, key).await;
    (answer, s.finish().await)
}

/// The four handlers and their packaged Extensions.
const CONNECTORS: [(&str, &str); 4] = [
    ("hubspot", "hubspot-crm"),
    ("salesforce", "salesforce-crm"),
    ("google-analytics", "google-analytics-search-console"),
    ("cms-social", "cms-social-publisher"),
];

/// Each connector lists exactly its packaged Extension's read tier in
/// `read-only` mode and its read and write tiers in `write-gated` mode (in the
/// manifest's order), never a forbidden tool; in `read-only` mode a write
/// tool is an unknown tool (-32602), in `write-gated` mode a tool error that
/// is not executed; nothing touches the network.
#[tokio::test]
async fn each_marketing_connector_lists_exactly_its_manifest_tiers_in_each_mode() {
    for (handler, extension) in CONNECTORS {
        let (read, write, forbidden) = manifest_tiers(extension);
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
            for tool in &write {
                let answer = session.call(tool, json!({})).await;
                if mode == "read-only" {
                    assert_eq!(
                        answer["error"]["code"], -32602,
                        "{handler}: {tool}: {answer}"
                    );
                } else {
                    assert_eq!(
                        answer["result"]["isError"], true,
                        "{handler}: {tool}: {answer}"
                    );
                    assert_eq!(
                        answer["result"]["structuredContent"]["details"]["executed"], false,
                        "{handler}: {tool}: {answer}"
                    );
                }
            }
            let requests = session.finish().await;
            assert!(requests.is_empty(), "{handler}: {requests:?}");
        }
        if extension == "google-analytics-search-console" {
            assert!(
                write.is_empty() && forbidden == ["*"],
                "the analytics connector is read-only"
            );
        }
    }
}

/// The staging-draft tools (a draft created on HubSpot, WordPress.com or
/// Webflow) wait on operator decision P, which settles whether such a draft
/// is read-only, write-gated or a tier of its own. Until then no manifest
/// tier names them, no mode lists them, and a call with valid arguments is
/// an unknown tool (-32602) that sends nothing, even with the credential
/// present.
#[tokio::test]
async fn staging_draft_tools_are_in_no_tier_and_never_run() {
    /// One staging-draft call: the handler, its Extension, the tools, the
    /// credential present and valid arguments.
    struct Draft {
        handler: &'static str,
        extension: &'static str,
        tools: &'static [&'static str],
        credential: (&'static str, &'static str),
        arguments: Value,
    }
    let drafts = [
        Draft {
            handler: "hubspot",
            extension: "hubspot-crm",
            tools: ah_mcp_connector::connectors::hubspot::STAGING_DRAFT_TOOLS,
            credential: ("HUBSPOT_ACCESS_TOKEN", HUBSPOT_TOKEN),
            arguments: json!({"name": "Q4 launch", "subject": "Meet the new release"}),
        },
        Draft {
            handler: "cms-social",
            extension: "cms-social-publisher",
            tools: &["wordpress.posts.create_draft"],
            credential: ("WORDPRESS_COM_ACCESS_TOKEN", WORDPRESS_TOKEN),
            arguments: json!({"site": "example.wordpress.com", "title": "Q4 launch", "content": "<p>Hello</p>"}),
        },
        Draft {
            handler: "cms-social",
            extension: "cms-social-publisher",
            tools: &["webflow.items.create_draft"],
            credential: ("WEBFLOW_API_TOKEN", WEBFLOW_TOKEN),
            arguments: json!({"collection_id": "c1", "field_data": {"name": "Q4", "slug": "q4"}}),
        },
    ];
    let cms_drafts = ah_mcp_connector::connectors::cms_social::STAGING_DRAFT_TOOLS;
    assert_eq!(
        cms_drafts,
        ["wordpress.posts.create_draft", "webflow.items.create_draft"]
    );
    for Draft {
        handler,
        extension,
        tools,
        credential,
        arguments,
    } in drafts
    {
        let (read, write, forbidden) = manifest_tiers(extension);
        for mode in ["read-only", "write-gated"] {
            let mut session = start_session(
                &format!("drafts-{handler}-{mode}-{}", tools[0]),
                &[handler, "--mode", mode],
                FixtureSet::default(),
                &[credential],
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
                let answer = session.call(&tool, arguments.clone()).await;
                assert_eq!(answer["error"]["code"], -32602, "{tool}: {answer}");
            }
            let requests = session.finish().await;
            assert!(requests.is_empty(), "{handler}: {requests:?}");
        }
    }
}

#[tokio::test]
async fn hubspot_reads_replay_the_documented_endpoints_and_summarise_the_pipeline() {
    let mut s = start_session(
        "hubspot",
        &["hubspot", "--mode", "write-gated"],
        marketing_fixtures("hubspot-reads.json"),
        &[("HUBSPOT_ACCESS_TOKEN", HUBSPOT_TOKEN)],
    )
    .await;

    let contacts = s.read("hubspot.contacts.list", json!({"limit": 2})).await;
    assert_eq!(contacts["kind"], "contact");
    assert_eq!(
        contacts["records"][0],
        json!({"source": "hubspot", "kind": "contact", "source_id": "512", "email": "bcooper@biglytics.net",
               "firstname": "Bryan", "lastname": "Cooper", "phone": "(877) 929-0687", "company": "Biglytics",
               "lifecycle_stage": "customer", "created_at": "2026-03-02T15:20:01.123Z", "updated_at": "2026-10-30T09:12:44.512Z"})
    );
    // An empty or null property is null, never "".
    assert_eq!(contacts["records"][1]["lastname"], Value::Null);
    assert_eq!(contacts["records"][1]["phone"], Value::Null);
    assert_eq!(
        contacts["page"],
        json!({"has_more": true, "next_after": "514"})
    );

    let companies = s.read("hubspot.companies.list", json!({"after": "514"})).await;
    assert_eq!(companies["records"][0]["annual_revenue"], "12500000.50");
    assert_eq!(companies["records"][0]["employees"], "250");
    assert_eq!(
        companies["page"],
        json!({"has_more": false, "next_after": null})
    );

    let deals = s.read("hubspot.deals.list", json!({})).await;
    let deal = &deals["records"][0];
    assert_eq!(
        (
            &deal["amount"],
            &deal["currency"],
            &deal["stage_id"],
            &deal["close_date"],
            &deal["created_on"]
        ),
        (
            &json!("48000.00"),
            &json!("USD"),
            &json!("contractsent"),
            &json!("2026-12-15"),
            &json!("2026-09-01")
        )
    );

    let pipelines = s.read("hubspot.pipelines.list", json!({})).await;
    let stages: Vec<&str> = pipelines["records"][0]["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stage| stage["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        stages,
        ["qualifiedtobuy", "contractsent", "closedwon", "closedlost"],
        "display order"
    );
    assert_eq!(pipelines["records"][0]["stages"][2]["closed"], true);

    let search = s
        .read(
            "hubspot.deals.search",
            json!({"pipeline_id": "default", "stage_id": "contractsent", "limit": 10}),
        )
        .await;
    assert_eq!(search["count"], 1);
    assert_eq!(search["page"]["total"], 1);

    let summary = s
        .read(
            "hubspot.pipelines.summary",
            json!({"pipeline_id": "default"}),
        )
        .await;
    let record = &summary["record"];
    assert_eq!(record["deals"], 4);
    assert_eq!(record["truncated"], false);
    let per_stage: Vec<(&str, u64, Value)> = record["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stage| {
            (
                stage["stage_id"].as_str().unwrap(),
                stage["count"].as_u64().unwrap(),
                stage["reached"].clone(),
            )
        })
        .collect();
    assert_eq!(
        per_stage,
        [
            ("qualifiedtobuy", 1, json!(3)),
            ("contractsent", 1, json!(2)),
            ("closedwon", 1, json!(1)),
            ("closedlost", 1, Value::Null),
        ]
    );
    assert_eq!(record["stages"][1]["conversion_from_previous"], "0.6667");
    assert_eq!(record["stages"][2]["average_cycle_days"], "61.0");
    assert_eq!(record["stages"][1]["amount"], json!({"USD": "48000.00"}));
    // A deal without an amount counts but adds nothing.
    assert_eq!(record["stages"][0]["amount"], json!({}));

    let emails = s.read("hubspot.marketing_emails.list", json!({})).await;
    let email = &emails["records"][0];
    assert_eq!(
        (
            &email["sent"],
            &email["opens"],
            &email["clicks"],
            &email["open_ratio"],
            &email["click_ratio"]
        ),
        (
            &json!(1200),
            &json!(472),
            &json!(96),
            &json!("40"),
            &json!("8.13")
        )
    );

    // A provider error is a tool error with HubSpot's status and body.
    let limited = s.call("hubspot.contacts.list", json!({"after": "999"})).await;
    assert_eq!(limited["result"]["isError"], true, "{limited}");
    assert_eq!(
        limited["result"]["structuredContent"]["details"]["status"], 429,
        "{limited}"
    );

    // Malformed arguments are -32602 and send nothing.
    for (tool, arguments) in [
        ("hubspot.contacts.list", json!({"limit": 101})),
        ("hubspot.contacts.list", json!({"after": "a&b"})),
        ("hubspot.deals.search", json!({})),
        ("hubspot.deals.search", json!({"pipeline_id": "x/../y"})),
        (
            "hubspot.pipelines.summary",
            json!({"pipeline_id": "default", "extra": 1}),
        ),
    ] {
        let answer = s.call(tool, arguments).await;
        assert_eq!(answer["error"]["code"], -32602, "{tool}: {answer}");
    }

    let requests = s.finish().await;
    let targets = assert_reads_or_searches(&requests, "api.hubapi.com", HUBSPOT_TOKEN);
    assert_eq!(
        targets,
        [
            "GET /crm/v3/objects/contacts?limit=2&properties=email%2Cfirstname%2Clastname%2Cphone%2Ccompany%2Clifecyclestage",
            "GET /crm/v3/objects/companies?limit=100&properties=name%2Cdomain%2Cindustry%2Clifecyclestage%2Cnumberofemployees%2Cannualrevenue&after=514",
            "GET /crm/v3/objects/deals?limit=100&properties=dealname%2Camount%2Cdeal_currency_code%2Cdealstage%2Cpipeline%2Cclosedate%2Ccreatedate%2Chs_lastmodifieddate%2Chubspot_owner_id",
            "GET /crm/v3/pipelines/deals",
            "POST /crm/v3/objects/deals/search",
            "GET /crm/v3/pipelines/deals/default",
            "POST /crm/v3/objects/deals/search",
            "GET /marketing/v3/emails?limit=100&includeStats=true",
            "GET /crm/v3/objects/contacts?limit=100&properties=email%2Cfirstname%2Clastname%2Cphone%2Ccompany%2Clifecyclestage&after=999",
        ]
    );
}

/// Like [`assert_reads`], but a `POST` (a search or report query, which
/// reads) is allowed and must carry a JSON body; returns `METHOD target`.
fn assert_reads_or_searches(
    requests: &[ah_mcp_connector::test_support::RecordedRequest],
    host: &str,
    token: &str,
) -> Vec<String> {
    for request in requests {
        assert_eq!(
            request.tunnel.as_deref(),
            Some(format!("{host}:443").as_str()),
            "{request:?}"
        );
        assert_eq!(request.header("host"), Some(host), "{request:?}");
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {token}").as_str()),
            "{request:?}"
        );
        match request.method.as_str() {
            "GET" => assert!(request.body.is_empty(), "{request:?}"),
            "POST" => {
                assert_eq!(request.header("content-type"), Some("application/json"));
                serde_json::from_slice::<Value>(&request.body).expect("a JSON body");
            }
            other => panic!("a read sent {other}: {request:?}"),
        }
    }
    requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

#[tokio::test]
async fn ga4_and_search_console_reads_reach_each_api_and_detect_ctr_regressions() {
    let mut s = start_session(
        "google_analytics",
        &["google-analytics", "--mode", "read-only"],
        marketing_fixtures("google-analytics-reads.json"),
        &[("GOOGLE_ANALYTICS_ACCESS_TOKEN", GOOGLE_TOKEN)],
    )
    .await;

    let report = s
        .read(
            "ga4.reports.run",
            json!({"property_id": "312345678", "start_date": "2026-10-01", "end_date": "2026-10-31",
                   "dimensions": ["sessionDefaultChannelGroup"], "metrics": ["sessions", "keyEvents"],
                   "order_by_metric": "sessions", "limit": 2}),
        )
        .await;
    let record = &report["record"];
    assert_eq!(record["source_id"], "properties/312345678");
    assert_eq!(
        record["rows"][1],
        json!({"dimensions": {"sessionDefaultChannelGroup": "Direct"}, "metrics": {"sessions": "9120", "keyEvents": "233.5"}})
    );
    assert_eq!(
        record["columns"][1],
        json!({"name": "sessions", "type": "metric", "metric_type": "TYPE_INTEGER"})
    );
    assert_eq!(
        report["page"],
        json!({"has_more": true, "next_offset": 2, "limit": 2})
    );

    let landing = s
        .read(
            "ga4.reports.landing_pages",
            json!({"property_id": "312345678", "start_date": "2026-10-01", "end_date": "2026-10-31"}),
        )
        .await;
    assert_eq!(
        landing["record"]["rows"][0]["metrics"]["bounceRate"],
        "0.4123"
    );
    assert_eq!(landing["page"]["has_more"], false);

    let sites = s.read("gsc.sites.list", json!({})).await;
    assert_eq!(sites["records"][1]["source_id"], "https://www.example.com/");

    let queries = s
        .read(
            "gsc.search_analytics.query",
            json!({"site_url": "sc-domain:example.com", "start_date": "2026-10-01", "end_date": "2026-10-31",
                   "dimensions": ["query", "device"], "limit": 2}),
        )
        .await;
    assert_eq!(
        queries["records"][0],
        json!({"keys": {"query": "agent harbor pricing", "device": "DESKTOP"}, "clicks": 120, "impressions": 2400, "ctr": 0.05, "position": 2.4})
    );
    assert_eq!(
        queries["page"],
        json!({"has_more": true, "next_start_row": 2})
    );

    let inspection = s
        .read(
            "gsc.url_inspection.inspect",
            json!({"site_url": "https://www.example.com/", "url": "https://www.example.com/pricing"}),
        )
        .await;
    assert_eq!(
        inspection["record"]["coverage_state"],
        "Crawled - currently not indexed"
    );
    assert_eq!(
        inspection["record"]["last_crawl_time"],
        "2026-11-12T04:11:09Z"
    );

    // CTR regressions by page, last week against the week before: only the
    // pricing page fell by 30 % or more with 100+ impressions in both weeks.
    let anomalies = s
        .read(
            "gsc.ctr_anomalies.detect",
            json!({"site_url": "https://www.example.com/", "dimension": "page",
                   "baseline_start": "2026-10-25", "baseline_end": "2026-10-31",
                   "current_start": "2026-11-01", "current_end": "2026-11-07"}),
        )
        .await;
    assert_eq!(anomalies["count"], 1, "{anomalies}");
    let pricing = &anomalies["records"][0];
    assert_eq!(pricing["source_id"], "https://www.example.com/pricing");
    assert_eq!(pricing["relative_drop"], json!(0.6));
    assert_eq!(pricing["position_change"], json!(1.5));
    assert_eq!(anomalies["comparison"]["min_impressions"], 100);

    for (tool, arguments) in [
        (
            "ga4.reports.run",
            json!({"property_id": "abc", "start_date": "2026-10-01", "end_date": "2026-10-31", "metrics": ["sessions"]}),
        ),
        (
            "ga4.reports.run",
            json!({"property_id": "1", "start_date": "2026-10-31", "end_date": "2026-10-01", "metrics": ["sessions"]}),
        ),
        (
            "ga4.reports.run",
            json!({"property_id": "1", "start_date": "2026-10-01", "end_date": "2026-10-31", "metrics": ["sessions,users"]}),
        ),
        (
            "ga4.reports.run",
            json!({"property_id": "1", "start_date": "2026-10-01", "end_date": "2026-10-31", "metrics": ["sessions"], "limit": 10001}),
        ),
        (
            "ga4.reports.run",
            json!({"property_id": "1", "start_date": "2026-10-01", "end_date": "2026-10-31", "metrics": ["sessions"], "order_by_metric": "users"}),
        ),
        (
            "gsc.search_analytics.query",
            json!({"site_url": "example.com", "start_date": "2026-10-01", "end_date": "2026-10-31"}),
        ),
        (
            "gsc.search_analytics.query",
            json!({"site_url": "sc-domain:example.com", "start_date": "2026-10-01", "end_date": "2026-10-31", "dimensions": ["keyword"]}),
        ),
        (
            "gsc.search_analytics.query",
            json!({"site_url": "sc-domain:example.com", "start_date": "2026-10-01", "end_date": "2026-10-31", "limit": 25001}),
        ),
        (
            "gsc.url_inspection.inspect",
            json!({"site_url": "sc-domain:example.com", "url": "ftp://example.com/"}),
        ),
        (
            "gsc.ctr_anomalies.detect",
            json!({"site_url": "sc-domain:example.com", "baseline_start": "2026-10-25", "baseline_end": "2026-10-31",
                                             "current_start": "2026-11-01", "current_end": "2026-11-07", "min_relative_drop": 1.5}),
        ),
    ] {
        let answer = s.call(tool, arguments).await;
        assert_eq!(answer["error"]["code"], -32602, "{tool}: {answer}");
    }

    let requests = s.finish().await;
    let (ga4, gsc): (Vec<_>, Vec<_>) = requests
        .into_iter()
        .partition(|request| request.tunnel.as_deref() == Some("analyticsdata.googleapis.com:443"));
    assert_eq!(
        assert_reads_or_searches(&ga4, "analyticsdata.googleapis.com", GOOGLE_TOKEN),
        [
            "POST /v1beta/properties/312345678:runReport",
            "POST /v1beta/properties/312345678:runReport"
        ]
    );
    assert_eq!(
        assert_reads_or_searches(&gsc, "searchconsole.googleapis.com", GOOGLE_TOKEN),
        [
            "GET /webmasters/v3/sites",
            "POST /webmasters/v3/sites/sc-domain%3Aexample.com/searchAnalytics/query",
            "POST /v1/urlInspection/index:inspect",
            "POST /webmasters/v3/sites/https%3A%2F%2Fwww.example.com%2F/searchAnalytics/query",
            "POST /webmasters/v3/sites/https%3A%2F%2Fwww.example.com%2F/searchAnalytics/query",
        ]
    );
}

/// Webflow, X and LinkedIn reads run in the session's own process, each with
/// its own session token, and the previews send nothing; WordPress.com's read
/// (the scheduled queue here) runs only as an approved call, with the
/// executor's token, and a session-side call of it is not executed (operator
/// option 2).
#[tokio::test]
async fn cms_and_social_reads_reach_each_provider_with_its_own_token_and_previews_stay_local() {
    let mut s = start_session(
        "cms_social",
        &["cms-social", "--mode", "write-gated"],
        marketing_fixtures("cms-social-reads.json"),
        &[
            ("WEBFLOW_API_TOKEN", WEBFLOW_TOKEN),
            ("X_ACCESS_TOKEN", X_TOKEN),
            ("LINKEDIN_ACCESS_TOKEN", LINKEDIN_TOKEN),
        ],
    )
    .await;

    let held = s
        .call(
            "wordpress.posts.list",
            json!({"site": "example.wordpress.com", "status": "future", "per_page": 2}),
        )
        .await;
    assert_eq!(held["result"]["isError"], true, "{held}");
    assert_eq!(
        held["result"]["structuredContent"]["details"]["executed"], false,
        "{held}"
    );

    let (answer, wordpress_requests) = approved_wordpress_call(
        "cms_social_wordpress_queue",
        json!({"site": "example.wordpress.com", "status": "future", "per_page": 2}),
        &[("WORDPRESS_COM_ACCESS_TOKEN", WORDPRESS_TOKEN)],
    )
    .await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let queue = &answer["result"]["structuredContent"];
    assert_eq!(
        queue["records"][0],
        json!({"source": "wordpress_com", "kind": "post", "source_id": 4127, "site": "example.wordpress.com", "status": "future",
               "title": "Q4 launch recap", "slug": "q4-launch-recap", "link": "https://example.wordpress.com/?p=4127",
               "published_at": "2026-11-20T14:00:00Z", "modified_at": "2026-11-14T10:02:11Z"})
    );
    assert_eq!(queue["page"], json!({"has_more": true, "next_page": 2}));

    let items = s
        .read(
            "webflow.items.list",
            json!({"collection_id": "6501f2b8a8d6c1e5d0a1b2c3"}),
        )
        .await;
    assert_eq!(items["records"][1]["draft"], true);
    assert_eq!(items["records"][1]["last_published_at"], Value::Null);
    assert_eq!(items["page"]["has_more"], false);

    let posts = s
        .read(
            "x.posts.list",
            json!({"user_id": "2244994945", "max_results": 5}),
        )
        .await;
    let post = &posts["records"][0];
    assert_eq!(
        (&post["impressions"], &post["likes"], &post["reposts"]),
        (&json!(8400), &json!(120), &json!(14))
    );
    assert_eq!(
        posts["page"]["next_token"],
        "7140dibdnow9c7btw4b0bv5k7q5j6xkk"
    );

    let linkedin = s
        .read(
            "linkedin.posts.list",
            json!({"author": "urn:li:organization:5515715"}),
        )
        .await;
    assert_eq!(
        linkedin["records"][0]["published_at"],
        "2026-11-12T16:01:00Z"
    );
    assert_eq!(
        linkedin["records"][0]["source_id"],
        "urn:li:share:7262531140395847680"
    );
    assert_eq!(linkedin["page"]["has_more"], false);

    let preview = s
        .read(
            "cms.preview.render",
            json!({"channel": "x", "body": "Agent Harbor 0.7 is out."}),
        )
        .await;
    assert_eq!(preview["record"]["within_limit"], true);
    let html = s
        .read(
            "cms.preview.render",
            json!({"channel": "wordpress", "title": "Hi <b>", "body": "One\n\nTwo"}),
        )
        .await;
    assert_eq!(
        html["record"]["html"],
        "<h1>Hi &lt;b&gt;</h1>\n<p>One</p>\n<p>Two</p>\n"
    );

    for (index, arguments) in [
        json!({"site": "../other"}),
        json!({"site": "Example.wordpress.com"}),
        json!({"site": "example.wordpress.com", "status": "trash"}),
    ]
    .into_iter()
    .enumerate()
    {
        let (answer, sent) = approved_wordpress_call(
            &format!("cms_social_wordpress_bad_{index}"),
            arguments,
            &[("WORDPRESS_COM_ACCESS_TOKEN", WORDPRESS_TOKEN)],
        )
        .await;
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
        assert!(sent.is_empty(), "{sent:?}");
    }
    for (tool, arguments) in [
        ("webflow.items.list", json!({"collection_id": "a/b"})),
        ("x.posts.list", json!({"user_id": "jack"})),
        (
            "linkedin.posts.list",
            json!({"author": "urn:li:sponsoredAccount:1"}),
        ),
        (
            "cms.preview.render",
            json!({"channel": "bluesky", "body": "x"}),
        ),
    ] {
        let answer = s.call(tool, arguments).await;
        assert_eq!(answer["error"]["code"], -32602, "{tool}: {answer}");
    }

    let requests = s.finish().await;
    let by_host = |host: &str| -> Vec<ah_mcp_connector::test_support::RecordedRequest> {
        requests
            .iter()
            .filter(|request| request.tunnel.as_deref() == Some(format!("{host}:443").as_str()))
            .cloned()
            .collect()
    };
    assert_eq!(
        requests.len(),
        3,
        "the previews and the session's WordPress.com call sent nothing: {requests:#?}"
    );
    assert!(by_host("public-api.wordpress.com").is_empty());
    assert_eq!(
        assert_reads(
            &wordpress_requests,
            "public-api.wordpress.com",
            WORDPRESS_TOKEN
        ),
        ["/wp/v2/sites/example.wordpress.com/posts?per_page=2&page=1&status=future"]
    );
    assert_eq!(
        assert_reads(
            &by_host("api.webflow.com"),
            "api.webflow.com",
            WEBFLOW_TOKEN
        ),
        ["/v2/collections/6501f2b8a8d6c1e5d0a1b2c3/items?limit=100&offset=0"]
    );
    assert_eq!(
        assert_reads(&by_host("api.x.com"), "api.x.com", X_TOKEN),
        ["/2/users/2244994945/tweets?max_results=5&tweet.fields=created_at%2Cpublic_metrics"]
    );
    let linkedin = by_host("api.linkedin.com");
    assert_eq!(
        assert_reads(&linkedin, "api.linkedin.com", LINKEDIN_TOKEN),
        ["/rest/posts?q=author&author=urn%3Ali%3Aorganization%3A5515715&count=10&start=0"]
    );
    assert_eq!(linkedin[0].header("linkedin-version"), Some("202610"));
    assert_eq!(
        linkedin[0].header("x-restli-protocol-version"),
        Some("2.0.0")
    );
}

/// The Salesforce connector has no API base until the per-tenant host
/// template is approved: it still lists its tools and refuses malformed
/// queries with -32602, but every valid read is a tool error saying nothing
/// was sent, and no tunnel is ever opened, with the credential present.
#[tokio::test]
async fn the_salesforce_connector_checks_queries_but_sends_nothing_without_a_tenant_host() {
    let mut s = start_session(
        "salesforce",
        &["salesforce", "--mode", "write-gated"],
        FixtureSet::default(),
        &[("SALESFORCE_ACCESS_TOKEN", SALESFORCE_TOKEN)],
    )
    .await;
    for (tool, arguments) in [
        (
            "salesforce.soql.query",
            json!({"object": "Opportunity", "fields": ["Name", "Amount"]}),
        ),
        (
            "salesforce.pipeline.hygiene",
            json!({"as_of": "2026-11-15"}),
        ),
    ] {
        let answer = s.call(tool, arguments).await;
        assert_eq!(answer["result"]["isError"], true, "{tool}: {answer}");
        assert_eq!(
            answer["result"]["structuredContent"]["details"]["sent"], false,
            "{tool}: {answer}"
        );
        let message = answer["result"]["content"][0]["text"].as_str().unwrap();
        assert!(message.contains("My Domain host"), "{message}");
    }
    for arguments in [
        json!({"object": "User", "fields": ["Name"]}),
        json!({"object": "Account", "fields": ["Name"], "limit": 5000}),
        json!({"object": "Account", "fields": ["Name"], "soql": "SELECT Id FROM Account"}),
    ] {
        let answer = s.call("salesforce.soql.query", arguments).await;
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
    }
    let connects = s.proxy.connects();
    assert!(s.finish().await.is_empty());
    assert!(connects.is_empty(), "no tunnel was opened: {connects:?}");
}

/// Without its credential a connector still lists its tools, a call is a
/// tool error naming the missing variable and nothing is sent; with only the
/// X token, the X tools work and the other providers' do not. WordPress.com's
/// read is not served in `read-only` mode at all (it is write-gated, operator
/// option 2), and an approved call of it without the executor's token names
/// the variable and sends nothing.
#[tokio::test]
async fn a_missing_marketing_credential_is_a_tool_error_and_sends_nothing() {
    let mut s = start_session(
        "no_credential",
        &["hubspot", "--mode", "read-only"],
        marketing_fixtures("hubspot-reads.json"),
        &[],
    )
    .await;
    assert!(!s.list().await.is_empty());
    let answer = s.call("hubspot.deals.list", json!({})).await;
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    assert!(
        answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("HUBSPOT_ACCESS_TOKEN is not set")
    );
    let connects = s.proxy.connects();
    assert!(s.finish().await.is_empty());
    assert!(connects.is_empty(), "no tunnel was opened: {connects:?}");

    let mut s = start_session(
        "x_only",
        &["cms-social", "--mode", "read-only"],
        marketing_fixtures("cms-social-reads.json"),
        &[("X_ACCESS_TOKEN", X_TOKEN)],
    )
    .await;
    let wordpress = s
        .call(
            "wordpress.posts.list",
            json!({"site": "example.wordpress.com"}),
        )
        .await;
    assert_eq!(wordpress["error"]["code"], -32602, "{wordpress}");
    let webflow = s
        .call(
            "webflow.items.list",
            json!({"collection_id": "6501f2b8a8d6c1e5d0a1b2c3"}),
        )
        .await;
    assert!(
        webflow["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("WEBFLOW_API_TOKEN is not set"),
        "{webflow}"
    );
    s.read(
        "x.posts.list",
        json!({"user_id": "2244994945", "max_results": 5}),
    )
    .await;
    let requests = s.finish().await;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].tunnel.as_deref(), Some("api.x.com:443"));

    let (wordpress, sent) = approved_wordpress_call(
        "no_wordpress_credential",
        json!({"site": "example.wordpress.com"}),
        &[],
    )
    .await;
    assert!(
        wordpress["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("WORDPRESS_COM_ACCESS_TOKEN is not set"),
        "{wordpress}"
    );
    assert!(sent.is_empty(), "{sent:?}");
}
