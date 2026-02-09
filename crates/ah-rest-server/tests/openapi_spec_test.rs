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
                http.bearer_format.as_ref().map(|s| s.as_str()),
                Some("JWT"),
                "Bearer format should be JWT"
            );
            assert!(
                http.description.is_some(),
                "Security scheme should have a description"
            );

            let description = http.description.as_ref().unwrap();
            assert!(
                description.contains("tenant_id"),
                "Description should mention tenant_id claim"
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
        description.contains("tenant_id"),
        "Description should explain tenant_id claim"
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

    assert!(
        tag_names.contains(&"health"),
        "Should have health tag"
    );
    assert!(
        tag_names.contains(&"tasks"),
        "Should have tasks tag"
    );
    assert!(
        tag_names.contains(&"sessions"),
        "Should have sessions tag"
    );
}
