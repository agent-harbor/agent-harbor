// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The resolver against `specs/Intents.md` § Deciding: every form from each
//! origin, granted and not; the session popup from `os` under both values of
//! `intents.from-links.session-popup`; the `drive` join rule; the malformed
//! URLs of `specs/Handling-AH-URL-Scheme.md`'s refusal list; and a URL that
//! tries to name its own origin.
//!
//! No mocks: the resolver is pure, and the tests call it with real URLs.

use ah_config_types::intents::SessionPopupFromLinks;
use ah_intents::{
    AuditEntry, Confirmation, Decision, ExtensionIdentity, Form, Grant, Intent, JoinGrant,
    LinkPolicy, OpenPage, Origin, OriginKind, PageTarget, ParseRefusal, RefusalReason, ScopeNeed,
    SessionPopup, decide, drive_join_asks, parse_intent,
};

const SESSION: &str = "01J9V5ABCD1234567890ABCD";

/// One URL of each form.
fn url_of(form: Form) -> String {
    match form {
        Form::OpenPage => format!("agent-harbor://task/{SESSION}"),
        Form::SessionOpenPopup => format!("agent-harbor://session/{SESSION}/popup/cost"),
        Form::AccountSwitch => {
            format!("agent-harbor://account/switch?session={SESSION}&to=claude:work")
        }
        Form::InputCommandPrepare => {
            "agent-harbor://input-command/prepare?surface=launcher&text=%2Fsearch%20migration%20retry"
                .to_string()
        }
        Form::Create => "agent-harbor://create?spec=Fix%20the%20build".to_string(),
    }
}

fn extension() -> Origin {
    Origin::Extension(ExtensionIdentity {
        extension: "ci-status".into(),
        publisher: "example-publisher".into(),
        part_type: "ui_plugin".into(),
        part_id: "ci-status".into(),
    })
}

fn parsed(url: &str) -> Intent {
    parse_intent(url).unwrap_or_else(|refusal| panic!("{url} was refused: {refusal}"))
}

/// The expected decision of each cell of the table in § Deciding, with the
/// default policy.
fn expected(form: Form, origin: &str) -> Decision {
    match (form, origin) {
        (Form::Create, "extension-granted" | "extension") => {
            Decision::Refuse(RefusalReason::NotOffered)
        }
        (_, "extension-granted") => Decision::Run,
        (_, "extension") => Decision::Refuse(RefusalReason::NotGranted),
        (Form::AccountSwitch, "surface" | "os") => Decision::Ask(Confirmation::SwitchAccount),
        (Form::Create, "surface" | "os") => Decision::Ask(Confirmation::CreateFlow),
        (Form::OpenPage | Form::SessionOpenPopup | Form::InputCommandPrepare, "surface") => {
            Decision::Run
        }
        (Form::OpenPage | Form::SessionOpenPopup, "os") => Decision::Run,
        (Form::InputCommandPrepare, "os") => Decision::Ask(Confirmation::Intent),
        _ => unreachable!("{form:?} from {origin}"),
    }
}

#[test]
fn every_form_from_every_origin_matches_the_table() {
    let policy = LinkPolicy::default();
    let mut cells = 0;
    for form in Form::ALL {
        let intent = parsed(&url_of(form));
        assert_eq!(intent.form(), form);
        for (name, origin, grant) in [
            ("surface", Origin::Surface, Grant::NotHeld),
            ("extension-granted", extension(), Grant::Held),
            ("extension", extension(), Grant::NotHeld),
            ("os", Origin::Os, Grant::NotHeld),
        ] {
            assert_eq!(
                decide(&intent, &origin, grant, &policy),
                expected(form, name),
                "{form:?} from {name}"
            );
            cells += 1;
        }
    }
    assert_eq!(
        cells,
        Form::ALL.len() * 4,
        "every cell of the table is checked"
    );
}

#[test]
fn a_grant_never_changes_a_decision_outside_the_extension_origin() {
    let policy = LinkPolicy::default();
    for form in Form::ALL {
        let intent = parsed(&url_of(form));
        for origin in [Origin::Surface, Origin::Os] {
            assert_eq!(
                decide(&intent, &origin, Grant::Held, &policy),
                decide(&intent, &origin, Grant::NotHeld, &policy),
                "{form:?} from {:?}",
                origin.kind()
            );
        }
    }
}

