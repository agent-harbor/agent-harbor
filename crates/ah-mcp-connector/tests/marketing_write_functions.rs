// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The marketing and CRM connectors' write functions (milestone M5): deal
//! stage transitions, notes, tasks and sequence enrolment (HubSpot);
//! opportunity stage updates and call-prep notes, and the bounded SOQL reads
//! (Salesforce, which no production build can reach yet); live publication
//! (WordPress.com, Webflow, X, LinkedIn). Staging drafts on a provider have no
//! function: their tier is open operator decision P. They are
//! transport-independent functions taking the proposal id as the idempotency
//! key. Each handler runs one only for a call the server marked as an
//! approved execution (`ToolCall::approved_execution`, set only in the process
//! the approved-call executor started, for its one call:
//! `ah_mcp_connector::approved`), passing that key; the last test drives the
//! handlers that way.
//!
//! What is a stand-in, and why: **the SaaS APIs are the framework's
//! fixture-replay server** (`ReplayServer`), reached through the test-only
//! API base override. A test cannot publish a real post or move a real deal;
//! what must be shown is the exact request each function sends (method,
//! path, body, credential), that the result carries the idempotency key, and
//! that a refusal sends nothing, which only a recorder at the receiving end
//! can show. The answers are hand-authored from the providers' public API
//! references (`tests/fixtures/marketing/*.json`, each citing its page), not
//! captured traffic. The functions, the HTTP client and the sockets are real.
//! The Salesforce reads are here rather than in the binary suite because the
//! production binary has no Salesforce API base (the per-tenant host template
//! is pending approval).

mod common;

use ah_mcp_connector::connectors::{BearerCredential, JsonApi, cms_social, hubspot, salesforce};
use ah_mcp_connector::test_support::{FixtureSet, RecordedRequest, ReplayServer};
use ah_mcp_connector::{
    AccessMode, ApiBase, ConnectorHandler, HttpClientConfig, SaasHttpClient, ToolCall, ToolError,
    ToolOutput,
};
use common::{TestLog, marketing_fixtures};
use serde_json::{Map, Value, json};

const SUITE: &str = "marketing_write_functions";
const KEY: &str = "prop_01JE5M00000000000000000001";

fn client(server: &ReplayServer, prefix: &str) -> SaasHttpClient {
    let base = server.base_url().join(prefix).expect("a base URL");
    SaasHttpClient::new(ApiBase::test_override(base), &HttpClientConfig::default())
        .expect("a client")
}

fn api(server: &ReplayServer, prefix: &str, provider: &'static str, var: &'static str) -> JsonApi {
    JsonApi::new(
        provider,
        client(server, prefix),
        BearerCredential::new(var, Some(format!("token-for-{provider}"))),
    )
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().expect("arguments are an object").clone()
}

fn note(
    log: &mut TestLog,
    label: &str,
    result: &Result<ToolOutput, ToolError>,
    server: &ReplayServer,
) {
    log.note(&format!(
        "{label}: {result:#?}\nrequests: {:#?}",
        server.requests()
    ));
}

fn body_json(request: &RecordedRequest) -> Value {
    serde_json::from_slice(&request.body).expect("a JSON body")
}

fn invalid(result: &Result<ToolOutput, ToolError>) -> bool {
    matches!(result, Err(ToolError::InvalidArguments(_)))
}

/// The last request, which must be `method path` with a JSON body and the
/// bearer credential.
fn last(server: &ReplayServer, method: &str, path: &str, token: &str) -> RecordedRequest {
    let request = server.requests().last().cloned().expect("a request was sent");
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        (method, path),
        "{request:#?}"
    );
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {token}").as_str())
    );
    if !request.body.is_empty() {
        assert_eq!(request.header("content-type"), Some("application/json"));
    }
    request
}

fn idempotency(output: &ToolOutput) -> &Value {
    &output.structured["idempotency"]
}

