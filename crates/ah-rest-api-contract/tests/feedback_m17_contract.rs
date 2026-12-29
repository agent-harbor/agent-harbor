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
        derived: None,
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
            derived: None,
        },
    ];
    let context = json!({
        "workspace": "demo",
        "selection": { "file": "src/main.rs", "line": 42 }
    });
    let options = vec![sample_option("a"), sample_option("b")];

    let create_variants = [
        CreateFeedbackRequest {
            tags: Vec::new(),
            questions: None,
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
            reframes: None,
        },
        CreateFeedbackRequest {
            tags: Vec::new(),
            questions: None,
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
            reframes: None,
        },
        CreateFeedbackRequest {
            tags: Vec::new(),
            questions: None,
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
            reframes: None,
        },
        CreateFeedbackRequest {
            tags: Vec::new(),
            questions: None,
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
            reframes: None,
        },
        CreateFeedbackRequest {
            tags: Vec::new(),
            questions: None,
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
            reframes: None,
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
        tags: Vec::new(),
        questions: None,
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
        responded_by: None,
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
        exploration: None,
        reframes: None,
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
            derived: None,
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
        derived: None,
    }];
    let create = CreateFeedbackRequest {
        tags: Vec::new(),
        questions: None,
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
        reframes: None,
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
        tags: Vec::new(),
        questions: None,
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
        responded_by: None,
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
        exploration: None,
        reframes: None,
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

/// Append-only log for one test, in the system temp directory. Its path is in
/// every assertion message, so a failure names the file to open rather than
/// printing the payloads inline.
struct ContractLog {
    path: std::path::PathBuf,
}

impl ContractLog {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("ah-contract-{name}-{}.log", std::process::id()));
        std::fs::write(&path, "").expect("create log file");
        Self { path }
    }

    fn record(&self, line: impl AsRef<str>) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .expect("open log file");
        writeln!(file, "{}", line.as_ref()).expect("write log line");
    }

    fn hint(&self) -> String {
        format!("(log: {})", self.path.display())
    }
}

