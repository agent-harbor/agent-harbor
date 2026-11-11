// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for OpenAPI specification generation
//!
//! This test verifies that the OpenAPI spec includes proper documentation
//! for multi-tenant authentication and tenant requirements (M4).

use ah_rest_server::handlers::openapi::ApiDoc;
use utoipa::OpenApi;

#[test]
fn test_openapi_spec_includes_security_scheme() {
    let openapi = ApiDoc::openapi();

    // Verify security schemes are present
    let components = openapi.components.expect("Components should exist");
    let security_schemes = components.security_schemes;

    assert!(
        security_schemes.contains_key("bearer_jwt"),
        "OpenAPI spec should include bearer_jwt security scheme"
    );

    // Verify the bearer_jwt scheme is properly configured
    let bearer_jwt = &security_schemes["bearer_jwt"];
    match bearer_jwt {
        utoipa::openapi::security::SecurityScheme::Http(http) => {
            // Check that it's a Bearer scheme
            matches!(
                http.scheme,
                utoipa::openapi::security::HttpAuthScheme::Bearer
            );

            assert_eq!(
                http.bearer_format.as_deref(),
                Some("JWT"),
                "Bearer format should be JWT"
            );
            assert!(
                http.description.is_some(),
                "Security scheme should have a description"
            );

            let description = http.description.as_ref().unwrap();
            assert!(
                description.contains("org_id"),
                "Description should mention org_id claim"
            );
            assert!(
                description.contains("multi-tenant"),
                "Description should mention multi-tenant mode"
            );
        }
        _ => panic!("bearer_jwt should be an HTTP security scheme"),
    }
}

#[test]
fn test_openapi_spec_includes_error_schemas() {
    let openapi = ApiDoc::openapi();

    // Verify error response schemas are present
    let components = openapi.components.expect("Components should exist");
    let schemas = components.schemas;

    assert!(
        schemas.contains_key("ErrorResponse"),
        "OpenAPI spec should include ErrorResponse schema"
    );
    assert!(
        schemas.contains_key("UnauthorizedError"),
        "OpenAPI spec should include UnauthorizedError schema"
    );
    assert!(
        schemas.contains_key("ForbiddenError"),
        "OpenAPI spec should include ForbiddenError schema"
    );
}

#[test]
fn test_openapi_spec_includes_tenant_documentation() {
    let openapi = ApiDoc::openapi();

    // Verify the main description includes tenant information
    let info = openapi.info;
    let description = info.description.expect("Info should have a description");

    assert!(
        description.contains("Single-User Mode"),
        "Description should document single-user mode"
    );
    assert!(
        description.contains("Multi-Tenant Mode"),
        "Description should document multi-tenant mode"
    );
    assert!(
        description.contains("org_id"),
        "Description should explain org_id claim"
    );
    assert!(
        description.contains("401 Unauthorized"),
        "Description should document 401 error response"
    );
    assert!(
        description.contains("403 Forbidden"),
        "Description should document 403 error response"
    );
    assert!(
        description.contains("404 Not Found"),
        "Description should document 404 error response"
    );
}

#[test]
fn test_openapi_spec_includes_jwt_requirements() {
    let openapi = ApiDoc::openapi();

    let info = openapi.info;
    let description = info.description.expect("Info should have a description");

    // Verify JWT requirements are documented
    assert!(
        description.contains("HS256"),
        "Description should mention HS256 algorithm"
    );
    assert!(
        description.contains("alg: none"),
        "Description should mention rejection of alg: none"
    );
    assert!(
        description.contains("exp"),
        "Description should mention exp claim"
    );
    assert!(
        description.contains("Authorization") && description.contains("Bearer"),
        "Description should mention Authorization header format"
    );
}

#[test]
fn test_openapi_spec_has_tags() {
    let openapi = ApiDoc::openapi();

    // Verify tags are present for organizing endpoints
    let tags = openapi.tags.expect("OpenAPI spec should have tags");

    let tag_names: Vec<&str> = tags.iter().map(|t| t.name.as_str()).collect();

    assert!(tag_names.contains(&"health"), "Should have health tag");
    assert!(tag_names.contains(&"tasks"), "Should have tasks tag");
    assert!(tag_names.contains(&"sessions"), "Should have sessions tag");
}

