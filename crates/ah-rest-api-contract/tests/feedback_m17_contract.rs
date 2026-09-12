// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_rest_api_contract::{
    CreateFeedbackRequest, FeedbackAttachment, FeedbackAttachmentType, FeedbackOption,
    FeedbackResponse, FeedbackStatus, FeedbackType, RespondToFeedbackRequest,
    RespondToFeedbackResponse,
};
use serde_json::json;

fn sample_attachment() -> FeedbackAttachment {
    FeedbackAttachment {
        attachment_type: FeedbackAttachmentType::Image,
        src: "assets/preview.png".to_string(),
        width: Some(640),
        height: Some(360),
        caption: Some("Preview".to_string()),
    }
}

fn sample_option(id: &str) -> FeedbackOption {
    FeedbackOption {
        id: id.to_string(),
        label: format!("Option {id}"),
        description: Some("A structured option".to_string()),
        attachments: Some(vec![sample_attachment()]),
    }
}

#[test]
fn test_feedback_contract_round_trips_all_types() {
    let attachments = vec![
        sample_attachment(),
        FeedbackAttachment {
            attachment_type: FeedbackAttachmentType::Url,
            src: "https://example.test/details".to_string(),
            width: None,
            height: None,
            caption: Some("External details".to_string()),
        },
    ];
    let context = json!({
        "workspace": "demo",
        "selection": { "file": "src/main.rs", "line": 42 }
    });
    let options = vec![sample_option("a"), sample_option("b")];

    let create_variants = [
        CreateFeedbackRequest {
            feedback_type: FeedbackType::Question,
            question: "What should the agent do next?".to_string(),
            options: None,
            attachments: Some(attachments.clone()),
            context: Some(context.clone()),
            session_id: Some("session-1".to_string()),
            content_dir: None,
            timeout: Some("30m".to_string()),
            expires_at: Some("2026-05-14T12:30:00Z".to_string()),
        },
        CreateFeedbackRequest {
            feedback_type: FeedbackType::Options,
            question: "Pick a branch".to_string(),
            options: Some(options.clone()),
            attachments: Some(attachments.clone()),
            context: Some(context.clone()),
            session_id: Some("session-1".to_string()),
            content_dir: None,
            timeout: Some("24h".to_string()),
            expires_at: Some("2026-05-15T12:00:00Z".to_string()),
        },
        CreateFeedbackRequest {
            feedback_type: FeedbackType::Confirmation,
            question: "Approve the patch?".to_string(),
            options: None,
            attachments: Some(attachments.clone()),
            context: Some(context.clone()),
            session_id: Some("session-1".to_string()),
            content_dir: None,
            timeout: None,
            expires_at: None,
        },
        CreateFeedbackRequest {
            feedback_type: FeedbackType::Information,
            question: "Build completed.".to_string(),
            options: None,
            attachments: Some(attachments.clone()),
            context: Some(context.clone()),
            session_id: Some("session-1".to_string()),
            content_dir: None,
            timeout: None,
            expires_at: None,
        },
        CreateFeedbackRequest {
            feedback_type: FeedbackType::CustomForm,
            question: "Fill in deployment metadata.".to_string(),
            options: None,
            attachments: Some(attachments.clone()),
            context: Some(context.clone()),
            session_id: Some("session-1".to_string()),
            content_dir: Some("custom-form".to_string()),
            timeout: Some("PT45M".to_string()),
            expires_at: Some("2026-05-14T13:00:00Z".to_string()),
        },
    ];

    for request in create_variants {
        request.validate_contract().expect("create request should be valid");
        let value = serde_json::to_value(&request).expect("serialize create request");
        assert_eq!(value["sessionId"], "session-1");
        let round_trip: CreateFeedbackRequest =
            serde_json::from_value(value).expect("deserialize create request");
        assert_eq!(round_trip, request);
    }

    let response = FeedbackResponse {
        id: "fb-1".to_string(),
        task_id: "task-1".to_string(),
        session_id: Some("session-1".to_string()),
        feedback_type: FeedbackType::CustomForm,
        question: "Fill in deployment metadata.".to_string(),
        options: Some(options.clone()),
        attachments: Some(attachments.clone()),
        context: Some(context.clone()),
        content_dir: Some("custom-form".to_string()),
        status: FeedbackStatus::Answered,
        delivery_operation_id: None,
        delivery_operation_state: None,
        response: Some(json!({ "environment": "staging", "risk": 3 })),
        comment: Some("Reviewed".to_string()),
        timeout: Some("PT45M".to_string()),
        created_at: "2026-05-14T12:00:00Z".to_string(),
        updated_at: "2026-05-14T12:05:00Z".to_string(),
        expires_at: Some("2026-05-14T13:00:00Z".to_string()),
        links: ah_rest_api_contract::FeedbackLinks {
            self_link: "/api/v1/tasks/task-1/feedback/fb-1".to_string(),
            respond: "/api/v1/tasks/task-1/feedback/fb-1/respond".to_string(),
            content: Some("/api/v1/tasks/task-1/feedback/fb-1/content/".to_string()),
        },
    };
    let response_json = serde_json::to_value(&response).expect("serialize feedback response");
    assert_eq!(response_json["taskId"], "task-1");
    assert_eq!(response_json["contentDir"], "custom-form");
    let response_round_trip: FeedbackResponse =
        serde_json::from_value(response_json).expect("deserialize feedback response");
    assert_eq!(response_round_trip, response);

    let queued_response = RespondToFeedbackResponse {
        id: "fb-1".to_string(),
        task_id: "task-1".to_string(),
        status: FeedbackStatus::Pending,
        delivery_operation_id: Some("delivery-1".to_string()),
        delivery_operation_state: Some("pending".to_string()),
        message: Some("queued".to_string()),
        response: json!({ "text": "Please continue." }),
        comment: Some("Looks good".to_string()),
    };
    let queued_json = serde_json::to_value(&queued_response).expect("serialize queued response");
    assert_eq!(queued_json["status"], "pending");
    assert_eq!(queued_json["delivery_operation_id"], "delivery-1");
    assert_eq!(queued_json["delivery_operation_state"], "pending");
    assert_eq!(
        serde_json::from_value::<RespondToFeedbackResponse>(queued_json)
            .expect("deserialize queued response"),
        queued_response
    );

    let structured_responses = [
        (
            FeedbackType::Question,
            RespondToFeedbackRequest {
                response: json!({ "text": "Please continue." }),
                comment: Some("Looks good".to_string()),
            },
        ),
        (
            FeedbackType::Options,
            RespondToFeedbackRequest {
                response: json!({ "selectedOptions": ["a"] }),
                comment: None,
            },
        ),
        (
            FeedbackType::Confirmation,
            RespondToFeedbackRequest {
                response: json!({ "confirmed": true }),
                comment: None,
            },
        ),
        (
            FeedbackType::Information,
            RespondToFeedbackRequest {
                response: json!({ "acknowledged": true }),
                comment: None,
            },
        ),
        (
            FeedbackType::CustomForm,
            RespondToFeedbackRequest {
                response: json!({ "environment": "staging", "checks": ["db", "cache"] }),
                comment: None,
            },
        ),
    ];

    for (feedback_type, request) in structured_responses {
        request
            .validate_for_feedback(feedback_type, Some(&options))
            .expect("structured response should validate");
        let value = serde_json::to_value(&request).expect("serialize response");
        let round_trip: RespondToFeedbackRequest =
            serde_json::from_value(value).expect("deserialize response");
        assert_eq!(round_trip, request);
    }

    let invalid_options = RespondToFeedbackRequest {
        response: json!({ "selectedOptions": ["missing"] }),
        comment: None,
    };
    assert!(
        invalid_options
            .validate_for_feedback(FeedbackType::Options, Some(&options))
            .is_err()
    );

    let invalid_confirmation = RespondToFeedbackRequest {
        response: json!({ "confirmed": "yes" }),
        comment: None,
    };
    assert!(
        invalid_confirmation
            .validate_for_feedback(FeedbackType::Confirmation, None)
            .is_err()
    );

    let invalid_custom_form = RespondToFeedbackRequest {
        response: serde_json::Value::Null,
        comment: None,
    };
    assert!(
        invalid_custom_form
            .validate_for_feedback(FeedbackType::CustomForm, None)
            .is_err()
    );
}