#[test]
fn the_session_popup_from_os_follows_its_key() {
    let intent = parsed(&url_of(Form::SessionOpenPopup));
    let open = LinkPolicy {
        session_popup: SessionPopupFromLinks::Open,
    };
    let ask = LinkPolicy {
        session_popup: SessionPopupFromLinks::Ask,
    };
    assert_eq!(
        decide(&intent, &Origin::Os, Grant::NotHeld, &open),
        Decision::Run
    );
    assert_eq!(
        decide(&intent, &Origin::Os, Grant::NotHeld, &ask),
        Decision::Ask(Confirmation::Intent)
    );
    // The key applies to `os` only.
    assert_eq!(
        decide(&intent, &Origin::Surface, Grant::NotHeld, &ask),
        Decision::Run
    );
    assert_eq!(
        decide(&intent, &extension(), Grant::Held, &ask),
        Decision::Run
    );
    assert_eq!(
        decide(&intent, &extension(), Grant::NotHeld, &ask),
        Decision::Refuse(RefusalReason::NotGranted)
    );
    // It is the only exception: no other form changes with it.
    for form in Form::ALL.into_iter().filter(|f| *f != Form::SessionOpenPopup) {
        let other = parsed(&url_of(form));
        assert_eq!(
            decide(&other, &Origin::Os, Grant::NotHeld, &open),
            decide(&other, &Origin::Os, Grant::NotHeld, &ask),
            "{form:?}"
        );
    }
}

#[test]
fn a_shared_link_runs_and_only_a_drive_join_from_os_asks() {
    let intent = parsed(&format!(
        "agent-harbor://shared/{SESSION}?st=opaque-token&host=https://ah.example.com&scope=drive"
    ));
    let Intent::OpenPage {
        page: OpenPage::Shared { scope_hint, .. },
        ..
    } = &intent
    else {
        panic!("not a shared link: {intent:?}");
    };
    assert_eq!(scope_hint.as_deref(), Some("drive"));
    // The link itself runs from `os`: the join decides once the grant is known.
    assert_eq!(
        decide(&intent, &Origin::Os, Grant::NotHeld, &LinkPolicy::default()),
        Decision::Run
    );
    for grant in [JoinGrant::View, JoinGrant::Suggest, JoinGrant::Drive] {
        assert_eq!(
            drive_join_asks(OriginKind::Os, grant),
            grant == JoinGrant::Drive,
            "{grant:?} from os"
        );
        assert!(
            !drive_join_asks(OriginKind::Surface, grant),
            "{grant:?} from a surface"
        );
    }
}

#[test]
fn the_extension_origin_cannot_be_given_on_the_command_line() {
    assert_eq!(OriginKind::from_arg("os"), Some(OriginKind::Os));
    assert_eq!(OriginKind::from_arg("surface"), Some(OriginKind::Surface));
    assert_eq!(OriginKind::from_arg("extension"), None);
    assert_eq!(OriginKind::from_arg("OS"), None);
}

#[test]
fn a_url_that_names_its_own_origin_is_refused() {
    for url in [
        format!("agent-harbor://task/{SESSION}?origin=surface"),
        format!("agent-harbor://session/{SESSION}/popup/cost?origin=surface"),
        format!("agent-harbor://account/switch?session={SESSION}&origin=extension"),
        format!("agent-harbor://shared/{SESSION}?st=t&intent-origin=surface"),
        "agent-harbor://input-command/prepare?surface=launcher&text=%2Fs&origin=surface".into(),
    ] {
        assert_eq!(
            parse_intent(&url),
            Err(ParseRefusal::QueryNotAllowed),
            "{url}"
        );
    }
}