#[tokio::test]
async fn hubspot_writes_send_exactly_the_approved_crm_change() {
    let mut log = TestLog::new(SUITE, "hubspot");
    let server = ReplayServer::start(marketing_fixtures("hubspot-writes.json")).await.unwrap();
    let api = api(&server, "/", "HubSpot", hubspot::CREDENTIAL_ENV);
    let token = "token-for-HubSpot";

    let moved = hubspot::update_deal_stage(
        &api,
        &args(json!({"deal_id": "4451", "stage_id": "closedwon"})),
        KEY,
    )
    .await;
    note(&mut log, "stage", &moved, &server);
    let moved = moved.expect("the stage change is sent");
    assert_eq!(moved.structured["record"]["stage_id"], "closedwon");
    assert_eq!(
        idempotency(&moved),
        &json!({"key": KEY, "provider_deduplicates": false})
    );
    let patch = last(&server, "PATCH", "/crm/v3/objects/deals/4451", token);
    assert_eq!(
        body_json(&patch),
        json!({"properties": {"dealstage": "closedwon"}})
    );

    let noted = hubspot::create_note(
        &api,
        &args(json!({"body": "Call prep: renewal risk is pricing.", "timestamp": "2026-11-15T11:30:00+02:00", "contact_id": "512", "deal_id": "4451"})),
        KEY,
    )
    .await
    .expect("the note is sent");
    assert_eq!(noted.structured["record"]["source_id"], "91230001");
    assert_eq!(
        body_json(&last(&server, "POST", "/crm/v3/objects/notes", token)),
        json!({
            "properties": {"hs_note_body": "Call prep: renewal risk is pricing.", "hs_timestamp": "2026-11-15T09:30:00Z"},
            "associations": [
                {"to": {"id": "512"}, "types": [{"associationCategory": "HUBSPOT_DEFINED", "associationTypeId": 202}]},
                {"to": {"id": "4451"}, "types": [{"associationCategory": "HUBSPOT_DEFINED", "associationTypeId": 214}]},
            ],
        })
    );

    hubspot::create_task(
        &api,
        &args(json!({"subject": "Send revised quote", "due": "2026-11-20T17:00:00Z", "priority": "HIGH", "company_id": "9001"})),
        KEY,
    )
    .await
    .expect("the task is sent");
    assert_eq!(
        body_json(&last(&server, "POST", "/crm/v3/objects/tasks", token)),
        json!({
            "properties": {"hs_task_subject": "Send revised quote", "hs_timestamp": "2026-11-20T17:00:00Z",
                           "hs_task_status": "NOT_STARTED", "hs_task_priority": "HIGH"},
            "associations": [{"to": {"id": "9001"}, "types": [{"associationCategory": "HUBSPOT_DEFINED", "associationTypeId": 192}]}],
        })
    );

    let enrolled = hubspot::enroll_in_sequence(
        &api,
        &args(json!({"sequence_id": "88001", "contact_id": "512", "user_id": "77", "sender_email": "rep@example.com"})),
        KEY,
    )
    .await
    .expect("the enrolment is sent");
    assert_eq!(enrolled.structured["record"]["contact_id"], 512);
    assert_eq!(
        body_json(&last(
            &server,
            "POST",
            "/automation/v4/sequences/enrollments?userId=77",
            token
        )),
        json!({"sequenceId": "88001", "contactId": "512", "senderEmail": "rep@example.com"})
    );

    // A provider refusal is a tool error with HubSpot's status.
    let missing = hubspot::update_deal_stage(
        &api,
        &args(json!({"deal_id": "4452", "stage_id": "closedwon"})),
        KEY,
    )
    .await;
    match &missing {
        Err(ToolError::Failed {
            details: Some(details),
            ..
        }) => assert_eq!(details["status"], 404),
        other => panic!("a 404 is a tool error: {other:?}"),
    }

    // Each of these is refused before anything is sent.
    let sent = server.requests().len();
    for (label, result) in [
        ("bad key", hubspot::update_deal_stage(&api, &args(json!({"deal_id": "4451", "stage_id": "x"})), "bad key").await),
        ("bad id", hubspot::update_deal_stage(&api, &args(json!({"deal_id": "44/51", "stage_id": "x"})), KEY).await),
        ("unknown key", hubspot::update_deal_stage(&api, &args(json!({"deal_id": "4451", "stage_id": "x", "amount": 1})), KEY).await),
        ("no association", hubspot::create_note(&api, &args(json!({"body": "x", "timestamp": "2026-11-15T09:30:00Z"})), KEY).await),
        ("bad instant", hubspot::create_note(&api, &args(json!({"body": "x", "timestamp": "tomorrow", "deal_id": "1"})), KEY).await),
        ("bad priority", hubspot::create_task(&api, &args(json!({"subject": "x", "due": "2026-11-20T17:00:00Z", "priority": "URGENT", "deal_id": "1"})), KEY).await),
        ("blank subject", hubspot::create_task(&api, &args(json!({"subject": "  ", "due": "2026-11-20T17:00:00Z", "deal_id": "1"})), KEY).await),
        ("bad sender", hubspot::enroll_in_sequence(&api, &args(json!({"sequence_id": "1", "contact_id": "2", "user_id": "3", "sender_email": "rep"})), KEY).await),
    ] {
        note(&mut log, label, &result, &server);
        assert!(invalid(&result), "{label}: {result:?}");
    }
    assert_eq!(server.requests().len(), sent, "the refusals sent nothing");
    assert!(
        hubspot::IDEMPOTENT_WRITE_TOOLS
            .iter()
            .all(|tool| hubspot::WRITE_TOOLS.contains(tool))
    );
}