/// A derived attachment cannot be serialized without its disclaimer text, and
/// a payload carrying one without the other fails to deserialize.
///
/// The marker is `derived: { disclaimer }`, a single value: the Rust type has
/// no way to build the marker without the disclaimer, so every derived
/// attachment written to the wire carries the full text — including one whose
/// only sign of being derived is the `sourceCapture` it names, which is
/// derived by definition. Reading goes the other way: on an otherwise valid
/// attachment, the marker without a disclaimer (`true`, `{}`), a disclaimer
/// that is empty or reworded so that it drops a half, a disclaimer outside the
/// marker, and an unknown field beside it are all deserialization errors,
/// whether the attachment stands alone or sits on a request's option. The
/// published OpenAPI document offers exactly one disclaimer value. Fails if
/// the marker is a loose boolean a renderer may ignore.
///
/// @tag agent-question
/// @tag ah-rest-api-contract
/// @spec specs/Design-First-Product-Development.md
/// @spec specs/Agent-Feedback.md
#[test]
fn test_the_derived_marker_and_its_disclaimer_are_one_field_pair_on_the_wire() {
    use ah_rest_api_contract::{DERIVED_MOCKUP_DISCLAIMER, DerivedMockup, SourceCapture};

    let log = ContractLog::new("derived-marker-one-field-pair");

    // The disclaimer states both halves the specification requires.
    assert!(
        DERIVED_MOCKUP_DISCLAIMER.contains("visual mockup, not a rendering of your actual product"),
        "the disclaimer must say this is a mockup, not the product"
    );
    assert!(
        DERIVED_MOCKUP_DISCLAIMER.contains("artifacts of the mockup, not proposed changes"),
        "the disclaimer must say differences are mockup artifacts, not proposals"
    );

    // --- Writing: a derived attachment always carries its disclaimer. -----
    let marked = FeedbackAttachment {
        id: Some("mockup-checkout".to_string()),
        caption: Some("Proposed checkout".to_string()),
        derived: Some(DerivedMockup::new()),
        ..sample_attachment()
    };
    let wire = serde_json::to_value(&marked).expect("serialize");
    log.record(format!("marked={wire}"));
    assert_eq!(
        wire["derived"],
        json!({ "disclaimer": DERIVED_MOCKUP_DISCLAIMER }),
        "the marker is written with the full disclaimer {}",
        log.hint()
    );
    assert!(
        wire.get("disclaimer").is_none(),
        "no loose disclaimer {}",
        log.hint()
    );

    // An attachment that names the capture it was built from is derived by
    // definition: written with the marker although its author never set it.
    let from_capture = FeedbackAttachment {
        id: Some("mockup-settings".to_string()),
        source_capture: Some(SourceCapture {
            screen: "fixture-settings".to_string(),
            src: "assets/captures/fixture-settings.png".to_string(),
        }),
        ..sample_attachment()
    };
    assert_eq!(from_capture.derived, None);
    assert_eq!(from_capture.derived_mockup(), Some(DerivedMockup::new()));
    let capture_wire = serde_json::to_value(&from_capture).expect("serialize");
    log.record(format!("from_capture={capture_wire}"));
    assert_eq!(
        capture_wire["derived"]["disclaimer"],
        DERIVED_MOCKUP_DISCLAIMER,
        "a capture-derived mockup is written disclaimed {}",
        log.hint()
    );

    // ...and an ordinary attachment carries neither.
    let plain = serde_json::to_value(sample_attachment()).expect("serialize");
    assert!(plain.get("derived").is_none() && plain.get("disclaimer").is_none());

    // --- Reading: the pair is accepted only whole. ------------------------
    let read = |value: serde_json::Value| serde_json::from_value::<FeedbackAttachment>(value);
    let round_trip = read(wire.clone()).expect("the written marker reads back");
    assert_eq!(round_trip, marked);
    assert_eq!(
        round_trip.derived.map(|d| d.disclaimer()),
        Some(DERIVED_MOCKUP_DISCLAIMER)
    );
    let capture_read = read(json!({
        "type": "image",
        "src": "assets/mockup-settings.png",
        "sourceCapture": { "screen": "fixture-settings", "src": "assets/captures/fixture-settings.png" }
    }))
    .expect("a capture-derived mockup without the marker reads");
    assert_eq!(
        capture_read.derived,
        Some(DerivedMockup::new()),
        "reading a sourceCapture implies the marker {}",
        log.hint()
    );

    let base = json!({ "id": "mockup-checkout", "type": "image", "src": "assets/checkout.png" });
    let with = |patch: serde_json::Value| {
        let mut value = base.clone();
        for (key, field) in patch.as_object().expect("patch object") {
            value[key] = field.clone();
        }
        value
    };
    // The accepted case is the scaffolding every refusal below changes once.
    read(with(
        json!({ "derived": { "disclaimer": DERIVED_MOCKUP_DISCLAIMER } }),
    ))
    .expect("the whole pair reads");

    let reworded = "This is a visual mockup, not a rendering of your actual product.";
    let refused = [
        ("marker as a bare boolean", json!({ "derived": true })),
        ("marker without its disclaimer", json!({ "derived": {} })),
        (
            "empty disclaimer",
            json!({ "derived": { "disclaimer": "" } }),
        ),
        (
            "disclaimer missing its second half",
            json!({ "derived": { "disclaimer": reworded } }),
        ),
        (
            "an unknown field beside the disclaimer",
            json!({ "derived": { "disclaimer": DERIVED_MOCKUP_DISCLAIMER, "hidden": true } }),
        ),
        (
            "disclaimer without the marker",
            json!({ "disclaimer": DERIVED_MOCKUP_DISCLAIMER }),
        ),
        (
            "disclaimer beside the marker rather than in it",
            json!({ "derived": {}, "disclaimer": DERIVED_MOCKUP_DISCLAIMER }),
        ),
    ];
    for (label, patch) in refused {
        let payload = with(patch);
        let alone = read(payload.clone());
        log.record(format!("{label}: {payload} -> {alone:?}"));
        assert!(
            alone.is_err(),
            "{label}: an attachment must not deserialize {}",
            log.hint()
        );

        // The same attachment on a request's option is refused with the request.
        let request = serde_json::from_value::<CreateFeedbackRequest>(json!({
            "type": "options",
            "question": "Which checkout?",
            "options": [{ "id": "a", "label": "A", "attachments": [payload] }]
        }));
        assert!(
            request.is_err(),
            "{label}: the request must not deserialize {}",
            log.hint()
        );
    }

    // A reworded disclaimer is told the exact text to send.
    let message = read(with(json!({ "derived": { "disclaimer": reworded } })))
        .expect_err("refused")
        .to_string();
    assert!(
        message.contains(DERIVED_MOCKUP_DISCLAIMER),
        "the refusal names the disclaimer to send: {message} {}",
        log.hint()
    );

    // --- The request names the marker it calls for. -----------------------
    let request: CreateFeedbackRequest = serde_json::from_value(json!({
        "type": "options",
        "question": "Which checkout?",
        "options": [
            { "id": "a", "label": "A", "attachments": [base.clone()] },
            { "id": "b", "label": "B", "attachments": [with(json!({
                "id": "mockup-b",
                "derived": { "disclaimer": DERIVED_MOCKUP_DISCLAIMER }
            }))] }
        ]
    }))
    .expect("request reads");
    assert_eq!(request.derived_mockup(), Some(DerivedMockup::new()));
    let undisclaimed: CreateFeedbackRequest = serde_json::from_value(json!({
        "type": "question",
        "question": "Which checkout?",
        "attachments": [base.clone()]
    }))
    .expect("request reads");
    assert_eq!(undisclaimed.derived_mockup(), None);

    // --- The published contract offers exactly one disclaimer. ------------
    let openapi = serde_json::to_value(ah_rest_api_contract::openapi_schema()).expect("openapi");
    let schemas = &openapi["components"]["schemas"];
    assert_eq!(
        schemas["MockupDisclaimer"]["enum"],
        json!([DERIVED_MOCKUP_DISCLAIMER]),
        "{}",
        log.hint()
    );
    assert_eq!(
        schemas["DerivedMockup"]["required"],
        json!(["disclaimer"]),
        "{}",
        log.hint()
    );
    assert!(
        schemas["FeedbackAttachment"]["properties"]["derived"].is_object(),
        "{}",
        log.hint()
    );
}

