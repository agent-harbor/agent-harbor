// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account picker and the launch options' Account row (ACCP-AREQ1 and
//! ACCP-AREQ2 of `specs/Credentials-Management.md`; Task-Entry-TUI-PRD.md
//! section 6.3.5; milestone M13 of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! Method: `specs/TUI-Testing-Architecture.md`. Injected key events and mouse
//! clicks (on the hit zones the renderer registered) drive the real view
//! model, and a `ratatui` `TestBackend` draws the whole dashboard with the
//! launch options and the picker over it; the picker's rows are compared with
//! literals written here, at 80 and 120 columns.
//!
//! # Stubs
//!
//! - **`StubEndpoint`** stands in for `GET /api/v1/account-picker`
//!   (`AccountPickerApi`). Justification: the endpoint itself, over a real
//!   server with a real account-limits store and registry, is covered by
//!   `crates/ah-rest-server/tests/account_picker_items.rs`; this test needs
//!   answers it controls exactly (one account of each reason with known
//!   figures, a server that serves only `balanced`, one that fails) and the
//!   record of what the picker asked for. Everything on the client side of the
//!   boundary is production code: the view model, the picker, the renderer, the
//!   async fetch and the message that delivers its answer.
//! - **`CapturingTaskManager`** is a `TaskManager` that hands the launch's
//!   `TaskLaunchParams` to the test instead of starting an agent (the pattern of
//!   `task_launch_defaults_tests.rs`). The launch's command line is then built
//!   with the real `AgentExecutor` (the local path) and its request body with
//!   the real `create_task_request_for_launch` (the REST path), so what the
//!   launch carries is read from the production builders.
//! - The wall clock is a fixed one (`FixedClock`), so a reset reads the same on
//!   every run.
//!
//! # Negative controls
//!
//! Each was verified by breaking the code and watching the named test fail (the
//! breakage was then reverted):
//! - the default `balanced` choice adding `--accounts-strategy balanced` or an
//!   account fails `account_picker_default_choice_adds_no_account_and_no_strategy`;
//! - an account at its limit chosen by Enter changing the row fails
//!   `account_picker_disabled_account_cannot_be_chosen_by_enter_or_a_click`;
//! - a client that lists strategies the server does not serve fails
//!   `account_picker_server_that_serves_only_balanced_shows_only_the_balanced_entry`.

mod common;
mod support;

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_core::{
    BranchesEnumerator, DefaultWorkspaceTermsEnumerator, RepositoriesEnumerator, SessionEvent,
    TaskLaunchParams, TaskLaunchResult, TaskManager, TaskStopResult, WorkspaceFilesEnumerator,
    WorkspaceTermsEnumerator,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, Repository};
use ah_rest_api_contract::{
    AccountPickerAccount, AccountPickerDisabled, AccountPickerDisabledReason,
    AccountPickerHeadroom, AccountPickerItems, AccountPickerStrategy,
};
use ah_rest_mock_client::MockRestClient;
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::tui_config::TuiConfig;
use ah_tui::view::{HitTestRegistry, ViewCache, modals, render};
use ah_tui::view_model::account_picker::{AccountPickerApi, WallClock};
use ah_tui::view_model::agents_selector_model::{
    AdvancedLaunchOptions, launch_options_account_rows_start,
};
use ah_tui::view_model::{ModalState, ModalType, MouseAction, Msg, ViewModel};
use async_trait::async_trait;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use tokio::sync::broadcast;

/// The instant every reset is stated against (Unix milliseconds).
const NOW_MS: i64 = 1_800_000_000_000;
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;

struct FixedClock;

impl WallClock for FixedClock {
    fn now_ms(&self) -> i64 {
        NOW_MS
    }
}

// ---------------------------------------------------------------------------
// The stub endpoint
// ---------------------------------------------------------------------------

/// What the picker asked the endpoint for: `(agent, sessionId, repo)`.
type Request = (String, Option<String>, Option<String>);

struct StubEndpoint {
    answers: Mutex<HashMap<String, Result<AccountPickerItems, String>>>,
    requests: Mutex<Vec<Request>>,
}

impl StubEndpoint {
    fn new(answers: Vec<(&str, Result<AccountPickerItems, String>)>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(
                answers.into_iter().map(|(agent, a)| (agent.to_string(), a)).collect(),
            ),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().expect("requests").clone()
    }
}

#[async_trait]
impl AccountPickerApi for StubEndpoint {
    async fn items(
        &self,
        agent: &str,
        session_id: Option<&str>,
        repo: Option<&str>,
    ) -> Result<AccountPickerItems, String> {
        self.requests.lock().expect("requests").push((
            agent.to_string(),
            session_id.map(str::to_string),
            repo.map(str::to_string),
        ));
        self.answers
            .lock()
            .expect("answers")
            .get(agent)
            .cloned()
            .unwrap_or_else(|| Err(format!("the stub has no answer for {agent}")))
    }
}

fn strategy(name: &str, title: &str, description: &str, default: bool) -> AccountPickerStrategy {
    AccountPickerStrategy {
        name: name.to_string(),
        title: title.to_string(),
        description: description.to_string(),
        default,
    }
}