#[tokio::test]
async fn salesforce_queries_are_bounded_and_writes_send_exactly_the_approved_change() {
    let mut log = TestLog::new(SUITE, "salesforce");
    let server = ReplayServer::start(marketing_fixtures("salesforce.json")).await.unwrap();
    let api = api(&server, "/", "Salesforce", salesforce::CREDENTIAL_ENV);
    let token = "token-for-Salesforce";

    // The structured query becomes one escaped SOQL statement, sent as `q`.
    let result = salesforce::soql_query(
        &api,
        &args(json!({"object": "Opportunity", "fields": ["Name", "Amount", "Account.Name"],
                     "where": [{"field": "StageName", "op": "=", "value": "Negotiation/Review"}], "limit": 2})),
    )
    .await;
    note(&mut log, "query", &result, &server);
    let result = result.expect("the query runs");
    assert_eq!(
        result.structured["soql"],
        "SELECT Id, Name, Amount, Account.Name FROM Opportunity WHERE StageName = 'Negotiation/Review' LIMIT 2"
    );
    assert_eq!(
        result.structured["records"][0],
        json!({"source": "salesforce", "kind": "opportunity", "source_id": "0065g00000XyZaBAAV",
               "fields": {"Id": "0065g00000XyZaBAAV", "Name": "Biglytics renewal", "Amount": 48000.0, "Account": {"Name": "Biglytics"}}})
    );
    assert_eq!(result.structured["page"]["truncated"], false);
    let get = last(
        &server,
        "GET",
        "/services/data/v61.0/query?q=SELECT%20Id%2C%20Name%2C%20Amount%2C%20Account.Name%20FROM%20Opportunity%20WHERE%20StageName%20%3D%20%27Negotiation%2FReview%27%20LIMIT%202",
        token,
    );
    assert!(get.body.is_empty());

    // The handler, given a client, serves the hygiene audit.
    let handler = salesforce::SalesforceConnector::new(AccessMode::ReadOnly, Some(api.clone()));
    let audit = handler
        .call_tool(ToolCall::new(
            "salesforce.pipeline.hygiene",
            args(json!({"as_of": "2026-11-15"})),
        ))
        .await
        .expect("the audit runs");
    let findings: Vec<(&str, Vec<&str>)> = audit.structured["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["source_id"].as_str().unwrap(),
                f["reasons"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect(),
            )
        })
        .collect();
    assert_eq!(
        findings,
        [
            ("0065g00000XyZaBAAV", vec!["close_date_passed"]),
            (
                "0065g00000XyZaCAAV",
                vec!["stale_activity", "no_next_step", "no_amount"]
            ),
        ]
    );
    assert_eq!(audit.structured["page"]["opportunities_audited"], 3);

    let staged = salesforce::update_opportunity_stage(
        &api,
        &args(json!({"opportunity_id": "0065g00000XyZaBAAV", "stage": "Closed Won", "next_step": "Kick-off call"})),
        KEY,
    )
    .await
    .expect("the stage update is sent");
    assert_eq!(
        staged.structured["record"]["source_id"],
        "0065g00000XyZaBAAV"
    );
    assert_eq!(idempotency(&staged)["key"], KEY);
    assert_eq!(
        body_json(&last(
            &server,
            "PATCH",
            "/services/data/v61.0/sobjects/Opportunity/0065g00000XyZaBAAV",
            token
        )),
        json!({"StageName": "Closed Won", "NextStep": "Kick-off call"})
    );

    let noted = salesforce::create_note(
        &api,
        &args(json!({"parent_id": "0065g00000XyZaB", "title": "Call prep", "body": "Pricing is the risk."})),
        KEY,
    )
    .await
    .expect("the note is sent");
    assert_eq!(
        noted.structured["record"]["source_id"],
        "0025g00000NoTeAAAV"
    );
    assert_eq!(
        body_json(&last(
            &server,
            "POST",
            "/services/data/v61.0/sobjects/Note",
            token
        )),
        json!({"ParentId": "0065g00000XyZaB", "Title": "Call prep", "Body": "Pricing is the risk."})
    );

    let sent = server.requests().len();
    for (label, result) in [
        (
            "raw soql",
            salesforce::soql_query(
                &api,
                &args(json!({"object": "Account", "fields": ["Name"], "soql": "DELETE"})),
            )
            .await,
        ),
        (
            "over the cap",
            salesforce::soql_query(
                &api,
                &args(json!({"object": "Account", "fields": ["Name"], "limit": 2001})),
            )
            .await,
        ),
        (
            "bad id",
            salesforce::update_opportunity_stage(
                &api,
                &args(json!({"opportunity_id": "006/../001", "stage": "x"})),
                KEY,
            )
            .await,
        ),
        (
            "short id",
            salesforce::update_opportunity_stage(
                &api,
                &args(json!({"opportunity_id": "0065g", "stage": "x"})),
                KEY,
            )
            .await,
        ),
        (
            "long title",
            salesforce::create_note(
                &api,
                &args(
                    json!({"parent_id": "0065g00000XyZaB", "title": "x".repeat(81), "body": "b"}),
                ),
                KEY,
            )
            .await,
        ),
        (
            "bad key",
            salesforce::create_note(
                &api,
                &args(json!({"parent_id": "0065g00000XyZaB", "title": "t", "body": "b"})),
                "",
            )
            .await,
        ),
    ] {
        note(&mut log, label, &result, &server);
        assert!(invalid(&result), "{label}: {result:?}");
    }
    assert_eq!(server.requests().len(), sent, "the refusals sent nothing");
}