/// A pending feedback request records which candidate answers are under
/// exploration and which session is exploring each.
///
/// The record is a field of the request itself (`exploration`), so it is read
/// back with the request — from `GET .../feedback/{fid}` — rather than
/// inferred from whichever sessions happen to be alive. The test builds the
/// pending variant-comparison request four directions are being explored for,
/// with the bound holding the fourth in the queue, and reads every answer's
/// session back off the wire. It then follows the same record through the
/// answer: the chosen direction is kept, the rest pruned, and the record still
/// names the session each pruned direction had although those sessions are
/// gone. Every refusal uses the same scaffolding plus one change: an exploring
/// answer that names no session (the implicit speculation this field exists to
/// replace), an answer that is not one of the request's options, a record on a
/// request that has no options, more exploring answers than the bound, a kept
/// answer while the request is still pending, a record that keeps a direction
/// the response excluded, an un-pruned direction, and an unknown field. Fails if
/// the speculation is implicit in which sessions happen to be running, which is
/// unreadable the moment one of them exits.
///
/// @tag fanout
/// @tag ah-rest-api-contract
/// @spec specs/Design-First-Product-Development.md
/// @spec specs/Agent-Feedback.md
#[test]
fn test_a_pending_request_carries_the_set_of_answers_being_explored() {
    use ah_rest_api_contract::{
        ExplorationState, ExploredAnswer, FeedbackExploration, MAX_SPECULATIVE_SESSIONS,
    };

    let log = ContractLog::new("pending-request-carries-exploration");
    let directions = ["solo", "team", "family", "enterprise"];
    let options: Vec<FeedbackOption> = directions.iter().map(|id| sample_option(id)).collect();
    let explored =
        |state_of: &dyn Fn(&str) -> (Option<String>, ExplorationState)| FeedbackExploration {
            max_concurrent: 3,
            answers: directions
                .iter()
                .map(|answer| {
                    let (session_id, state) = state_of(answer);
                    ExploredAnswer {
                        answer: answer.to_string(),
                        session_id,
                        state,
                        continuation_id: None,
                    }
                })
                .collect(),
        };
    // Three exploring under a bound of three; the fourth waits for a slot.
    let pending = explored(&|answer| match answer {
        "enterprise" => (None, ExplorationState::Queued),
        other => (Some(format!("ses-{other}")), ExplorationState::Exploring),
    });

    let request = FeedbackResponse {
        tags: Vec::new(),
        questions: None,
        id: "fb-speculate".to_string(),
        task_id: "task-1".to_string(),
        session_id: None,
        feedback_type: FeedbackType::Options,
        question: "Who is this product for?".to_string(),
        options: Some(options.clone()),
        attachments: None,
        context: None,
        content_dir: None,
        status: FeedbackStatus::Pending,
        delivery_operation_id: None,
        delivery_operation_state: None,
        response: None,
        comment: None,
        responded_by: None,
        timeout: None,
        created_at: "2026-10-09T12:00:00Z".to_string(),
        updated_at: "2026-10-09T12:00:05Z".to_string(),
        expires_at: None,
        links: ah_rest_api_contract::FeedbackLinks {
            self_link: "/api/v1/tasks/task-1/feedback/fb-speculate".to_string(),
            respond: "/api/v1/tasks/task-1/feedback/fb-speculate/respond".to_string(),
            content: None,
        },
        origin: None,
        delivery: None,
        exploration: Some(pending.clone()),
        reframes: None,
    };

    // --- The wire carries every answer and the session exploring it. -------
    let wire = serde_json::to_value(&request).expect("serialize the pending request");
    log.record(format!("pending={wire}"));
    assert_eq!(
        wire["exploration"],
        json!({
            "maxConcurrent": 3,
            "answers": [
                { "answer": "solo", "sessionId": "ses-solo", "state": "exploring" },
                { "answer": "team", "sessionId": "ses-team", "state": "exploring" },
                { "answer": "family", "sessionId": "ses-family", "state": "exploring" },
                { "answer": "enterprise", "state": "queued" }
            ]
        }),
        "the exploration is part of the request a reader GETs {}",
        log.hint()
    );
    let read: FeedbackResponse = serde_json::from_value(wire).expect("deserialize");
    assert_eq!(read, request);
    let exploration = read.exploration.as_ref().expect("the request carries its exploration");
    exploration
        .validate_for_request(
            read.feedback_type,
            read.options.as_deref(),
            read.status,
            read.response.as_ref(),
        )
        .expect("a pending exploration of the request's own options is valid");
    for answer in ["solo", "team", "family"] {
        assert_eq!(
            exploration.session_for(answer),
            Some(format!("ses-{answer}").as_str()),
            "{}",
            log.hint()
        );
    }
    assert_eq!(exploration.session_for("enterprise"), None);
    assert_eq!(exploration.in_state(ExplorationState::Queued).count(), 1);

    // --- After the answer: kept and pruned, sessions still named. ----------
    // The kept direction's research continues in a session of its own, under
    // the narrowed brief, and the record names it beside the explorer.
    let mut answered = explored(&|answer| match answer {
        "team" => (Some("ses-team".to_string()), ExplorationState::Kept),
        "enterprise" => (None, ExplorationState::Pruned),
        other => (Some(format!("ses-{other}")), ExplorationState::Pruned),
    });
    answered.answers[1].continuation_id = Some("ses-team-narrowed".to_string());
    assert_eq!(
        serde_json::to_value(&answered.answers[1]).unwrap(),
        json!({
            "answer": "team",
            "sessionId": "ses-team",
            "state": "kept",
            "continuationId": "ses-team-narrowed"
        }),
        "{}",
        log.hint()
    );
    let response = json!({ "selectedOptions": ["team"] });
    answered
        .validate_for_request(
            FeedbackType::Options,
            Some(&options),
            FeedbackStatus::Answered,
            Some(&response),
        )
        .expect("the answer keeps the chosen direction and prunes the rest");
    answered.validate_successor_of(&pending).expect("pruning follows exploring");
    assert_eq!(
        answered.session_for("solo"),
        Some("ses-solo"),
        "a pruned direction still names the session that explored it {}",
        log.hint()
    );

    // --- Refusals: the accepted record plus one change each. ---------------
    let refuse = |label: &str, result: Result<(), String>, needle: &str| {
        let error = result.expect_err(label);
        log.record(format!("{label}: {error}"));
        assert!(
            error.contains(needle),
            "{label}: expected a refusal naming '{needle}', got '{error}' {}",
            log.hint()
        );
    };
    let pending_check = |record: &FeedbackExploration| {
        record.validate_for_request(
            FeedbackType::Options,
            Some(&options),
            FeedbackStatus::Pending,
            None,
        )
    };

    let mut implicit = pending.clone();
    implicit.answers[0].session_id = None;
    refuse(
        "an exploring answer without its session",
        pending_check(&implicit),
        "names no session",
    );

    let mut stranger = pending.clone();
    stranger.answers[1].answer = "pets".to_string();
    refuse(
        "an answer that is not an option",
        pending_check(&stranger),
        "not one of the request's options",
    );

    refuse(
        "a request without options",
        pending.validate_for_request(FeedbackType::Question, None, FeedbackStatus::Pending, None),
        "only an options request",
    );

    let mut unbounded = pending.clone();
    unbounded.answers[3] = ExploredAnswer {
        answer: "enterprise".to_string(),
        session_id: Some("ses-enterprise".to_string()),
        state: ExplorationState::Exploring,
        continuation_id: None,
    };
    refuse(
        "more exploring than the bound",
        pending_check(&unbounded),
        "above the bound",
    );
    let mut zero_bound = pending.clone();
    zero_bound.max_concurrent = 0;
    refuse("a zero bound", pending_check(&zero_bound), "maxConcurrent");
    let mut huge_bound = pending.clone();
    huge_bound.max_concurrent = MAX_SPECULATIVE_SESSIONS + 1;
    refuse(
        "an unbounded bound",
        pending_check(&huge_bound),
        "maxConcurrent",
    );

    refuse(
        "a kept answer before the answer arrived",
        pending_check(&answered),
        "has not been answered",
    );

    let mut kept_excluded = answered.clone();
    kept_excluded.answers[0].state = ExplorationState::Kept;
    refuse(
        "keeping a direction the response excluded",
        kept_excluded.validate_for_request(
            FeedbackType::Options,
            Some(&options),
            FeedbackStatus::Answered,
            Some(&response),
        ),
        "excluded it",
    );
    refuse(
        "a still-exploring record on an answered request",
        pending.validate_for_request(
            FeedbackType::Options,
            Some(&options),
            FeedbackStatus::Answered,
            Some(&response),
        ),
        "after the request was answered",
    );

    let mut continued_pruned = answered.clone();
    continued_pruned.answers[0].continuation_id = Some("ses-solo-narrowed".to_string());
    refuse(
        "continuing a pruned direction",
        continued_pruned.validate_shape(),
        "only a kept answer",
    );

    let mut revived = answered.clone();
    revived.answers[0].state = ExplorationState::Exploring;
    refuse(
        "reviving a pruned direction",
        revived.validate_successor_of(&answered),
        "pruning is final",
    );
    let mut forgotten = pending.clone();
    forgotten.answers.remove(0);
    refuse(
        "dropping an explored answer",
        forgotten.validate_successor_of(&pending),
        "can only add answers",
    );

    let mut extra = serde_json::to_value(&pending).expect("serialize");
    extra["answers"][0]["note"] = json!("free text");
    assert!(
        serde_json::from_value::<FeedbackExploration>(extra).is_err(),
        "an unknown field is refused rather than ignored {}",
        log.hint()
    );

    // --- The published contract carries the field. -------------------------
    let openapi = serde_json::to_value(ah_rest_api_contract::openapi_schema()).expect("openapi");
    let schemas = &openapi["components"]["schemas"];
    assert!(
        schemas["FeedbackResponse"]["properties"]["exploration"].is_object(),
        "{}",
        log.hint()
    );
    assert_eq!(
        schemas["ExplorationState"]["enum"],
        json!(["queued", "exploring", "kept", "pruned"]),
        "{}",
        log.hint()
    );
}

