// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_rest_api_contract::{
    AnnotationMark, AnnotationPoint, CreateFeedbackRequest, FeedbackAnnotation, FeedbackAttachment,
    FeedbackAttachmentType, FeedbackOption, FeedbackResponse, FeedbackStatus, FeedbackType,
    RespondToFeedbackRequest, RespondToFeedbackResponse,
};
use serde_json::json;

fn sample_attachment() -> FeedbackAttachment {
    FeedbackAttachment {
        id: None,
        attachment_type: FeedbackAttachmentType::Image,
        src: "assets/preview.png".to_string(),
        width: Some(640),
        height: Some(360),
        caption: Some("Preview".to_string()),
        source_capture: None,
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
            id: None,
            attachment_type: FeedbackAttachmentType::Url,
            src: "https://example.test/details".to_string(),
            width: None,
            height: None,
            caption: Some("External details".to_string()),
            source_capture: None,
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
            origin: None,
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
            origin: None,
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
            origin: None,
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
            origin: None,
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
            origin: None,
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
        origin: None,
        delivery: None,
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

fn candidate(id: &str) -> FeedbackOption {
    FeedbackOption {
        id: id.to_string(),
        label: format!("Candidate {id}"),
        description: None,
        attachments: Some(vec![FeedbackAttachment {
            id: Some(format!("candidate-{id}")),
            attachment_type: FeedbackAttachmentType::Image,
            src: format!("assets/candidate-{id}.png"),
            width: Some(1200),
            height: Some(800),
            caption: None,
            source_capture: None,
        }]),
    }
}

fn point(x: f64, y: f64) -> AnnotationPoint {
    AnnotationPoint::normalized(x, y)
}

fn annotation(attachment: &str, mark: AnnotationMark, comment: Option<&str>) -> FeedbackAnnotation {
    FeedbackAnnotation {
        attachment_id: attachment.to_string(),
        mark,
        comment: comment.map(str::to_string),
        option_id: None,
        source_capture: None,
    }
}

/// The annotation and anchor types round-trip through the feedback request and
/// response schemas, including the variant-comparison case with several
/// candidates.
///
/// The path is the one an anchor really travels: the user's `respond` request
/// body carries it in, the server resolves it against the creating request
/// (attributing each mark to its candidate), and the agent reads it back out of
/// `GET /feedback/{fid}`. Every hop is serialized and deserialized, and the
/// anchor — target attachment plus location — must come out of the last hop
/// equal to what went into the first. Fails if an anchor can be sent and not
/// returned, which loses the remark's subject on the way back.
///
/// @tag agent-question
/// @tag ah-rest-api-contract
/// @spec specs/Agent-Feedback.md
#[test]
fn test_an_anchor_is_representable_on_both_the_request_and_the_response() {
    // A variant comparison: three candidate designs, each owning its own
    // image, plus one rendered-HTML attachment on the request itself.
    let options = vec![candidate("a"), candidate("b"), candidate("c")];
    let request_attachments = vec![FeedbackAttachment {
        id: Some("flow".to_string()),
        attachment_type: FeedbackAttachmentType::Url,
        src: "previews/flow/".to_string(),
        width: Some(1280),
        height: Some(720),
        caption: Some("Checkout flow".to_string()),
        source_capture: None,
    }];
    let create = CreateFeedbackRequest {
        feedback_type: FeedbackType::Options,
        question: "Which layout, and what is wrong with it?".to_string(),
        options: Some(options.clone()),
        attachments: Some(request_attachments.clone()),
        context: None,
        session_id: Some("session-1".to_string()),
        content_dir: Some("compare".to_string()),
        timeout: None,
        expires_at: None,
        origin: None,
    };
    create.validate_contract().expect("variant comparison request is valid");
    let create_json = serde_json::to_value(&create).unwrap();
    assert_eq!(
        create_json["options"][1]["attachments"][0]["id"],
        "candidate-b"
    );
    assert_eq!(
        serde_json::from_value::<CreateFeedbackRequest>(create_json).unwrap(),
        create
    );

    // One mark of every kind, spread over two candidates and the request's
    // own attachment, with anchored comments on some of them.
    let sent = vec![
        annotation(
            "candidate-b",
            AnnotationMark::Pin {
                at: point(0.25, 0.75),
            },
            Some("This button is too small"),
        ),
        annotation(
            "candidate-c",
            AnnotationMark::Freehand {
                points: vec![point(0.1, 0.1), point(0.2, 0.15), point(0.3, 0.1)],
            },
            None,
        ),
        annotation(
            "candidate-b",
            AnnotationMark::Strikethrough {
                from: point(0.1, 0.5),
                to: point(0.6, 0.5),
            },
            Some("Drop this banner"),
        ),
        annotation(
            "flow",
            AnnotationMark::Rectangle {
                from: point(0.6, 0.2),
                to: point(0.4, 0.1),
            },
            Some("Too dense"),
        ),
        annotation(
            "candidate-c",
            AnnotationMark::Ellipse {
                from: point(0.0, 0.0),
                to: point(1.0, 1.0),
            },
            None,
        ),
        annotation(
            "candidate-b",
            AnnotationMark::Arrow {
                from: point(0.9, 0.9),
                to: point(0.7, 0.8),
            },
            Some("Move the logo here"),
        ),
    ];

    // Hop 1: the respond request body, as the WebUI posts it.
    let respond = RespondToFeedbackRequest {
        response: json!({ "selectedOptions": ["b"], "annotations": sent }),
        comment: Some("B, with changes".to_string()),
    };
    respond
        .validate_for_feedback(FeedbackType::Options, Some(&options))
        .expect("annotated variant response validates");
    let respond_round_trip: RespondToFeedbackRequest =
        serde_json::from_value(serde_json::to_value(&respond).unwrap()).unwrap();
    assert_eq!(respond_round_trip, respond);
    assert_eq!(respond_round_trip.annotations().unwrap(), sent);

    // Hop 2: the server attributes each mark to the candidate that owns the
    // annotated attachment.
    let resolved = respond_round_trip
        .resolve_annotations(Some(&request_attachments), Some(&options))
        .expect("every anchor names a known attachment");

    // Hop 3: the recorded feedback the agent reads.
    let recorded = FeedbackResponse {
        id: "fb-1".to_string(),
        task_id: "task-1".to_string(),
        session_id: Some("session-1".to_string()),
        feedback_type: FeedbackType::Options,
        question: create.question.clone(),
        options: Some(options.clone()),
        attachments: Some(request_attachments.clone()),
        context: None,
        content_dir: Some("compare".to_string()),
        status: FeedbackStatus::Answered,
        delivery_operation_id: None,
        delivery_operation_state: None,
        response: Some(resolved.clone()),
        comment: respond.comment.clone(),
        timeout: None,
        created_at: "2026-10-09T12:00:00Z".to_string(),
        updated_at: "2026-10-09T12:05:00Z".to_string(),
        expires_at: None,
        links: ah_rest_api_contract::FeedbackLinks {
            self_link: "/api/v1/tasks/task-1/feedback/fb-1".to_string(),
            respond: "/api/v1/tasks/task-1/feedback/fb-1/respond".to_string(),
            content: Some("/api/v1/tasks/task-1/feedback/fb-1/content/".to_string()),
        },
        origin: None,
        delivery: None,
    };
    let recorded_round_trip: FeedbackResponse =
        serde_json::from_value(serde_json::to_value(&recorded).unwrap()).unwrap();
    assert_eq!(recorded_round_trip, recorded);
    let returned = recorded_round_trip.annotations().expect("recorded annotations parse");

    // Every anchor that was sent is returned: same target, same geometry, same
    // remark — now attributed to its candidate.
    assert_eq!(returned.len(), sent.len());
    let expected_owner = [Some("b"), Some("c"), Some("b"), None, Some("c"), Some("b")];
    for ((sent, returned), owner) in sent.iter().zip(&returned).zip(expected_owner) {
        assert_eq!(returned.attachment_id, sent.attachment_id);
        assert_eq!(returned.mark, sent.mark);
        assert_eq!(returned.comment, sent.comment);
        assert_eq!(returned.option_id.as_deref(), owner);
        let (attachment, attachment_owner) = recorded_round_trip
            .annotated_attachment(returned)
            .unwrap()
            .expect("the anchor's attachment is resolvable from the response");
        assert_eq!(attachment.annotation_key(), sent.attachment_id);
        assert_eq!(attachment_owner, owner);
    }
    // A mark on rendered HTML resolves to the page's own CSS pixels through
    // the reference frame its hints declare (the renderer laid the page out at
    // exactly that size), and a hint-less page falls back to the documented
    // default frame rather than leaving the agent without one.
    let flow_mark = &returned[3];
    let (flow, _) = recorded_round_trip.annotated_attachment(flow_mark).unwrap().unwrap();
    assert_eq!(flow.annotation_reference_size(), Some((1280, 720)));
    let centre = flow_mark.anchor_point();
    let (cx, cy) = centre.to_pixels(1280.0, 720.0);
    assert!(
        (cx - 640.0).abs() < 0.01 && (cy - 108.0).abs() < 0.01,
        "({cx},{cy})"
    );
    let hintless = FeedbackAttachment {
        width: None,
        height: None,
        ..request_attachments[0].clone()
    };
    assert_eq!(
        hintless.annotation_reference_size(),
        Some((
            ah_rest_api_contract::DEFAULT_RENDERED_HTML_REFERENCE_WIDTH,
            ah_rest_api_contract::DEFAULT_RENDERED_HTML_REFERENCE_HEIGHT
        ))
    );
    assert_eq!(sample_attachment().annotation_reference_size(), None);

    // The preference is expressed once, alongside the per-candidate marks.
    assert_eq!(resolved["selectedOptions"], json!(["b"]));

    // The respond acknowledgement carries the same anchors.
    let ack = RespondToFeedbackResponse {
        id: "fb-1".to_string(),
        task_id: "task-1".to_string(),
        status: FeedbackStatus::Answered,
        delivery_operation_id: None,
        delivery_operation_state: None,
        message: None,
        response: resolved.clone(),
        comment: None,
    };
    let ack_round_trip: RespondToFeedbackResponse =
        serde_json::from_value(serde_json::to_value(&ack).unwrap()).unwrap();
    assert_eq!(
        ah_rest_api_contract::feedback_annotations_from_response(&ack_round_trip.response).unwrap(),
        returned
    );

    // Failure paths, with the same scaffolding plus one change each.
    let with_annotations = |annotations: serde_json::Value| RespondToFeedbackRequest {
        response: json!({ "selectedOptions": ["b"], "annotations": annotations }),
        comment: None,
    };
    // An anchor with no target cannot be sent at all.
    assert!(
        with_annotations(json!([{ "mark": { "kind": "pin", "at": { "x": 0.5, "y": 0.5 } } }]))
            .validate_for_feedback(FeedbackType::Options, Some(&options))
            .is_err()
    );
    // A composited bitmap is not an annotation kind.
    assert!(
        with_annotations(json!([{
            "attachmentId": "candidate-b",
            "mark": { "kind": "bitmap", "data": "data:image/png;base64,AAAA" }
        }]))
        .validate_for_feedback(FeedbackType::Options, Some(&options))
        .is_err()
    );
    // A location outside the attachment is refused.
    assert!(
        with_annotations(json!([{
            "attachmentId": "candidate-b",
            "mark": { "kind": "pin", "at": { "x": 1.2, "y": 0.5 } }
        }]))
        .validate_for_feedback(FeedbackType::Options, Some(&options))
        .is_err()
    );
    // A mark claiming a different candidate than the one it was drawn on.
    assert!(
        with_annotations(json!([{
            "attachmentId": "candidate-b",
            "optionId": "a",
            "mark": { "kind": "pin", "at": { "x": 0.5, "y": 0.5 } }
        }]))
        .resolve_annotations(Some(&request_attachments), Some(&options))
        .is_err()
    );
    // A target the request never offered.
    assert!(
        with_annotations(json!([{
            "attachmentId": "candidate-z",
            "mark": { "kind": "pin", "at": { "x": 0.5, "y": 0.5 } }
        }]))
        .resolve_annotations(Some(&request_attachments), Some(&options))
        .is_err()
    );
    // Two candidates cannot share an attachment id.
    let mut clashing = create.clone();
    clashing.options.as_mut().unwrap()[2].attachments.as_mut().unwrap()[0].id =
        Some("candidate-a".to_string());
    assert!(clashing.validate_contract().is_err());
}