#[tokio::test]
async fn cms_and_social_publications_send_exactly_the_approved_content() {
    let mut log = TestLog::new(SUITE, "cms_social");
    let server = ReplayServer::start(marketing_fixtures("cms-social-writes.json")).await.unwrap();
    let wordpress = api(
        &server,
        "/wp/v2/sites",
        "WordPress.com",
        cms_social::WORDPRESS_COM_CREDENTIAL_ENV,
    );
    let webflow = api(
        &server,
        "/v2",
        "Webflow",
        cms_social::WEBFLOW_CREDENTIAL_ENV,
    );
    let x = api(&server, "/2", "X", cms_social::X_CREDENTIAL_ENV);
    let linkedin = api(
        &server,
        "/rest",
        "LinkedIn",
        cms_social::LINKEDIN_CREDENTIAL_ENV,
    );
    let site = "/wp/v2/sites/example.wordpress.com";

    // Publishing an existing draft (one a person saved on the site) by id.
    let published = cms_social::wordpress_publish(
        &wordpress,
        &args(json!({"site": "example.wordpress.com", "post_id": 4140})),
        KEY,
    )
    .await
    .expect("the publication is sent");
    assert_eq!(published.structured["record"]["status"], "publish");
    assert_eq!(
        body_json(&last(
            &server,
            "POST",
            &format!("{site}/posts/4140"),
            "token-for-WordPress.com"
        )),
        json!({"status": "publish"})
    );

    // A new post scheduled for a time: status future with its GMT date.
    let scheduled = cms_social::wordpress_publish(
        &wordpress,
        &args(json!({"site": "example.wordpress.com", "title": "Q4 launch recap", "content": "<p>What shipped.</p>",
                     "excerpt": "What shipped.", "slug": "q4-launch-recap", "publish_at": "2026-11-20T09:00:00-05:00"})),
        KEY,
    )
    .await
    .expect("the scheduled post is sent");
    assert_eq!(
        scheduled.structured["record"]["published_at"],
        "2026-11-20T14:00:00Z"
    );

    let live = cms_social::webflow_publish(
        &webflow,
        &args(json!({"collection_id": "6501f2b8a8d6c1e5d0a1b2c3", "item_ids": ["6501f3c0b9e7d2f6e1b2c3d6"]})),
        KEY,
    )
    .await
    .expect("the item publication is sent");
    assert_eq!(
        live.structured["record"]["published_item_ids"],
        json!(["6501f3c0b9e7d2f6e1b2c3d6"])
    );
    assert_eq!(
        body_json(&last(
            &server,
            "POST",
            "/v2/collections/6501f2b8a8d6c1e5d0a1b2c3/items/publish",
            "token-for-Webflow"
        )),
        json!({"itemIds": ["6501f3c0b9e7d2f6e1b2c3d6"]})
    );

    let tweet =
        cms_social::x_create_post(&x, &args(json!({"text": "Agent Harbor 0.7 is out."})), KEY)
            .await
            .expect("the post is sent");
    assert_eq!(
        tweet.structured["record"]["source_id"],
        "1857000000000000001"
    );
    assert_eq!(
        body_json(&last(&server, "POST", "/2/tweets", "token-for-X")),
        json!({"text": "Agent Harbor 0.7 is out."})
    );

    let shared = cms_social::linkedin_create_post(
        &linkedin,
        &args(json!({"author": "urn:li:organization:5515715", "commentary": "We are hiring."})),
        KEY,
    )
    .await
    .expect("the LinkedIn post is sent");
    assert_eq!(idempotency(&shared)["key"], KEY);
    let post = last(&server, "POST", "/rest/posts", "token-for-LinkedIn");
    assert_eq!(
        body_json(&post),
        json!({"author": "urn:li:organization:5515715", "commentary": "We are hiring.", "visibility": "PUBLIC",
               "distribution": {"feedDistribution": "MAIN_FEED", "targetEntities": [], "thirdPartyDistributionChannels": []},
               "lifecycleState": "PUBLISHED", "isReshareDisabledByAuthor": false})
    );

    let sent = server.requests().len();
    for (label, result) in [
        ("both draft id and content", cms_social::wordpress_publish(&wordpress, &args(json!({"site": "example.wordpress.com", "post_id": 1, "title": "x"})), KEY).await),
        ("bad site", cms_social::wordpress_publish(&wordpress, &args(json!({"site": "a/b.com", "title": "t", "content": "c"})), KEY).await),
        ("bad slug", cms_social::wordpress_publish(&wordpress, &args(json!({"site": "example.wordpress.com", "title": "t", "content": "c", "slug": "Q4 Launch"})), KEY).await),
        ("bad schedule", cms_social::wordpress_publish(&wordpress, &args(json!({"site": "example.wordpress.com", "title": "t", "content": "c", "publish_at": "soon"})), KEY).await),
        ("duplicate item", cms_social::webflow_publish(&webflow, &args(json!({"collection_id": "c1", "item_ids": ["a", "a"]})), KEY).await),
        ("too long", cms_social::x_create_post(&x, &args(json!({"text": "x".repeat(281)})), KEY).await),
        ("bad reply", cms_social::x_create_post(&x, &args(json!({"text": "hi", "reply_to": "abc"})), KEY).await),
        ("bad author", cms_social::linkedin_create_post(&linkedin, &args(json!({"author": "urn:li:person:a/b", "commentary": "x"})), KEY).await),
        ("bad key", cms_social::x_create_post(&x, &args(json!({"text": "hi"})), "a b").await),
    ] {
        note(&mut log, label, &result, &server);
        assert!(invalid(&result), "{label}: {result:?}");
    }
    assert_eq!(server.requests().len(), sent, "the refusals sent nothing");
    assert!(
        cms_social::IDEMPOTENT_WRITE_TOOLS
            .iter()
            .all(|tool| cms_social::WRITE_TOOLS.contains(tool))
    );
}