/// A create request names the session that asks it: one without `sessionId`,
/// or with a blank one, fails the contract with a refusal naming the field,
/// while its body alone is valid; the published schema lists `sessionId` as
/// required and as a plain string. Fails if a request that no session owns
/// can pass the contract the server applies to `POST .../feedback`.
///
/// @tag agent-question
/// @spec specs/REST-Service/API.md
#[test]
fn feedback_create_requires_the_asking_session() {
    for body in [
        json!({ "type": "question", "question": "Ship it?" }),
        json!({ "type": "question", "question": "Ship it?", "sessionId": null }),
        json!({ "type": "question", "question": "Ship it?", "sessionId": "  " }),
    ] {
        let request: CreateFeedbackRequest =
            serde_json::from_value(body.clone()).expect("the request reads");
        assert_eq!(request.named_session(), None, "{body}");
        let refusal = request.validate_contract().expect_err("no session is refused");
        assert_eq!(refusal, ah_rest_api_contract::FEEDBACK_SESSION_REQUIRED);
        assert!(refusal.contains("sessionId"), "{refusal}");
        request.validate_body().expect("the body itself is valid");
    }

    let request: CreateFeedbackRequest = serde_json::from_value(json!({
        "type": "question",
        "question": "Ship it?",
        "sessionId": "session-1"
    }))
    .expect("the request reads");
    assert_eq!(request.named_session(), Some("session-1"));
    request.validate_contract().expect("a request naming its session is valid");

    let openapi = serde_json::to_value(ah_rest_api_contract::openapi_schema()).expect("openapi");
    let schema = &openapi["components"]["schemas"]["CreateFeedbackRequest"];
    assert_eq!(schema["required"], json!(["sessionId"]), "{schema}");
    assert_eq!(
        schema["properties"]["sessionId"]["type"], "string",
        "{schema}"
    );
}

