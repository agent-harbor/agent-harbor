// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Activity TUI **Share popup** test (Session-Sharing **M12**,
//! `Agent-Activity-TUI-PRD.md` §"Share Popup").
//!
//! `test_tui_share_session_opens_popup_and_mints` drives the real
//! `AgentSessionViewModel`: the `share-session` operation (default `Ctrl+Alt+S`)
//! opens the Share popup in the Agent Activity view; selecting a mode / scope /
//! TTL and activating Copy mints via the M6 `POST /sessions/{id}/shares`
//! endpoint (through the `SessionShareApi` seam) and places the server-resolved
//! permalink on the clipboard.
//!
//! @tag session-sharing tui

use std::sync::{Arc, Mutex};

use ah_rest_api_contract::sharing::{
    MintShareRequest, MintShareResponse, ShareGrant, ShareListResponse, ShareMode, ShareScope,
    visibility_preview,
};
use ah_tui::agent_session_loop::dispatch_share_intent;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::{AgentSessionMsg, AgentSessionViewModel, FocusArea};
use ah_tui::view_model::share_modal::{
    ClipboardWriter, SessionShareApi, ShareField, ShareModalIntent, share_copy_link,
};
use async_trait::async_trait;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn mk_key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::empty())
}

fn settings() -> ah_tui::settings::Settings {
    use ah_tui::settings::{KeyBinding, KeymapConfig};
    let mut keymap = KeymapConfig::default();
    let to_matcher = |s: &str| KeyBinding::from_string(s).unwrap().to_matcher().unwrap();
    // The default already binds share-session to Ctrl+Alt+S; make it explicit.
    keymap.share_session = Some(vec![to_matcher("Ctrl+Alt+S")]);
    ah_tui::settings::Settings {
        keymap: Some(keymap),
        ..Default::default()
    }
}

/// A fake [`SessionShareApi`] recording the mint requests it received and
/// returning a synthetic permalink under a configured origin (the M5-resolved
/// origin the server would produce).
#[derive(Default, Clone)]
struct FakeShareApi {
    origin: String,
    minted: Arc<Mutex<Vec<(String, MintShareRequest)>>>,
}

#[async_trait]
impl SessionShareApi for FakeShareApi {
    async fn create_session_share(
        &self,
        session_id: &str,
        req: &MintShareRequest,
    ) -> Result<MintShareResponse, String> {
        self.minted.lock().unwrap().push((session_id.to_string(), req.clone()));
        let token = "tok-abc".to_string();
        let grant = ShareGrant {
            id: "grant-1".to_string(),
            session_id: session_id.to_string(),
            tenant_id: "t".to_string(),
            created_by: None,
            mode: req.mode,
            scope: req.scope,
            expires_at: req.expires_at,
            revoked_at: None,
            max_drivers: None,
            approval_policy: None,
            created_at: 1,
        };
        Ok(MintShareResponse {
            grant,
            token: token.clone(),
            permalink: format!("{}/s/{}?st={}", self.origin, session_id, token),
            preview: visibility_preview(req.scope),
        })
    }

    async fn list_session_shares(&self, _session_id: &str) -> Result<ShareListResponse, String> {
        Ok(ShareListResponse { shares: Vec::new() })
    }

    async fn revoke_session_share(&self, _session_id: &str, _grant_id: &str) -> Result<(), String> {
        Ok(())
    }
}