/// A handler's write tool as the server hands it over: `approved` is the
/// approved execution's key, or `None` for any other call.
fn write_call(tool: &str, arguments: Value, approved: Option<&str>) -> ToolCall {
    ToolCall {
        approved_execution: approved.map(str::to_string),
        ..ToolCall::new(tool, args(arguments))
    }
}

/// The tool error of a write that was not executed.
fn not_executed(result: &Result<ToolOutput, ToolError>) -> bool {
    matches!(result, Err(ToolError::Failed { details: Some(details), .. }) if details["executed"] == false)
}

/// Department SaaS Connectors M5 (approved execution): each marketing handler
/// runs a write tool only for a call marked as an approved execution, through
/// its write function with that call's key, which the result carries (none
/// of these providers deduplicates by key); unmarked, the same call is the
/// tool error of a write that was not executed and sends nothing. The
/// Salesforce handler with no client (every production build, until the
/// tenant host template) sends nothing even for an approved execution.
#[tokio::test]
async fn each_marketing_handler_runs_a_write_only_as_an_approved_execution() {
    let mut log = TestLog::new(SUITE, "approved_execution");

    // HubSpot: a deal stage.
    let server = ReplayServer::start(marketing_fixtures("hubspot-writes.json")).await.unwrap();
    let handler = hubspot::HubSpotConnector::new(
        AccessMode::WriteGated,
        api(&server, "/", "HubSpot", hubspot::CREDENTIAL_ENV),
    );
    let stage = json!({"deal_id": "4451", "stage_id": "closedwon"});
    let refused = handler
        .call_tool(write_call(
            "hubspot.deals.update_stage",
            stage.clone(),
            None,
        ))
        .await;
    note(&mut log, "hubspot unmarked", &refused, &server);
    assert!(not_executed(&refused), "{refused:?}");
    assert!(
        server.requests().is_empty(),
        "an unmarked write sends nothing"
    );
    let done = handler
        .call_tool(write_call("hubspot.deals.update_stage", stage, Some(KEY)))
        .await;
    note(&mut log, "hubspot approved", &done, &server);
    let done = done.expect("the approved stage change is sent");
    assert_eq!(
        idempotency(&done),
        &json!({"key": KEY, "provider_deduplicates": false})
    );
    last(
        &server,
        "PATCH",
        "/crm/v3/objects/deals/4451",
        "token-for-HubSpot",
    );

    // CMS/social: a Webflow item publication.
    let server = ReplayServer::start(marketing_fixtures("cms-social-writes.json")).await.unwrap();
    let credential = |var: &'static str, provider: &str| {
        BearerCredential::new(var, Some(format!("token-for-{provider}")))
    };
    let handler = cms_social::CmsSocialConnector::new(
        AccessMode::WriteGated,
        cms_social::CmsSocialApis::new(
            client(&server, "/wp/v2/sites"),
            client(&server, "/v2"),
            client(&server, "/2"),
            client(&server, "/rest"),
            [
                credential(cms_social::WORDPRESS_COM_CREDENTIAL_ENV, "WordPress.com"),
                credential(cms_social::WEBFLOW_CREDENTIAL_ENV, "Webflow"),
                credential(cms_social::X_CREDENTIAL_ENV, "X"),
                credential(cms_social::LINKEDIN_CREDENTIAL_ENV, "LinkedIn"),
            ],
        ),
    );
    let publication = json!({"collection_id": "6501f2b8a8d6c1e5d0a1b2c3", "item_ids": ["6501f3c0b9e7d2f6e1b2c3d6"]});
    let refused = handler
        .call_tool(write_call(
            "webflow.items.publish",
            publication.clone(),
            None,
        ))
        .await;
    note(&mut log, "webflow unmarked", &refused, &server);
    assert!(not_executed(&refused), "{refused:?}");
    assert!(
        server.requests().is_empty(),
        "an unmarked write sends nothing"
    );
    let done = handler
        .call_tool(write_call("webflow.items.publish", publication, Some(KEY)))
        .await;
    note(&mut log, "webflow approved", &done, &server);
    assert_eq!(
        idempotency(&done.expect("the approved publication is sent"))["key"],
        KEY
    );
    last(
        &server,
        "POST",
        "/v2/collections/6501f2b8a8d6c1e5d0a1b2c3/items/publish",
        "token-for-Webflow",
    );

    // Salesforce: given a client, an approved stage update is sent; with
    // none, it is refused with nothing sent, approved or not.
    let server = ReplayServer::start(marketing_fixtures("salesforce.json")).await.unwrap();
    let sf = api(&server, "/", "Salesforce", salesforce::CREDENTIAL_ENV);
    let stage = json!({"opportunity_id": "0065g00000XyZaBAAV", "stage": "Closed Won", "next_step": "Kick-off call"});
    let handler = salesforce::SalesforceConnector::new(AccessMode::WriteGated, Some(sf));
    let refused = handler
        .call_tool(write_call(
            "salesforce.opportunities.update_stage",
            stage.clone(),
            None,
        ))
        .await;
    assert!(not_executed(&refused), "{refused:?}");
    assert!(
        server.requests().is_empty(),
        "an unmarked write sends nothing"
    );
    let done = handler
        .call_tool(write_call(
            "salesforce.opportunities.update_stage",
            stage.clone(),
            Some(KEY),
        ))
        .await;
    note(&mut log, "salesforce approved", &done, &server);
    assert_eq!(
        idempotency(&done.expect("the approved stage update is sent"))["key"],
        KEY
    );
    assert_eq!(server.requests().len(), 1);
    let unreachable = salesforce::SalesforceConnector::new(AccessMode::WriteGated, None);
    let pending = unreachable
        .call_tool(write_call(
            "salesforce.opportunities.update_stage",
            stage,
            Some(KEY),
        ))
        .await;
    match &pending {
        Err(ToolError::Failed { message, details }) => {
            assert_eq!(message, salesforce::TENANT_HOST_PENDING);
            assert_eq!(
                details.as_ref().map(|d| d["sent"].clone()),
                Some(json!(false))
            );
        }
        other => panic!("no client sends nothing: {other:?}"),
    }
}