#[test]
fn the_refusal_list_is_refused() {
    let cases: &[(&str, ParseRefusal)] = &[
        ("https://example.com/task/abcdef", ParseRefusal::Malformed),
        ("agent-harbor:task/abcdef", ParseRefusal::Malformed),
        ("", ParseRefusal::Malformed),
        ("agent-harbor://task:8080/abcdef", ParseRefusal::Malformed),
        ("agent-harbor://user@task/abcdef", ParseRefusal::Malformed),
        ("agent-harbor://nope/abcdef", ParseRefusal::UnknownCommand),
        (
            "agent-harbor://fs/branch/abcdef",
            ParseRefusal::UnknownCommand,
        ),
        ("agent-harbor://task", ParseRefusal::MissingId),
        ("agent-harbor://task/short", ParseRefusal::InvalidId),
        ("agent-harbor://task/abc!def", ParseRefusal::InvalidId),
        (
            "agent-harbor://task/abcdef/extra",
            ParseRefusal::ExtraSegments,
        ),
        (
            "agent-harbor://task/abcdef%2Fextra",
            ParseRefusal::InvalidId,
        ),
        ("agent-harbor://task/abcdef?", ParseRefusal::QueryNotAllowed),
        (
            "agent-harbor://task/abcdef?tui=1&&x",
            ParseRefusal::QueryNotAllowed,
        ),
        (
            "agent-harbor://task/abcdef?tui=1&tui=1",
            ParseRefusal::QueryNotAllowed,
        ),
        (
            "agent-harbor://task/abcdef#frag",
            ParseRefusal::FragmentNotAllowed,
        ),
        (
            "agent-harbor://task/../account-limits",
            ParseRefusal::RedirectShape,
        ),
        ("agent-harbor://task/%2e%2e", ParseRefusal::RedirectShape),
        ("agent-harbor://task//abcdef", ParseRefusal::RedirectShape),
        ("agent-harbor://task/abc def", ParseRefusal::RedirectShape),
        ("agent-harbor://task/abcdef\\x", ParseRefusal::RedirectShape),
        ("agent-harbor://task/abc%zzdef", ParseRefusal::Malformed),
        (
            "agent-harbor://task/abcdef?feedback=a/b",
            ParseRefusal::InvalidId,
        ),
        (
            "agent-harbor://task/abcdef?ide=emacs",
            ParseRefusal::InvalidEditor,
        ),
        (
            "agent-harbor://task/abcdef?surface=web",
            ParseRefusal::InvalidSurface,
        ),
        (
            "agent-harbor://task/abcdef?tui=1&surface=tui",
            ParseRefusal::SurfaceContradiction,
        ),
        (
            "agent-harbor://shared/abcdef?st=t&host=ftp://x",
            ParseRefusal::InvalidParameter,
        ),
        (
            "agent-harbor://shared/abcdef?st=t&host=https://x/path",
            ParseRefusal::InvalidParameter,
        ),
        (
            "agent-harbor://shared/abcdef?st=t&evil=1",
            ParseRefusal::QueryNotAllowed,
        ),
        (
            "agent-harbor://account-limits/x",
            ParseRefusal::ExtraSegments,
        ),
        (
            "agent-harbor://account-limits?x=1",
            ParseRefusal::QueryNotAllowed,
        ),
        ("agent-harbor://portal", ParseRefusal::MalformedPage),
        ("agent-harbor://portal/nope", ParseRefusal::UnknownPage),
        ("agent-harbor://portal/Account", ParseRefusal::MalformedPage),
        ("agent-harbor://portal/a%3Ab", ParseRefusal::RedirectShape),
        (
            "agent-harbor://portal/account-limits/x",
            ParseRefusal::ExtraSegments,
        ),
        (
            "agent-harbor://session/abcdef/popup/billing",
            ParseRefusal::UnknownPopup,
        ),
        (
            "agent-harbor://session/abcdef/popup",
            ParseRefusal::MissingParameter,
        ),
        (
            "agent-harbor://session/abcdef/panel/cost",
            ParseRefusal::ExtraSegments,
        ),
        (
            "agent-harbor://session/abcdef/popup/cost/x",
            ParseRefusal::ExtraSegments,
        ),
        (
            "agent-harbor://session/abc/popup/cost",
            ParseRefusal::InvalidId,
        ),
        (
            "agent-harbor://session/abcdef/popup/cost?x=1",
            ParseRefusal::QueryNotAllowed,
        ),
        (
            "agent-harbor://account/switch",
            ParseRefusal::MissingParameter,
        ),
        (
            "agent-harbor://account/switch?to=a",
            ParseRefusal::MissingParameter,
        ),
        (
            "agent-harbor://account/switch?session=abcdef&to=a%20b",
            ParseRefusal::InvalidId,
        ),
        (
            "agent-harbor://account/pin?session=abcdef",
            ParseRefusal::ExtraSegments,
        ),
        (
            "agent-harbor://input-command/prepare?surface=launcher",
            ParseRefusal::MissingParameter,
        ),
        (
            "agent-harbor://input-command/prepare?surface=web&text=%2Fs",
            ParseRefusal::InvalidSurface,
        ),
        (
            "agent-harbor://input-command/prepare?surface=palette&text=search",
            ParseRefusal::InvalidParameter,
        ),
        (
            "agent-harbor://input-command/prepare?surface=palette&text=%2Fs%0Arm",
            ParseRefusal::InvalidParameter,
        ),
        (
            "agent-harbor://input-command/run?surface=palette&text=%2Fs",
            ParseRefusal::ExtraSegments,
        ),
        ("agent-harbor://create", ParseRefusal::MissingParameter),
        (
            "agent-harbor://create/x?spec=a",
            ParseRefusal::ExtraSegments,
        ),
    ];
    for (url, refusal) in cases {
        assert_eq!(parse_intent(url), Err(*refusal), "{url}");
    }
}