#[test]
fn test_openapi_spec_includes_session_delivery_reconciliation_contract() {
    let document =
        serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI document should serialize");
    let route = document["paths"]
        ["/api/v1/sessions/{session_id}/delivery-operations/{operation_id}/reconcile"]
        ["post"]
        .as_object()
        .expect("reconciliation POST operation should be documented");

    assert_eq!(route["tags"], serde_json::json!(["sessions"]));
    assert_eq!(
        route["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/SessionDeliveryReconciliationRequest"
    );
    assert_eq!(route["requestBody"]["required"], true);
    assert_eq!(
        route["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/SessionDeliveryReconciliationResponse"
    );
    for status in ["400", "401", "403", "404", "409", "500", "501"] {
        assert!(
            route["responses"].get(status).is_some(),
            "reconciliation contract should document HTTP {status}"
        );
    }

    let parameters = route["parameters"]
        .as_array()
        .expect("reconciliation path parameters should be documented");
    for name in ["session_id", "operation_id"] {
        let parameter = parameters
            .iter()
            .find(|parameter| parameter["name"] == name)
            .unwrap_or_else(|| panic!("missing reconciliation path parameter {name}"));
        assert_eq!(parameter["in"], "path");
        assert_eq!(parameter["required"], true);
    }

    let security = route["security"]
        .as_array()
        .expect("deployment-dependent authentication should be documented");
    assert!(
        security.iter().any(|requirement| requirement == &serde_json::json!({})),
        "single-user mode should remain unauthenticated"
    );
    assert!(
        security
            .iter()
            .any(|requirement| requirement == &serde_json::json!({"bearer_jwt": []})),
        "multi-tenant mode should advertise bearer authentication"
    );

    let schemas = document["components"]["schemas"]
        .as_object()
        .expect("OpenAPI component schemas should exist");
    let outcome = &schemas["SessionDeliveryReconciliationOutcome"];
    assert_eq!(
        outcome["enum"],
        serde_json::json!(["delivered", "not_delivered"])
    );
    assert_eq!(
        schemas["SessionDeliveryReconciliationRequest"]["required"],
        serde_json::json!(["outcome", "evidence"])
    );
    assert_eq!(
        schemas["SessionDeliveryReconciliationResponse"]["required"],
        serde_json::json!(["sessionId", "operationId", "state", "outcome", "finalized"])
    );
}

/// Inbound Email M2: the provider-neutral inbound message API is part of the
/// published contract, with its signed headers and status codes.
#[test]
fn test_openapi_spec_includes_inbound_message_api() {
    let openapi = ApiDoc::openapi();
    let path = openapi
        .paths
        .paths
        .get("/api/v1/inbound-email/messages")
        .expect("the inbound message API path is documented");
    let post = path.post.as_ref().expect("POST is documented");
    let parameters: Vec<&str> = post
        .parameters
        .iter()
        .flatten()
        .map(|parameter| parameter.name.as_str())
        .collect();
    for header in [
        "X-AH-Envelope-To",
        "X-AH-Envelope-From",
        "X-AH-Received-At",
        "X-AH-Signature",
    ] {
        assert!(
            parameters.contains(&header),
            "{header} missing from {parameters:?}"
        );
    }
    let body = post.request_body.as_ref().expect("request body documented");
    assert!(body.content.contains_key("message/rfc822"));
    for status in ["202", "400", "401", "413", "503"] {
        assert!(
            post.responses.responses.contains_key(status),
            "{status} missing"
        );
    }
}

/// Inbound Email M3B: the owner-scoped login-mailbox routes are part of the
/// published contract (`specs/Email-Login-Link-Forwarding.md` § "Production
/// Login-Mailbox Entry Point", "REST API"), with the statuses a client must
/// tell apart: `204` (poll again) and `410` (gone) on take, `409` on setup.
#[test]
fn test_openapi_spec_includes_login_mailbox_routes() {
    let openapi = ApiDoc::openapi();
    let paths = &openapi.paths.paths;
    let route = |path: &str| paths.get(path).unwrap_or_else(|| panic!("{path} is not documented"));
    let statuses = |operation: Option<&utoipa::openapi::path::Operation>, what: &str| {
        operation
            .unwrap_or_else(|| panic!("{what} is not documented"))
            .responses
            .responses
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };

    let collection = route("/api/v1/login-mailboxes");
    let setup = statuses(collection.post.as_ref(), "POST /login-mailboxes");
    for status in ["201", "400", "401", "403", "404", "409", "503"] {
        assert!(setup.contains(&status.to_string()), "setup lacks {status}");
    }
    assert!(
        collection.get.is_some(),
        "GET /login-mailboxes is documented"
    );

    let one = route("/api/v1/login-mailboxes/{account}");
    assert!(one.get.is_some(), "GET /login-mailboxes/{{account}}");
    assert!(
        statuses(one.delete.as_ref(), "DELETE /login-mailboxes/{account}")
            .contains(&"204".to_string())
    );
    assert!(
        statuses(
            route("/api/v1/login-mailboxes/{account}/rotate").post.as_ref(),
            "rotate"
        )
        .contains(&"200".to_string())
    );
    assert!(
        statuses(
            route("/api/v1/login-mailboxes/{account}/pending-logins").post.as_ref(),
            "open"
        )
        .contains(&"201".to_string())
    );
    let take = statuses(
        route("/api/v1/login-mailboxes/{account}/pending-logins/{nonce}/take")
            .post
            .as_ref(),
        "take",
    );
    for status in ["200", "204", "410", "503"] {
        assert!(take.contains(&status.to_string()), "take lacks {status}");
    }
    assert!(
        statuses(
            route("/api/v1/login-mailboxes/{account}/pending-logins/{nonce}")
                .delete
                .as_ref(),
            "close"
        )
        .contains(&"410".to_string())
    );

    // The request and response documents are published schemas.
    let schemas = openapi.components.expect("components").schemas;
    for schema in [
        "CreateLoginMailboxRequest",
        "LoginMailboxAddressResponse",
        "LoginMailboxView",
        "OpenPendingLoginRequest",
        "OpenPendingLoginResponse",
        "TakePendingLoginResponse",
    ] {
        assert!(schemas.contains_key(schema), "{schema} schema missing");
    }
}

/// The LLM traffic visualizer's routes and their response types are in the
/// OpenAPI document (`specs/LLM-Traffic-Visualizer.md` § "REST API").
#[test]
fn test_openapi_spec_documents_the_llm_traffic_routes() {
    let openapi = ApiDoc::openapi();
    let base = "/api/v1/sessions/{id}/llm-traffic";
    for path in [
        base.to_string(),
        format!("{base}/exchanges/{{exchangeId}}"),
        format!("{base}/stream"),
        format!("{base}/export"),
    ] {
        let item = openapi
            .paths
            .paths
            .get(&path)
            .unwrap_or_else(|| panic!("{path} is not documented"));
        assert!(item.get.is_some(), "{path} documents its GET");
    }
    let json = serde_json::to_value(&openapi).expect("OpenAPI JSON");
    let list = &json["paths"][base]["get"];
    let parameters: Vec<&str> = list["parameters"]
        .as_array()
        .expect("list parameters")
        .iter()
        .filter_map(|parameter| parameter["name"].as_str())
        .collect();
    for name in [
        "id",
        "q",
        "model",
        "thread",
        "state",
        "tool",
        "inference",
        "errors",
    ] {
        assert!(
            parameters.contains(&name),
            "the list documents `{name}`: {parameters:?}"
        );
    }
    assert_eq!(
        list["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/TrafficList"
    );
    assert_eq!(
        json["paths"][format!("{base}/exchanges/{{exchangeId}}")]["get"]["responses"]["200"]["content"]
            ["application/json"]["schema"]["$ref"],
        "#/components/schemas/ExchangeDetail"
    );
    assert!(
        json["paths"][format!("{base}/stream")]["get"]["responses"]["200"]["content"]
            .get("text/event-stream")
            .is_some(),
        "the stream is documented as SSE"
    );
    assert!(
        json["paths"][base]["get"]["responses"].get("403").is_some(),
        "the shared-scope refusal"
    );
    let schemas = &json["components"]["schemas"];
    for schema in [
        "TrafficList",
        "ExchangeSummary",
        "ExchangeDetail",
        "TrafficThread",
        "Conversation",
        "ParsedResponse",
        "PartView",
        "Block",
        "Usage",
        "CapNotice",
        "TrafficLinks",
    ] {
        assert!(
            schemas.get(schema).is_some(),
            "schema {schema} is in the document"
        );
    }
    // Field names are the wire's camelCase.
    assert!(schemas["ExchangeSummary"]["properties"].get("startedAtMs").is_some());
    assert!(schemas["ExchangeSummary"]["properties"].get("threadId").is_some());
}

/// The traffic routes document their refusal body, the `inference` default,
/// and the `400` a malformed filter gets.
#[test]
fn test_openapi_spec_documents_the_llm_traffic_errors_and_defaults() {
    let json = serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI JSON");
    let list = &json["paths"]["/api/v1/sessions/{id}/llm-traffic"]["get"];
    assert_eq!(
        list["responses"]["403"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/LlmTrafficOwnerOnly"
    );
    assert!(
        list["responses"].get("400").is_some(),
        "a malformed filter is a 400"
    );
    let inference = list["parameters"]
        .as_array()
        .expect("parameters")
        .iter()
        .find(|parameter| parameter["name"] == "inference")
        .expect("inference");
    assert_eq!(inference["schema"]["default"], true, "{inference}");
    let refusal = &json["components"]["schemas"]["LlmTrafficOwnerOnly"];
    assert!(
        refusal["properties"].get("code").is_some()
            && refusal["properties"].get("detail").is_some()
    );
}

/// NI-OD6 (`specs/REST-Service/API.md` § Stop / Cancel): the served spec
/// documents `DELETE /api/v1/sessions/{id}` with its optional JSON body
/// `{ "reason": "..." }` (`DeleteSessionRequest`), which a client may omit.
///
/// @spec specs/Session-Activity-States.md#abandoning-a-session-is-deleting-it
#[test]
fn test_openapi_spec_documents_the_session_delete_reason() {
    let openapi = serde_json::to_value(ApiDoc::openapi()).expect("serialize the OpenAPI spec");
    let delete = openapi
        .pointer("/paths/~1api~1v1~1sessions~1{id}/delete")
        .unwrap_or_else(|| panic!("DELETE /api/v1/sessions/{{id}} is documented"));
    let body = delete
        .pointer("/requestBody")
        .unwrap_or_else(|| panic!("the DELETE documents its body: {delete:#}"));
    assert_ne!(
        body.pointer("/required"),
        Some(&serde_json::Value::Bool(true)),
        "the body is optional: {body:#}"
    );
    // `Option<DeleteSessionRequest>` renders as "null or the request".
    let schema = body
        .pointer("/content/application~1json/schema")
        .unwrap_or_else(|| panic!("a JSON body: {body:#}"));
    let references: Vec<&str> = std::iter::once(schema)
        .chain(
            schema
                .pointer("/oneOf")
                .and_then(|one_of| one_of.as_array())
                .into_iter()
                .flatten(),
        )
        .filter_map(|schema| schema.pointer("/$ref").and_then(|r| r.as_str()))
        .collect();
    assert_eq!(
        references,
        vec!["#/components/schemas/DeleteSessionRequest"],
        "{body:#}"
    );
    assert!(
        openapi
            .pointer("/components/schemas/DeleteSessionRequest/properties/reason")
            .is_some(),
        "DeleteSessionRequest carries `reason`"
    );
}