fn all_strategies() -> Vec<AccountPickerStrategy> {
    vec![
        strategy("balanced", "Balanced (default)", "Scored selection", true),
        strategy(
            "highest-limit",
            "Highest limit",
            "Most headroom first",
            false,
        ),
        strategy(
            "round-robin",
            "Round robin",
            "Least recently used first",
            false,
        ),
    ]
}

fn account(
    name: &str,
    plan: Option<&str>,
    headroom: Option<(&str, f64)>,
    resets_in_ms: Option<i64>,
    disabled: Option<(AccountPickerDisabledReason, &str)>,
) -> AccountPickerAccount {
    AccountPickerAccount {
        account: name.to_string(),
        plan: plan.map(str::to_string),
        auth_mode: Some("subscription".to_string()),
        current: matches!(disabled, Some((AccountPickerDisabledReason::Current, _))),
        headroom: headroom.map(|(window, remaining)| AccountPickerHeadroom {
            window: window.to_string(),
            remaining_fraction: remaining,
        }),
        resets_at_ms: resets_in_ms.map(|ms| NOW_MS + ms),
        disabled: disabled.map(|(reason, message)| AccountPickerDisabled {
            reason,
            message: message.to_string(),
            until_ms: matches!(reason, AccountPickerDisabledReason::Limited)
                .then(|| NOW_MS + 12 * MINUTE_MS),
        }),
    }
}

/// Claude's accounts: one choosable with a reading, one choosable with none and
/// one of each reason an account cannot be chosen.
fn claude_items(strategies: Vec<AccountPickerStrategy>) -> AccountPickerItems {
    AccountPickerItems {
        agent: "claude".to_string(),
        pinned: false,
        strategies,
        accounts: vec![
            account(
                "work",
                Some("Max"),
                Some(("5h", 0.64)),
                Some(2 * HOUR_MS + 5 * MINUTE_MS),
                None,
            ),
            account("fresh", Some("Pro"), None, None, None),
            account(
                "personal",
                Some("Pro"),
                Some(("5h", 0.0)),
                Some(12 * MINUTE_MS),
                Some((
                    AccountPickerDisabledReason::Limited,
                    "5-hour limit, resets in 12m",
                )),
            ),
            account(
                "team",
                Some("Max"),
                Some(("weekly", 0.31)),
                Some(26 * HOUR_MS),
                Some((
                    AccountPickerDisabledReason::Policy,
                    "not permitted by the repository policy",
                )),
            ),
            account(
                "home",
                Some("Pro"),
                Some(("5h", 0.9)),
                Some(3 * HOUR_MS),
                Some((
                    AccountPickerDisabledReason::Current,
                    "the session's current account",
                )),
            ),
            account(
                "old",
                None,
                None,
                None,
                Some((AccountPickerDisabledReason::Unavailable, "signed out")),
            ),
        ],
    }
}

fn codex_items() -> AccountPickerItems {
    AccountPickerItems {
        agent: "codex".to_string(),
        pinned: false,
        strategies: all_strategies(),
        accounts: vec![account(
            "codex-main",
            Some("Plus"),
            Some(("5h", 0.5)),
            Some(HOUR_MS),
            None,
        )],
    }
}

// ---------------------------------------------------------------------------
// The view model
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct CapturingTaskManager {
    launches: Mutex<Vec<TaskLaunchParams>>,
    events_tx: broadcast::Sender<SessionEvent>,
}

impl CapturingTaskManager {
    fn new() -> Arc<Self> {
        let (events_tx, _rx) = broadcast::channel(1);
        Arc::new(Self {
            launches: Mutex::new(Vec::new()),
            events_tx,
        })
    }

    fn launches(&self) -> Vec<TaskLaunchParams> {
        self.launches.lock().expect("launches").clone()
    }
}

#[async_trait]
impl TaskManager for CapturingTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}

    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        self.launches.lock().expect("launches").push(params);
        TaskLaunchResult::Failure {
            error: "launch not supported in the capturing test".to_string(),
        }
    }

    fn task_events_receiver(&self, _task_id: &str) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn get_initial_tasks(
        &self,
    ) -> (
        Vec<ah_domain_types::TaskInfo>,
        Vec<ah_domain_types::TaskExecution>,
    ) {
        (Vec::new(), Vec::new())
    }

    async fn save_draft_task(
        &self,
        _draft_id: &str,
        _description: &str,
        _repository: &str,
        _branch: &str,
        _models: &[AgentChoice],
    ) -> ah_core::task_manager::SaveDraftResult {
        ah_core::task_manager::SaveDraftResult::Success
    }

    async fn stop_task(&self, _task_id: &str) -> TaskStopResult {
        TaskStopResult::Failure {
            error: "stop not supported in the capturing test".to_string(),
        }
    }

    fn description(&self) -> &str {
        "capturing-task-manager"
    }
}

fn agent(software: AgentSoftware, model: &str) -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software,
            version: "latest".to_string(),
        },
        model: model.to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    }
}