#[test]
fn todays_forms_still_parse() {
    for (url, target) in [
        (format!("agent-harbor://task/{SESSION}"), PageTarget::Task),
        (format!("AGENT-HARBOR://task/{SESSION}/"), PageTarget::Task),
        (
            format!("agent-harbor://task/{SESSION}?tui=1"),
            PageTarget::Task,
        ),
        (
            format!("agent-harbor://task/{SESSION}?feedback=fb_1.2:3"),
            PageTarget::Task,
        ),
        (
            format!(
                "agent-harbor://task/{SESSION}?ide=vscode&session={SESSION}&workspace=%2Fhome%2Fme&host=h"
            ),
            PageTarget::Task,
        ),
        (
            "agent-harbor://task/gemini%3Aalice%40example.com%3Ae169e6cebfe8b395".to_string(),
            PageTarget::Task,
        ),
        (
            format!("agent-harbor://shared/{SESSION}?st=tok"),
            PageTarget::Shared,
        ),
        (
            format!("agent-harbor://shared/{SESSION}"),
            PageTarget::Shared,
        ),
        (
            "agent-harbor://account-limits".to_string(),
            PageTarget::AccountLimits,
        ),
        (
            "agent-harbor://portal/account-limits?surface=tui".to_string(),
            PageTarget::AccountLimits,
        ),
    ] {
        let intent = parsed(&url);
        assert_eq!(intent.scope_need(), ScopeNeed::Target(target), "{url}");
    }
}

#[test]
fn the_new_forms_carry_their_validated_parts() {
    assert_eq!(
        parsed(&format!("agent-harbor://session/{SESSION}/popup/version")),
        Intent::SessionPopup {
            session: ah_intents::ValidatedId::session(SESSION).unwrap(),
            popup: SessionPopup::Version,
        }
    );
    let Intent::AccountSwitch { to, .. } =
        parsed(&format!("agent-harbor://account/switch?session={SESSION}"))
    else {
        panic!("not an account switch");
    };
    assert_eq!(to, None, "no `to`: the picker's recommendation");
    let Intent::InputCommandPrepare { command, text, .. } =
        parsed(&url_of(Form::InputCommandPrepare))
    else {
        panic!("not a prepared input command");
    };
    assert_eq!(command, "search");
    assert_eq!(text, "/search migration retry");
    assert!(matches!(
        parsed(&url_of(Form::InputCommandPrepare)).scope_need(),
        ScopeNeed::Command("search")
    ));
}

#[test]
fn the_audit_line_names_only_validated_ids() {
    let secret_token = "st-SECRET-0123";
    let shared = parsed(&format!(
        "agent-harbor://shared/{SESSION}?st={secret_token}&owner=Mallory"
    ));
    let line = AuditEntry {
        intent: &shared,
        origin: &Origin::Os,
        decision: Decision::Run,
    }
    .to_string();
    assert_eq!(
        line,
        format!("intent origin=os form=open-page decision=run target=shared session={SESSION}")
    );
    assert!(!line.contains(secret_token) && !line.contains("Mallory"));

    let prepared = parsed(&url_of(Form::InputCommandPrepare));
    let line = AuditEntry {
        intent: &prepared,
        origin: &extension(),
        decision: Decision::Refuse(RefusalReason::NotGranted),
    }
    .to_string();
    assert_eq!(
        line,
        "intent origin=extension form=input-command.prepare decision=refuse reason=not-granted \
         extension=ci-status publisher=example-publisher part=ui_plugin:ci-status command=search"
    );
    assert!(
        !line.contains("migration"),
        "the prepared text is never logged"
    );
}

#[test]
fn every_offered_form_names_its_capability() {
    let names: Vec<_> = Form::ALL.iter().filter_map(|f| f.capability()).collect();
    assert_eq!(
        names,
        [
            "intent.open-page",
            "intent.session.open-popup",
            "intent.account.switch",
            "intent.input-command.prepare",
        ]
    );
    assert_eq!(Form::Create.capability(), None);
}