#[tokio::test]
async fn test_tui_share_session_opens_popup_and_mints() {
    // Build the Agent Activity view model watching a session, focused on the
    // timeline (where ACTIVITY_STREAM_MODE / share-session is resolvable).
    let mut vm = AgentSessionViewModel::new(
        "demo/session".to_string(),
        Vec::new(),
        24,
        settings(),
        None,
        Theme::default(),
    );
    vm.set_session_id("sess-tui-1");
    vm.set_focus_area(FocusArea::Timeline);

    // Pressing Ctrl+Alt+S opens the Share popup in the Agent Activity view.
    let open_msg = vm.handle_key_with_minor_modes(KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ));
    assert_eq!(open_msg, Some(AgentSessionMsg::RedrawRequested));
    assert!(
        vm.share_modal().is_some(),
        "share-session must open the Share popup in the Agent Activity view"
    );

    // Select a mode/scope/TTL: cycle the TTL to 7 days, then navigate to Copy.
    // Focus order is Mode -> Scope -> Ttl -> Copy -> Manage.
    assert_eq!(
        vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab)),
        Some(AgentSessionMsg::RedrawRequested)
    ); // -> Scope
    assert_eq!(
        vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab)),
        Some(AgentSessionMsg::RedrawRequested)
    ); // -> Ttl
    // Cycle TTL forward (24h -> 7d).
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Right));
    assert_eq!(
        vm.share_modal().unwrap().ttl(),
        ah_tui::view_model::share_modal::ShareTtl::SevenDays
    );
    // Move to Copy and activate → the popup asks the loop to mint + copy.
    assert_eq!(
        vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab)),
        Some(AgentSessionMsg::RedrawRequested)
    ); // -> Copy
    assert_eq!(vm.share_modal().unwrap().focus(), ShareField::Copy);

    let copy_msg = vm.handle_key_with_minor_modes(mk_key(KeyCode::Enter));
    assert_eq!(
        copy_msg,
        Some(AgentSessionMsg::ShareIntent(
            ShareModalIntent::CopyRequested
        ))
    );

    // Perform the mint + clipboard yank exactly as the loop would, through the
    // production `share_copy_link` helper (backed here by a fake API + a
    // capturing clipboard writer).
    let api = FakeShareApi {
        origin: "https://ah.example.com".to_string(),
        ..Default::default()
    };
    let clipboard: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let clip = clipboard.clone();
    let writer = move |s: &str| clip.lock().unwrap().push(s.to_string());

    let modal = vm.share_modal_mut().expect("popup open");
    let permalink = share_copy_link(modal, &api, &writer, 1_000).await.expect("mint");

    // The mint POSTed to the shares endpoint for this session, with the selected
    // mode + a 7-day TTL (expires_at in the future).
    let minted = api.minted.lock().unwrap();
    assert_eq!(
        minted.len(),
        1,
        "Copy must mint via POST /sessions/{{id}}/shares"
    );
    assert_eq!(minted[0].0, "sess-tui-1");
    assert_eq!(minted[0].1.mode, ShareMode::View);
    assert_eq!(minted[0].1.scope, ShareScope::OrgMembers);
    assert_eq!(minted[0].1.expires_at, Some(1_000 + 7 * 24 * 60 * 60));

    // The server-resolved permalink is on the clipboard.
    assert_eq!(permalink, "https://ah.example.com/s/sess-tui-1?st=tok-abc");
    assert_eq!(
        clipboard.lock().unwrap().as_slice(),
        std::slice::from_ref(&permalink)
    );
    assert_eq!(
        vm.share_modal().unwrap().last_permalink(),
        Some(permalink.as_str())
    );
    // The footer "shared" badge is now active.
    assert!(vm.share_modal().unwrap().is_shared());
}

/// Loop-level proof (Session-Sharing M12): the agent-activity loop's live Share
/// dispatch (`dispatch_share_intent` — the exact function the `ShareIntent` arm
/// calls) mints via the injected `SessionShareApi`, writes the permalink back
/// into the popup, AND yanks it to the clipboard. This exercises the real arm
/// body (not just the view-model helper) with a fake API + capturing clipboard,
/// closing the gap where the running binary only logged the intent.
#[test]
fn test_share_intent_dispatch_mints_and_copies_through_loop_arm() {
    // Open the Share popup through the real view model + key sequence, exactly
    // as the running loop would before it emits the `ShareIntent`.
    let mut vm = AgentSessionViewModel::new(
        "demo/session".to_string(),
        Vec::new(),
        24,
        settings(),
        None,
        Theme::default(),
    );
    vm.set_session_id("sess-loop-1");
    vm.set_focus_area(FocusArea::Timeline);

    vm.handle_key_with_minor_modes(KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ));
    assert!(vm.share_modal().is_some(), "share popup must open");

    // Focus order Mode -> Scope -> Ttl -> Copy; then activate Copy.
    for _ in 0..3 {
        vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab));
    }
    assert_eq!(vm.share_modal().unwrap().focus(), ShareField::Copy);
    let copy_msg = vm.handle_key_with_minor_modes(mk_key(KeyCode::Enter));
    let intent = match copy_msg {
        Some(AgentSessionMsg::ShareIntent(intent)) => intent,
        other => panic!("expected ShareIntent(CopyRequested), got {other:?}"),
    };
    assert_eq!(intent, ShareModalIntent::CopyRequested);

    // Now run the loop's live dispatch with a fake API + a capturing clipboard
    // writer + a real current-thread runtime (mirroring what the loop builds).
    let api = FakeShareApi {
        origin: "https://ah.example.com".to_string(),
        ..Default::default()
    };
    let clipboard: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let clip = clipboard.clone();
    let writer: Box<ClipboardWriter> =
        Box::new(move |s: &str| clip.lock().unwrap().push(s.to_string()));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("share runtime");

    let redraw = dispatch_share_intent(&mut vm, &intent, &api, &rt, writer.as_ref());
    assert!(redraw, "a handled share intent must request a redraw");

    // The fake API received a create_session_share call for this session.
    let minted = api.minted.lock().unwrap();
    assert_eq!(
        minted.len(),
        1,
        "dispatch must mint via the SessionShareApi seam"
    );
    assert_eq!(minted[0].0, "sess-loop-1");

    // The server-resolved permalink reached the clipboard AND the popup state.
    let expected = "https://ah.example.com/s/sess-loop-1?st=tok-abc";
    assert_eq!(
        clipboard.lock().unwrap().as_slice(),
        std::slice::from_ref(&expected.to_string())
    );
    assert_eq!(vm.share_modal().unwrap().last_permalink(), Some(expected));
    assert!(vm.share_modal().unwrap().is_shared());
}