const REPO_URL: &str = "https://git.example.invalid/acme/app.git";

/// A dashboard with a two-agent draft (Claude and Codex), the endpoint stub as
/// the picker's source and the capturing task manager.
fn dashboard(
    endpoint: Option<Arc<StubEndpoint>>,
) -> (
    ViewModel,
    crossbeam_channel::Receiver<Msg>,
    Arc<CapturingTaskManager>,
) {
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(common::TestWorkspaceFilesEnumerator::new(vec![
            "src/main.rs".to_string(),
        ]));
    let workspace_workflows: Arc<dyn ah_workflows::WorkspaceWorkflowsEnumerator> =
        Arc::new(common::TestWorkspaceWorkflowsEnumerator::new(vec![
            "wf".to_string(),
        ]));
    let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
        DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let mock_client = MockRestClient::new();
    let repositories_enumerator: Arc<dyn RepositoriesEnumerator> = Arc::new(
        ah_core::RemoteRepositoriesEnumerator::new(mock_client.clone(), "http://test".to_string()),
    );
    let branches_enumerator: Arc<dyn BranchesEnumerator> = Arc::new(
        ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
    );
    let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> =
        Arc::new(ah_core::agent_catalog::MockAgentsEnumerator::new(
            ah_core::agent_catalog::RemoteAgentCatalog::default_catalog(),
        ));
    let task_manager = CapturingTaskManager::new();
    let (ui_tx, ui_rx) = crossbeam_channel::unbounded::<Msg>();
    let mut vm = ViewModel::new_with_background_loading_and_current_repo(
        workspace_files,
        workspace_workflows,
        workspace_terms,
        task_manager.clone(),
        repositories_enumerator,
        branches_enumerator,
        agents_enumerator,
        Settings::default(),
        TuiConfig::default(),
        None,
        ui_tx,
    );
    let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
    vm.available_models =
        catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

    let repo = std::env::current_dir().expect("current_dir").to_string_lossy().to_string();
    vm.raw_repositories = vec![Repository {
        id: "repo-1".to_string(),
        name: "app".to_string(),
        path: repo.clone(),
        url: REPO_URL.to_string(),
        default_branch: "main".to_string(),
        last_accessed: 0,
    }];
    let card = vm.draft_cards.get_mut(0).expect("a draft card");
    card.repository = repo;
    card.branch = "main".to_string();
    card.selected_agents = vec![
        agent(AgentSoftware::Claude, "sonnet"),
        agent(AgentSoftware::Codex, "gpt-5"),
    ];
    card.description.insert_str("Test task");

    vm.set_account_picker_clock(Arc::new(FixedClock));
    if let Some(endpoint) = endpoint {
        vm.set_account_picker_source(endpoint);
    }
    (vm, ui_rx, task_manager)
}

fn press(vm: &mut ViewModel, code: KeyCode) {
    vm.handle_key_event(KeyEvent::new(code, KeyModifiers::NONE));
}

fn type_text(vm: &mut ViewModel, text: &str) {
    for c in text.chars() {
        press(vm, KeyCode::Char(c));
    }
}

/// Open the advanced launch options of the first draft.
fn open_launch_options(vm: &mut ViewModel) {
    let draft_id = vm.draft_cards[0].id.clone();
    vm.open_launch_options_modal(draft_id);
    assert_eq!(vm.modal_state, ModalState::LaunchOptions);
}

/// Move the launch options' cursor to Account row `row` and press Space, which
/// opens the account picker.
fn open_account_picker(vm: &mut ViewModel, row: usize) {
    let Some(modal) = vm.active_modal.as_mut() else {
        panic!("the launch options are open");
    };
    let ModalType::LaunchOptions { view_model } = &mut modal.modal_type else {
        panic!("the launch options are open");
    };
    view_model.selected_option_index = launch_options_account_rows_start(&view_model.config) + row;
    press(vm, KeyCode::Char(' '));
    assert!(
        vm.account_picker.is_some(),
        "Space on an Account row opens the picker"
    );
}

/// Deliver the endpoint's answer to the open picker, as the event loop does.
fn deliver_answer(vm: &mut ViewModel, rx: &crossbeam_channel::Receiver<Msg>) {
    let message = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the picker's request is answered through the UI channel");
    assert!(
        matches!(message, Msg::AccountPickerLoaded { .. }),
        "the answer is an AccountPickerLoaded message"
    );
    vm.update(message).expect("update");
}

/// The Account rows of the open launch options: `(label, value)`.
fn account_rows(vm: &ViewModel) -> Vec<(String, String)> {
    let Some(modal) = vm.active_modal.as_ref() else {
        panic!("the launch options are open");
    };
    let ModalType::LaunchOptions { view_model } = &modal.modal_type else {
        panic!("the launch options are open");
    };
    view_model
        .config
        .account_choices
        .iter()
        .map(|row| (row.label.clone(), row.display()))
        .collect()
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn render_all(
    vm: &mut ViewModel,
    width: u16,
    height: u16,
) -> (Buffer, HitTestRegistry<MouseAction>) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let mut hits = HitTestRegistry::<MouseAction>::new();
    let mut cache = ViewCache::default();
    let theme = Theme::default();
    // The dashboard, then its dialogs over it, as the event loop draws them.
    terminal
        .draw(|frame| {
            let area = frame.area();
            render(frame, vm, &mut cache, &mut hits, &theme);
            modals::render_modals(frame, vm, area, &theme, &mut hits);
        })
        .expect("render");
    (terminal.backend().buffer().clone(), hits)
}