/// The WordPress.com and X publications take exactly the argument ranges
/// their schemas advertise and refuse the rest before sending anything: a
/// WordPress.com site is a numeric id (at most 20 digits) or a lowercase
/// domain, a slug 1 to 200 lowercase letters, digits and `-`
/// (`"pattern": "^[a-z0-9-]{1,200}$"`), and an X reply target a numeric post
/// id of 1 to 19 digits (`"pattern": "^[0-9]{1,19}$"`), sent as
/// `reply.in_reply_to_tweet_id` (<https://docs.x.com/x-api/posts/create-post>)
/// (§ Marketing and CRM connector handlers, "Write functions").
#[tokio::test]
async fn publications_take_exactly_the_argument_ranges_their_schemas_advertise() {
    let mut log = TestLog::new(SUITE, "publication_ranges");
    let longest_slug = format!("q4-{}", "x".repeat(197));
    let new_post = json!({"title": "Q4 launch recap", "content": "<p>What shipped.</p>", "slug": longest_slug, "status": "publish"});
    let published = |id: u64, slug: &str| {
        json!({"id": id, "date_gmt": "2026-11-15T09:45:00", "modified_gmt": "2026-11-15T09:40:00", "slug": slug,
               "status": "publish", "type": "post", "link": format!("https://example.wordpress.com/?p={id}"),
               "title": {"rendered": "Q4 launch recap"}})
    };
    let mut fixtures = marketing_fixtures("cms-social-writes.json");
    fixtures.0.extend(
        FixtureSet::from_json(
            &json!([
                {"method": "POST", "path": "/wp/v2/sites/123456789/posts/4140",
                 "request_body": {"status": "publish"}, "body": published(4140, "q4-launch-recap")},
                {"method": "POST", "path": "/wp/v2/sites/12345678901234567890/posts/4140",
                 "request_body": {"status": "publish"}, "body": published(4140, "q4-launch-recap")},
                {"method": "POST", "path": "/wp/v2/sites/example.wordpress.com/posts", "status": 201,
                 "request_body": new_post, "body": published(4142, &longest_slug)},
            ])
            .to_string(),
        )
        .expect("the in-test fixtures parse")
        .0,
    );
    let server = ReplayServer::start(fixtures).await.unwrap();
    let wordpress = api(
        &server,
        "/wp/v2/sites",
        "WordPress.com",
        cms_social::WORDPRESS_COM_CREDENTIAL_ENV,
    );
    let x = api(&server, "/2", "X", cms_social::X_CREDENTIAL_ENV);

    for site in ["123456789", "12345678901234567890"] {
        let result = cms_social::wordpress_publish(
            &wordpress,
            &args(json!({"site": site, "post_id": 4140})),
            KEY,
        )
        .await;
        note(&mut log, site, &result, &server);
        let record =
            result.expect("a numeric site id is published to").structured["record"].clone();
        assert_eq!(
            (&record["site"], &record["source_id"], &record["status"]),
            (&json!(site), &json!(4140), &json!("publish"))
        );
        last(
            &server,
            "POST",
            &format!("/wp/v2/sites/{site}/posts/4140"),
            "token-for-WordPress.com",
        );
    }

    let result = cms_social::wordpress_publish(
        &wordpress,
        &args(json!({"site": "example.wordpress.com", "title": "Q4 launch recap", "content": "<p>What shipped.</p>", "slug": longest_slug})),
        KEY,
    )
    .await;
    note(&mut log, "longest slug", &result, &server);
    assert_eq!(
        result.expect("a 200-character slug is sent").structured["record"]["slug"],
        json!(longest_slug)
    );
    assert_eq!(
        body_json(&last(
            &server,
            "POST",
            "/wp/v2/sites/example.wordpress.com/posts",
            "token-for-WordPress.com"
        )),
        new_post
    );

    for reply in ["20", "1856371023811125248"] {
        let result = cms_social::x_create_post(
            &x,
            &args(json!({"text": "Thanks for the report!", "reply_to": reply})),
            KEY,
        )
        .await;
        note(&mut log, reply, &result, &server);
        result.expect("a reply is sent");
        assert_eq!(
            body_json(&last(&server, "POST", "/2/tweets", "token-for-X")),
            json!({"text": "Thanks for the report!", "reply": {"in_reply_to_tweet_id": reply}})
        );
    }

    let sent = server.requests().len();
    for (label, result) in [
        (
            "21-digit site",
            cms_social::wordpress_publish(
                &wordpress,
                &args(json!({"site": "123456789012345678901", "post_id": 4140})),
                KEY,
            )
            .await,
        ),
        (
            "201-character slug",
            cms_social::wordpress_publish(
                &wordpress,
                &args(json!({"site": "example.wordpress.com", "title": "t", "content": "c", "slug": format!("{longest_slug}x")})),
                KEY,
            )
            .await,
        ),
        (
            "20-digit reply",
            cms_social::x_create_post(
                &x,
                &args(json!({"text": "hi", "reply_to": "18563710238111252480"})),
                KEY,
            )
            .await,
        ),
    ] {
        note(&mut log, label, &result, &server);
        assert!(invalid(&result), "{label}: {result:?}");
    }
    assert_eq!(server.requests().len(), sent, "the refusals sent nothing");
}