/// A create body whose tags break the tag rules (`specs/Agent-Feedback.md`
/// § Tags, AFB-REQ8) fails the contract the server applies to
/// `POST .../feedback`: a format character (a bidi override, a zero-width
/// space, the byte-order mark), a line or paragraph separator, a control
/// character, and a `#` after whitespace. Fails if any of them passes, or if
/// a printable tag is refused (the negative control).
///
/// @tag agent-question
/// @spec specs/Agent-Feedback.md#tags
#[test]
fn feedback_create_refuses_tags_with_invisible_or_separator_characters() {
    let body = |tag: &str| -> CreateFeedbackRequest {
        serde_json::from_value(json!({
            "type": "question",
            "question": "Ship it?",
            "sessionId": "session-1",
            "tags": ["ok", tag],
        }))
        .expect("the request reads")
    };
    for (tag, why) in [
        ("rel\u{202E}etag", "U+202E"),
        ("rel\u{2066}ease", "U+2066"),
        ("bi\u{200B}os", "U+200B"),
        ("\u{FEFF}x\u{FEFF}y", "U+FEFF"),
        ("two\u{2028}lines", "U+2028"),
        ("two\u{2029}paras", "U+2029"),
        ("bell\u{7}", "U+0007"),
        ("a #b", "after whitespace"),
    ] {
        let refusal = body(tag).validate_contract().expect_err(tag);
        assert!(refusal.contains(why), "{tag:?}: {refusal}");
    }
    body("sitting-at:workstation")
        .validate_contract()
        .expect("a printable tag is valid");
    body("c#").validate_contract().expect("`#` not after whitespace is valid");
}