/// The picker dialog's rectangle: the modal picker is 70 wide and 20 high
/// (less 4 rows and columns on a small screen), centred.
fn dialog_rect(width: u16, height: u16) -> Rect {
    let w = 70.min(width - 4);
    let h = 20.min(height - 4);
    Rect {
        x: (width - w) / 2,
        y: (height - h) / 2,
        width: w,
        height: h,
    }
}

fn rows_of(buffer: &Buffer, area: Rect) -> Vec<String> {
    (area.y..area.y + area.height)
        .map(|y| {
            (area.x..area.x + area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

/// The picker dialog's rows of the whole dashboard drawn at `width` x `height`.
fn picker_rows(vm: &mut ViewModel, width: u16, height: u16) -> Vec<String> {
    let (buffer, _) = render_all(vm, width, height);
    rows_of(&buffer, dialog_rect(width, height))
}

/// A click on the picker's row `row`, through the zone the renderer registered.
fn click_row(vm: &mut ViewModel, width: u16, height: u16, row: usize) {
    let (_, hits) = render_all(vm, width, height);
    let zone = hits
        .zones()
        .iter()
        .rev()
        .find(|zone| zone.action == MouseAction::ModalSelectOption(row))
        .unwrap_or_else(|| panic!("the picker registered a zone for row {row}"));
    let (rect, action) = (zone.rect, zone.action.clone());
    vm.update(Msg::MouseClick {
        action,
        column: rect.x,
        row: rect.y,
        bounds: rect,
    })
    .expect("update");
}

/// The rows of the loaded picker for `claude_items(all_strategies())`.
fn expected_rows() -> Vec<&'static str> {
    vec![
        "╭┤ Account · claude ├────────────────────────────────────────────────╮",
        "│                                                                    │",
        "│ Type to search accounts...                                         │",
        "│ ────────────────────────────────────────────────────────────────── │",
        "│ Auto · Balanced (default) · Scored selection                       │",
        "│ Auto · Highest limit · Most headroom first                         │",
        "│ Auto · Round robin · Least recently used first                     │",
        "│ work · Max · 5h 64% left · resets in 2h 5m                         │",
        "│ fresh · Pro · no reading                                           │",
        "│ personal · Pro · 5h 0% left  5-hour limit, resets in 12m           │",
        "│ team · Max · weekly 31% left · resets in 1d 2h  not permitted by … │",
        "│ home · Pro · 5h 90% left · resets in 3h  the session's current ac… │",
        "│ old · no reading  signed out                                       │",
        "│                                                                    │",
        "│                                                                    │",
        "│                                                                    │",
        "│                                                                    │",
        "│                                                                    │",
        "│               ↑/↓ Navigate  Enter Select  Esc Cancel               │",
        "╰────────────────────────────────────────────────────────────────────╯",
    ]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// ACCP-AREQ1: the Auto entries first (`balanced`, `highest-limit`,
/// `round-robin`, in the order the endpoint answers), then every account with
/// its plan, headroom and reset; the rows at 80 and 120 columns; the request
/// carries the agent and the draft's repository.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_picker_lists_auto_entries_then_every_account_with_plan_headroom_and_reset() {
    let (mut log, log_path) = common::create_test_log("account_picker_rows");
    let endpoint = StubEndpoint::new(vec![
        ("claude", Ok(claude_items(all_strategies()))),
        ("codex", Ok(codex_items())),
    ]);
    let (mut vm, rx, _tasks) = dashboard(Some(endpoint.clone()));
    open_launch_options(&mut vm);
    open_account_picker(&mut vm, 0);

    // Before the answer the picker says it is loading.
    let loading = picker_rows(&mut vm, 80, 24);
    assert!(
        loading.iter().any(|row| row.contains("Loading accounts...")),
        "loading: {loading:#?}"
    );
    deliver_answer(&mut vm, &rx);

    for (width, height) in [(80u16, 24u16), (120, 40)] {
        let rows = picker_rows(&mut vm, width, height);
        writeln!(log, "{width}x{height}:\n{}", rows.join("\n")).expect("log");
        let expected: Vec<String> = expected_rows().into_iter().map(str::to_string).collect();
        assert_eq!(
            rows,
            expected,
            "the picker's rows at {width} columns (log: {})",
            common::format_log_hint(&log_path, &mut log)
        );
    }
    assert_eq!(
        endpoint.requests(),
        [("claude".to_string(), None, Some(REPO_URL.to_string()))],
        "the picker asked for Claude's accounts, for the draft's repository"
    );
}

/// A limited, a policy-denied, the session's current and a signed-out account
/// are muted with their reasons; Enter and a click on one choose nothing and
/// the dialog stays open; an enabled one is chosen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_picker_disabled_account_cannot_be_chosen_by_enter_or_a_click() {
    let endpoint = StubEndpoint::new(vec![("claude", Ok(claude_items(all_strategies())))]);
    let (mut vm, rx, _tasks) = dashboard(Some(endpoint));
    open_launch_options(&mut vm);
    open_account_picker(&mut vm, 0);
    deliver_answer(&mut vm, &rx);
    let before = account_rows(&vm);

    // Rows: 0..=2 Auto entries, 3 work, 4 fresh, 5 personal, 6 team, 7 home, 8 old.
    for (row, reason) in [
        (5usize, "5-hour limit, resets in 12m"),
        (6, "not permitted by the repository policy"),
        (7, "the session's current account"),
        (8, "signed out"),
    ] {
        // Enter on it, with the highlight resting on it.
        {
            let state = vm.account_picker.as_mut().expect("open");
            assert!(state.picker.highlight_id(&format!(
                "account:{}",
                ["personal", "team", "home", "old"][row - 5]
            )));
            assert_eq!(state.picker.highlighted_disabled_reason(), Some(reason));
        }
        press(&mut vm, KeyCode::Enter);
        assert!(
            vm.account_picker.is_some(),
            "Enter on a disabled account keeps the dialog open: {reason}"
        );
        assert_eq!(
            account_rows(&vm),
            before,
            "Enter on a disabled account changes nothing: {reason}"
        );

        // A click on it.
        click_row(&mut vm, 80, 24, row);
        assert!(
            vm.account_picker.is_some(),
            "a click on a disabled account keeps the dialog open: {reason}"
        );
        assert_eq!(
            account_rows(&vm),
            before,
            "a click on a disabled account changes nothing: {reason}"
        );
    }

    // The enabled account is chosen by a click, and the picker closes.
    click_row(&mut vm, 80, 24, 3);
    assert!(vm.account_picker.is_none());
    assert_eq!(
        account_rows(&vm),
        [
            ("Account (claude)".to_string(), "work".to_string()),
            (
                "Account (codex)".to_string(),
                "Auto \u{b7} balanced".to_string()
            ),
        ]
    );
}

/// The match fields are the account's name and plan: `max` finds the accounts of
/// the Max plan, a name finds the account, and no Auto entry matches an account's
/// plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_picker_match_fields_are_name_and_plan() {
    let endpoint = StubEndpoint::new(vec![("claude", Ok(claude_items(all_strategies())))]);
    let (mut vm, rx, _tasks) = dashboard(Some(endpoint));
    open_launch_options(&mut vm);
    open_account_picker(&mut vm, 0);
    deliver_answer(&mut vm, &rx);

    let visible = |vm: &ViewModel| -> Vec<String> {
        vm.account_picker
            .as_ref()
            .expect("open")
            .picker
            .visible_items()
            .map(|item| item.id.clone())
            .collect()
    };
    type_text(&mut vm, "max");
    assert_eq!(
        visible(&vm),
        ["account:work", "account:team"],
        "the plan is matched"
    );
    press(&mut vm, KeyCode::Backspace);
    press(&mut vm, KeyCode::Backspace);
    press(&mut vm, KeyCode::Backspace);
    type_text(&mut vm, "pers");
    assert_eq!(visible(&vm), ["account:personal"], "the name is matched");
    for _ in 0..4 {
        press(&mut vm, KeyCode::Backspace);
    }
    type_text(&mut vm, "round");
    assert_eq!(
        visible(&vm),
        ["auto:round-robin"],
        "an Auto entry is matched by its name"
    );
}

/// The Account row: one per agent of a two-agent draft, each opening the picker
/// for its own agent; the row shows `Auto . balanced`, `Auto . <strategy>` or the
/// account's name after a choice; Esc changes nothing; reopening highlights the
/// choice made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_picker_launch_options_have_an_account_row_per_agent() {
    let endpoint = StubEndpoint::new(vec![
        ("claude", Ok(claude_items(all_strategies()))),
        ("codex", Ok(codex_items())),
    ]);
    let (mut vm, rx, _tasks) = dashboard(Some(endpoint.clone()));
    open_launch_options(&mut vm);
    assert_eq!(
        account_rows(&vm),
        [
            (
                "Account (claude)".to_string(),
                "Auto \u{b7} balanced".to_string()
            ),
            (
                "Account (codex)".to_string(),
                "Auto \u{b7} balanced".to_string()
            ),
        ],
        "the default is the balanced Auto entry"
    );

    // The rows are drawn in the Agent Configuration section, after Environment
    // Variables.
    let (buffer, _) = render_all(&mut vm, 120, 40);
    let screen = rows_of(
        &buffer,
        Rect {
            x: 0,
            y: 0,
            width: 120,
            height: 40,
        },
    );
    let row_of = |needle: &str| {
        screen
            .iter()
            .position(|row| row.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} is drawn: {screen:#?}"))
    };
    assert!(row_of("Environment Variables") < row_of("Account (claude)"));
    assert!(row_of("Account (claude)") + 1 == row_of("Account (codex)"));
    assert!(row_of("Account (codex)") < row_of("Task Management"));
    assert!(screen[row_of("Account (claude)")].contains(": Auto \u{b7} balanced"));

    // Esc closes the picker and changes nothing.
    open_account_picker(&mut vm, 0);
    deliver_answer(&mut vm, &rx);
    press(&mut vm, KeyCode::Esc);
    assert!(vm.account_picker.is_none());
    assert_eq!(
        vm.modal_state,
        ModalState::LaunchOptions,
        "Esc closes the picker only"
    );
    assert_eq!(account_rows(&vm)[0].1, "Auto \u{b7} balanced");

    // A named strategy, for the first agent.
    open_account_picker(&mut vm, 0);
    deliver_answer(&mut vm, &rx);
    press(&mut vm, KeyCode::Down);
    press(&mut vm, KeyCode::Enter);
    assert!(vm.account_picker.is_none());
    assert_eq!(account_rows(&vm)[0].1, "Auto \u{b7} highest-limit");

    // An account, for the second agent, whose picker lists Codex's accounts.
    open_account_picker(&mut vm, 1);
    deliver_answer(&mut vm, &rx);
    {
        let picker = &vm.account_picker.as_ref().expect("open").picker;
        assert_eq!(
            picker.visible_items().map(|item| item.id.clone()).collect::<Vec<_>>(),
            [
                "auto:balanced",
                "auto:highest-limit",
                "auto:round-robin",
                "account:codex-main"
            ]
        );
    }
    {
        let state = vm.account_picker.as_mut().expect("open");
        assert!(state.picker.highlight_id("account:codex-main"));
    }
    press(&mut vm, KeyCode::Enter);
    assert_eq!(
        account_rows(&vm),
        [
            (
                "Account (claude)".to_string(),
                "Auto \u{b7} highest-limit".to_string()
            ),
            ("Account (codex)".to_string(), "codex-main".to_string()),
        ]
    );

    // Reopening the first row starts on the choice made.
    open_account_picker(&mut vm, 0);
    deliver_answer(&mut vm, &rx);
    assert_eq!(
        vm.account_picker
            .as_ref()
            .expect("open")
            .picker
            .highlighted_item()
            .map(|item| item.id.clone()),
        Some("auto:highest-limit".to_string())
    );
    assert_eq!(
        endpoint.requests().iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["claude", "claude", "codex", "claude"],
        "each row asked for its own agent's accounts"
    );
}

/// The local command line and the REST request body a launch builds, for a
/// launch whose options were set through the picker.
struct BuiltLaunch {
    /// The `ah` command line of agent `index`, without the executable.
    command: Vec<String>,
    /// `agents[]` of the request body, as JSON.
    agents: serde_json::Value,
}

fn built_launch(params: &TaskLaunchParams, index: usize) -> BuiltLaunch {
    let executor = ah_core::agent_executor::AgentExecutor::new(
        ah_core::agent_executor::AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        },
    );
    let model = params.models()[index].clone();
    let args = executor
        .get_agent_command_with_options(
            params,
            &model,
            ah_core::agent_executor::AgentCommandContext {
                session_id: "sess",
                cwd: Some(Path::new("/work/tree")),
                snapshot_id: None,
                task_manager_socket_path: None,
                session_socket_path: None,
            },
        )
        .expect("the launch's command line");
    let request = ah_core::rest_task_manager::create_task_request_for_launch(params)
        .expect("a sandbox profile the server supports");
    let body = serde_json::to_value(&request).expect("the request body");
    BuiltLaunch {
        command: args[1..].to_vec(),
        agents: body["agents"].clone(),
    }
}