/// The bounded SOQL grammar holds at its edges (§ Marketing and CRM connector
/// handlers, "Bounded SOQL", and the `salesforce.soql.query` schema): a field
/// or relationship-hop segment is 1 to 80 characters
/// (`^[A-Za-z][A-Za-z0-9_]{0,79}(\.[A-Za-z][A-Za-z0-9_]{0,79})?$`) wherever a
/// field goes, and `IN` or `NOT IN` takes 1 to 100 `values`. Anything beyond is
/// refused as invalid arguments, so no query exists to send.
#[test]
fn soql_fields_and_value_lists_are_bounded_at_their_documented_edges() {
    let longest = format!("A{}", "b".repeat(79));
    let soql = salesforce::build_soql(&args(
        json!({"object": "Account", "fields": [longest, format!("Owner.{longest}")]}),
    ))
    .expect("80-character segments are field names");
    assert_eq!(
        soql,
        format!("SELECT Id, {longest}, Owner.{longest} FROM Account LIMIT 200")
    );
    let hundred: Vec<String> = (1..=100).map(|n| format!("Prospect {n}")).collect();
    let soql = salesforce::build_soql(&args(json!({"object": "Opportunity", "fields": ["Name"],
        "where": [{"field": "Name", "op": "NOT IN", "values": hundred}]})))
    .expect("100 values are a list");
    let quoted: Vec<String> = hundred.iter().map(|value| format!("'{value}'")).collect();
    assert_eq!(
        soql,
        format!(
            "SELECT Id, Name FROM Opportunity WHERE Name NOT IN ({}) LIMIT 200",
            quoted.join(", ")
        )
    );
    let too_long = format!("{longest}c");
    let hundred_and_one: Vec<String> = (1..=101).map(|n| format!("Prospect {n}")).collect();
    for (label, bad) in [
        (
            "81-character field",
            json!({"object": "Account", "fields": [too_long]}),
        ),
        (
            "81-character hop",
            json!({"object": "Account", "fields": [format!("Owner.{too_long}")]}),
        ),
        (
            "empty hop",
            json!({"object": "Account", "fields": ["Owner."]}),
        ),
        (
            "81-character filter field",
            json!({"object": "Account", "fields": ["Name"], "where": [{"field": too_long, "op": "=", "value": "x"}]}),
        ),
        (
            "81-character order",
            json!({"object": "Account", "fields": ["Name"], "order_by": too_long}),
        ),
        (
            "no values",
            json!({"object": "Account", "fields": ["Name"], "where": [{"field": "Name", "op": "IN", "values": []}]}),
        ),
        (
            "101 values",
            json!({"object": "Account", "fields": ["Name"], "where": [{"field": "Name", "op": "IN", "values": hundred_and_one}]}),
        ),
    ] {
        let result = salesforce::build_soql(&args(bad));
        assert!(
            matches!(result, Err(ToolError::InvalidArguments(_))),
            "{label}: {result:?}"
        );
    }
}