/// Apply the launch options (Enter) and launch the draft; the captured params.
async fn launch(vm: &mut ViewModel, tasks: &CapturingTaskManager) -> TaskLaunchParams {
    press(vm, KeyCode::Enter);
    assert_eq!(
        vm.modal_state,
        ModalState::None,
        "Enter applies the launch options"
    );
    let options = vm.draft_cards[0].advanced_options.clone();
    assert!(
        vm.launch_task(0, ah_core::SplitMode::None, false, None, None, options),
        "the draft launches"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(params) = tasks.launches().pop() {
            return params;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the launch reached the task manager"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `command` with the path of the `ah` executable (which depends on where the
/// tests were built) replaced by `<ah>`: the recorder's command, a `--`, then the
/// agent's launcher.
fn normalized(command: &[String]) -> Vec<String> {
    let separator = command.iter().position(|arg| arg == "--").expect("the recorder's `--`");
    let mut command = command.to_vec();
    command[separator + 1] = "<ah>".to_string();
    command
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

/// The part of the command line the account choice is responsible for.
fn account_flags(command: &[String]) -> Vec<String> {
    let mut flags = Vec::new();
    for (i, arg) in command.iter().enumerate() {
        if arg == "--account" || arg == "--accounts-strategy" {
            flags.push(arg.clone());
            flags.push(command[i + 1].clone());
        }
    }
    flags
}

/// ACCP-AREQ2, the launch each choice builds: an account pins the launch
/// (`--account NAME` locally, `agents[].settings.account` over REST), a strategy
/// other than the default names it (`--accounts-strategy NAME`,
/// `settings.accountsStrategy`), per agent of the draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_picker_launch_carries_the_account_or_the_strategy_chosen_per_agent() {
    let (mut log, _path) = common::create_test_log("account_picker_launch");
    let endpoint = StubEndpoint::new(vec![
        ("claude", Ok(claude_items(all_strategies()))),
        ("codex", Ok(codex_items())),
    ]);
    let (mut vm, rx, tasks) = dashboard(Some(endpoint));
    open_launch_options(&mut vm);

    // Claude: the account `work`. Codex: the strategy `round-robin`.
    open_account_picker(&mut vm, 0);
    deliver_answer(&mut vm, &rx);
    vm.account_picker.as_mut().expect("open").picker.highlight_id("account:work");
    press(&mut vm, KeyCode::Enter);
    open_account_picker(&mut vm, 1);
    deliver_answer(&mut vm, &rx);
    vm.account_picker
        .as_mut()
        .expect("open")
        .picker
        .highlight_id("auto:round-robin");
    press(&mut vm, KeyCode::Enter);

    let params = launch(&mut vm, &tasks).await;
    let claude = built_launch(&params, 0);
    let codex = built_launch(&params, 1);
    writeln!(
        log,
        "claude: {:?}\ncodex: {:?}\nbody agents: {}",
        claude.command, codex.command, claude.agents
    )
    .expect("log");

    assert_eq!(account_flags(&claude.command), ["--account", "work"]);
    assert_eq!(
        account_flags(&codex.command),
        ["--accounts-strategy", "round-robin"]
    );
    // The literal command lines of the two agents (the recorder wrapping each
    // agent's launcher; the working copy and the sandbox flags are the launch
    // options' defaults). The default launch makes no sandbox selection, so no
    // `--no-sandbox`: the launched command's resolver applies the configured
    // profile (audit #486: the default was `disabled`, and every dashboard
    // launch carried `--no-sandbox` over the configuration).
    assert_eq!(
        normalized(&claude.command),
        strings(&[
            "agent",
            "record",
            "--session-id",
            "sess",
            "--agent-software",
            "claude",
            "--repo",
            "/work/tree",
            "--",
            "<ah>",
            "claude",
            "--no-record",
            "--working-copy",
            "in-place",
            "Test task",
            "--model",
            "sonnet",
            "--cwd",
            "/work/tree",
            "--account",
            "work",
            "--allow-containers",
            "false",
            "--allow-vms",
            "false",
            "--allow-network",
            "false",
        ])
    );
    assert_eq!(
        normalized(&codex.command),
        strings(&[
            "agent",
            "record",
            "--session-id",
            "sess",
            "--agent-software",
            "codex",
            "--repo",
            "/work/tree",
            "--",
            "<ah>",
            "codex",
            "--no-record",
            "--working-copy",
            "in-place",
            "Test task",
            "--model",
            "gpt-5",
            "--cwd",
            "/work/tree",
            "--accounts-strategy",
            "round-robin",
            "--allow-containers",
            "false",
            "--allow-vms",
            "false",
            "--allow-network",
            "false",
        ])
    );
    // The same launch as a request body: the choice is per entry of `agents`.
    assert_eq!(
        claude.agents,
        serde_json::json!([
            { "agent": { "software": "Claude", "version": "latest" }, "count": 1,
              "model": "sonnet", "settings": { "account": "work" } },
            { "agent": { "software": "Codex", "version": "latest" }, "count": 1,
              "model": "gpt-5", "settings": { "accountsStrategy": "round-robin" } },
        ]),
        "the request body's agents"
    );
}

/// Negative control: the default `balanced` choice, whether left alone or
/// chosen in the picker, adds no `--account`, no `--accounts-strategy` and no
/// `settings` key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_picker_default_choice_adds_no_account_and_no_strategy() {
    let endpoint = StubEndpoint::new(vec![
        ("claude", Ok(claude_items(all_strategies()))),
        ("codex", Ok(codex_items())),
    ]);
    let (mut vm, rx, tasks) = dashboard(Some(endpoint));
    open_launch_options(&mut vm);
    // Claude: move off the default and back to it through the picker.
    open_account_picker(&mut vm, 0);
    deliver_answer(&mut vm, &rx);
    vm.account_picker
        .as_mut()
        .expect("open")
        .picker
        .highlight_id("auto:round-robin");
    press(&mut vm, KeyCode::Enter);
    assert_eq!(account_rows(&vm)[0].1, "Auto \u{b7} round-robin");
    open_account_picker(&mut vm, 0);
    deliver_answer(&mut vm, &rx);
    vm.account_picker.as_mut().expect("open").picker.highlight_id("auto:balanced");
    press(&mut vm, KeyCode::Enter);
    assert_eq!(account_rows(&vm)[0].1, "Auto \u{b7} balanced");

    let params = launch(&mut vm, &tasks).await;
    let claude = built_launch(&params, 0);
    let codex = built_launch(&params, 1);
    // The literal command lines and request body: no account, no strategy, and
    // no `settings` at all.
    assert_eq!(
        normalized(&claude.command),
        strings(&[
            "agent",
            "record",
            "--session-id",
            "sess",
            "--agent-software",
            "claude",
            "--repo",
            "/work/tree",
            "--",
            "<ah>",
            "claude",
            "--no-record",
            "--working-copy",
            "in-place",
            "Test task",
            "--model",
            "sonnet",
            "--cwd",
            "/work/tree",
            "--allow-containers",
            "false",
            "--allow-vms",
            "false",
            "--allow-network",
            "false",
        ])
    );
    assert_eq!(
        normalized(&codex.command),
        strings(&[
            "agent",
            "record",
            "--session-id",
            "sess",
            "--agent-software",
            "codex",
            "--repo",
            "/work/tree",
            "--",
            "<ah>",
            "codex",
            "--no-record",
            "--working-copy",
            "in-place",
            "Test task",
            "--model",
            "gpt-5",
            "--cwd",
            "/work/tree",
            "--allow-containers",
            "false",
            "--allow-vms",
            "false",
            "--allow-network",
            "false",
        ])
    );
    assert_eq!(
        claude.agents,
        serde_json::json!([
            { "agent": { "software": "Claude", "version": "latest" }, "count": 1, "model": "sonnet" },
            { "agent": { "software": "Codex", "version": "latest" }, "count": 1, "model": "gpt-5" },
        ]),
        "the request body's agents"
    );

    // And a launch that never opened the options carries nothing either.
    let (mut vm, _rx, tasks) = dashboard(None);
    let defaults = AdvancedLaunchOptions::from_settings(&vm.settings);
    assert!(
        vm.launch_task(
            0,
            ah_core::SplitMode::None,
            false,
            None,
            None,
            Some(defaults)
        ),
        "the draft launches"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let params = loop {
        if let Some(params) = tasks.launches().pop() {
            break params;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the launch reached the task manager"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(account_flags(&built_launch(&params, 0).command).is_empty());
}

/// Negative control: the client lists what the server serves. A server that
/// serves only `balanced` shows only the `balanced` Auto entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_picker_server_that_serves_only_balanced_shows_only_the_balanced_entry() {
    let only_balanced = vec![strategy(
        "balanced",
        "Balanced (default)",
        "Scored selection",
        true,
    )];
    let endpoint = StubEndpoint::new(vec![("claude", Ok(claude_items(only_balanced)))]);
    let (mut vm, rx, _tasks) = dashboard(Some(endpoint));
    open_launch_options(&mut vm);
    open_account_picker(&mut vm, 0);
    deliver_answer(&mut vm, &rx);
    let ids: Vec<String> = vm
        .account_picker
        .as_ref()
        .expect("open")
        .picker
        .items()
        .iter()
        .map(|item| item.id.clone())
        .collect();
    assert_eq!(
        ids,
        [
            "auto:balanced",
            "account:work",
            "account:fresh",
            "account:personal",
            "account:team",
            "account:home",
            "account:old",
        ]
    );
    let rows = picker_rows(&mut vm, 80, 24);
    assert!(rows.iter().any(|row| row.contains("Auto \u{b7} Balanced (default)")));
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("Highest limit") || row.contains("Round robin"))
    );
}

/// A failing endpoint and a dashboard with no source show the reason in place of
/// the list; the Account row keeps the default.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_picker_failed_load_is_shown_in_words_and_changes_nothing() {
    let endpoint = StubEndpoint::new(vec![("claude", Err("the daemon answered 503".to_string()))]);
    let (mut vm, rx, _tasks) = dashboard(Some(endpoint));
    open_launch_options(&mut vm);
    open_account_picker(&mut vm, 0);
    deliver_answer(&mut vm, &rx);
    let rows = picker_rows(&mut vm, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("Could not load accounts: the daemon answered 503")),
        "{rows:#?}"
    );
    press(&mut vm, KeyCode::Enter);
    assert!(
        vm.account_picker.is_some(),
        "Enter on an error chooses nothing"
    );
    press(&mut vm, KeyCode::Esc);
    assert!(vm.account_picker.is_none());
    assert_eq!(account_rows(&vm)[0].1, "Auto \u{b7} balanced");

    // No source at all.
    let (mut vm, _rx, _tasks) = dashboard(None);
    open_launch_options(&mut vm);
    open_account_picker(&mut vm, 0);
    let rows = picker_rows(&mut vm, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("The account list is not available here.")),
        "{rows:#?}"
    );

    // The options of a draft whose launch options were never opened have no
    // Account rows to carry anything.
    let options = AdvancedLaunchOptions::default();
    assert!(options.account_choices.is_empty());
}