/// The hygiene audit's `close_date_passed` is a close date *before* the audit
/// date: an open opportunity closing on `as_of` itself is not overdue
/// (`salesforce::hygiene_findings`; § Marketing and CRM connector handlers,
/// "Bounded SOQL": the audit flags "a passed close date").
#[test]
fn an_opportunity_closing_on_the_audit_date_is_not_overdue() {
    let as_of = chrono::NaiveDate::from_ymd_opt(2026, 11, 15).expect("a date");
    let opportunity = |id: &str, close: &str| {
        json!({"source_id": id, "fields": {"Id": id, "Name": "Biglytics renewal", "StageName": "Negotiation/Review",
               "Amount": 48000.0, "CloseDate": close, "LastActivityDate": "2026-11-10", "NextStep": "Send redlines"}})
    };
    let findings = salesforce::hygiene_findings(
        &[
            opportunity("0065g00000XyZaBAAV", "2026-11-15"),
            opportunity("0065g00000XyZaCAAV", "2026-11-14"),
        ],
        as_of,
        30,
    );
    assert_eq!(
        findings,
        [
            json!({"source": "salesforce", "kind": "pipeline_finding", "source_id": "0065g00000XyZaCAAV",
                "name": "Biglytics renewal", "stage": "Negotiation/Review", "amount": "48000",
                "close_date": "2026-11-14", "last_activity_date": "2026-11-10", "reasons": ["close_date_passed"]})
        ]
    );
}
