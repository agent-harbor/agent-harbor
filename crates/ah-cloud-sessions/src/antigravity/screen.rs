// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What `agy --remote-agent` shows in its pty, and what each screen means
//! (`specs/3rd-Party-Agents/AntiGravity-Cloud.md`, `specs/Cloud-Environments.md`
//! § Per-service routes, "Antigravity remote").
//!
//! agy has no headless mode for remote agents (`--print` is refused with
//! `--remote-agent`, 1.5.30 and 1.5.32) and no public API, so every
//! Antigravity call is a pty conversation with its TUI. **Every fact about
//! that TUI lives in this module**, as data and pure functions over the
//! screen text, so that a change in agy, or a live probe that corrects an
//! assumption, changes this file only. Each fact names its provenance:
//!
//! * *observed*: seen on a real agy, with the version, host and date;
//! * *assumed*: not yet captured from a real run; the driver depends on it
//!   and the mock agy of the tests implements it. A live run under
//!   `AH_ANTIGRAVITY_LIVE=1` (test `antigravity_launch_follow_land_canary`)
//!   is what confirms or corrects it.
//!
//! The screen text these functions read is the pty output with ANSI control
//! sequences removed ([`strip_ansi`]).

/// Typed to open the projects view (*observed*, Track G: Escape, `/`,
/// `projects`, Enter).
pub const PROJECTS_COMMAND: &str = "/projects";

/// Enter.
pub const ENTER: &str = "\r";
/// Escape: dismisses the start screen's focus and leaves a view.
pub const ESCAPE: &str = "\u{1b}";
/// Down arrow (menus and lists).
pub const DOWN: &str = "\u{1b}[B";
/// Right arrow: the next tab of the project form.
pub const RIGHT: &str = "\u{1b}[C";
/// Space: toggles a repository row of the Connections tab.
pub const SPACE: &str = " ";
/// ctrl+s: creates (or saves) the project form.
pub const SAVE: &str = "\u{13}";
/// `y`: confirms "Switch to project".
pub const CONFIRM_SWITCH: &str = "y";
/// alt+m: sends a message agy queued behind a running turn now (*observed*:
/// "▸ <text>... (alt+m to send immediately)").
pub const SEND_QUEUED_NOW: &str = "\u{1b}m";
/// Backspace, typed to clear the prefilled project name (*assumed*: the
/// name field takes backspace like a line editor).
pub const BACKSPACE: &str = "\u{7f}";

/// A prompt as one bracketed paste (*observed*: Track G pasted prompts with
/// `tmux paste-buffer -p`, then pressed Enter after 3 s).
pub fn bracketed_paste(text: &str) -> String {
    // A paste-end marker inside the text would end the paste early.
    let clean = text.replace("\u{1b}[201~", "");
    format!("\u{1b}[200~{clean}\u{1b}[201~")
}

/// The row of the projects list that creates a project (*observed*).
pub const NEW_PROJECT_ROW: &str = "+ New project";
/// The actions of a selected project (*observed*: "> Switch to project",
/// "Edit").
pub const SWITCH_ACTION: &str = "Switch to project";
/// The edit action of a selected project (*observed*).
pub const EDIT_ACTION: &str = "Edit";
/// The switch confirmation's keyboard line (*observed*: "Keyboard: y Switch
/// n Cancel").
pub const SWITCH_PROMPT: &str = "y Switch";
/// The project form's name tab (*observed*: "Projects › New Project", then
/// "> Project Name *").
pub const NAME_FIELD: &str = "Project Name";
/// The Connections tab's filter line (*observed*).
pub const CONNECTIONS_TAB: &str = "Type to filter resources";
/// The Setup Script tab's editor row, before and after a script is set
/// (*observed*: "> Open in editor..." / "> Edit in editor...").
pub const OPEN_EDITOR_ROWS: [&str; 2] = ["Open in editor", "Edit in editor"];

/// The row a list or menu has selected: the last line whose first visible
/// character is `>` (*observed* in the projects list, its actions and the
/// form's tabs). The marker is removed.
pub fn selected_row(screen: &str) -> Option<String> {
    screen.lines().rev().find_map(|line| {
        let rest = line.trim_start().strip_prefix('>')?;
        let row = rest.trim();
        (!row.is_empty()).then(|| row.to_string())
    })
}

/// The project names of the projects list (*observed*: "● CLI Project (m4)
/// current", "> ● runquota"): each row's text after `●`, without the
/// `current` tag.
pub fn project_rows(screen: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in screen.lines() {
        let Some((_, rest)) = line.split_once("● ") else {
            continue;
        };
        let name = rest.trim().trim_end_matches("current").trim();
        // The Connections tab's "● Connected" is not a project row.
        if name.is_empty() || name == "Connected" || name.contains("remote · ") {
            continue;
        }
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// Whether `row` (a selected row or a list row) is the project `name`.
pub fn row_is_project(row: &str, name: &str) -> bool {
    let row = row.trim().trim_start_matches('●').trim();
    let row = row.trim_end_matches("current").trim();
    row == name
}

/// The GitHub repository rows of the Connections tab, `(owner/name,
/// attached)` (*observed*: "[ ] agent-harbor/<repo>", "[x]" once toggled;
/// only organizations with the GitHub App installed are listed).
pub fn repository_rows(screen: &str) -> Vec<(String, bool)> {
    let mut rows: Vec<(String, bool)> = Vec::new();
    for line in screen.lines() {
        let line = line.trim_start().trim_start_matches('>').trim_start();
        let (checked, rest) = if let Some(rest) = line.strip_prefix("[x]") {
            (true, rest)
        } else if let Some(rest) = line.strip_prefix("[ ]") {
            (false, rest)
        } else {
            continue;
        };
        let repo = rest.trim();
        if repo.split('/').count() == 2 {
            // The latest rendering of a row wins.
            rows.retain(|(r, _)| r != repo);
            rows.push((repo.to_string(), checked));
        }
    }
    rows
}

/// Whether the Connections tab shows GitHub as not connected (*observed*:
/// "▾ GitHub ● Connected"; the other state reads "○ Not connected", as
/// Google Drive's does).
pub fn github_not_connected(screen: &str) -> bool {
    screen.lines().any(|l| l.contains("GitHub") && l.contains("Not connected"))
}

/// Typed to leave the CLI (ctrl+c twice). Leaving never stops a remote
/// conversation: it "continues running while the user's machine is asleep or
/// offline" (Antigravity docs, remote-agents), and Track G's runs kept going
/// and pushed after the CLI view moved away (2026-12-16).
pub const EXIT_KEYS: &str = "\u{3}\u{3}";

/// The number of background tasks the footer counts (*observed*: `N
/// task(s) · /tasks`). "esc to cancel" disappears while a background task
/// runs, so a turn is running when either shows (Track G, 2026-12-16).
pub fn footer_tasks(screen: &str) -> Option<u32> {
    let tail = last_footer_block(screen);
    tail.lines().rev().find_map(|line| {
        let (before, _) = line.split_once(" task(s)")?;
        before.rsplit(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    })
}

/// Whether agy asks for a sign-in. *Observed* on agy 1.5.18, bare-002,
/// 2026-12-17: "Welcome to the Antigravity CLI. You are currently not
/// signed in." above a login-method menu.
pub fn asks_for_sign_in(screen: &str) -> bool {
    screen.contains("You are currently not signed in")
}

/// The remote project agy's footer names. *Observed* (Track G, m4,
/// 2026-12-16): the footer reads `? for shortcuts … remote · <project> ·
/// <model> · <effort> · <n> task(s) · /tasks`. The last footer on the
/// screen wins (the view can move to another project mid-run).
pub fn footer_project(screen: &str) -> Option<String> {
    screen.lines().rev().find_map(|line| {
        let (_, rest) = line.split_once("remote · ")?;
        let project = rest.split(" · ").next()?.trim();
        (!project.is_empty()).then(|| project.to_string())
    })
}

/// Whether the composer waits for input with no turn running: the footer's
/// `? for shortcuts` is shown and no turn is running (*observed* footer,
/// Track G, 2026-12-16).
pub fn composer_idle(screen: &str) -> bool {
    let tail = last_footer_block(screen);
    tail.contains("? for shortcuts") && !turn_running(tail)
}

/// Whether a turn is running. *Observed* on agy (m4, 2026-12-17): the
/// footer shows `esc to cancel` while the agent works, and a running tool
/// shows `● [HH:MM:SS] <command> … running`.
pub fn turn_running(screen: &str) -> bool {
    let tail = last_footer_block(screen);
    tail.contains("esc to cancel")
        || footer_tasks(screen).is_some_and(|n| n > 0)
        || tail
            .lines()
            .any(|l| l.trim_start().starts_with("● [") && l.trim_end().ends_with("running"))
}

/// The screen from the last footer rule on, where the current state is
/// (older text scrolls above it). The whole screen when there is no rule.
fn last_footer_block(screen: &str) -> &str {
    // The composer sits between two rules of `─`; the footer follows the
    // second. Two rules back from the end covers the composer and footer.
    let mut cut = 0;
    let mut rules = 0;
    for (i, line) in screen.lines().collect::<Vec<_>>().iter().enumerate().rev() {
        if line.trim_start().starts_with("──") {
            rules += 1;
            if rules == 2 {
                cut = i;
                break;
            }
        }
    }
    if rules < 2 {
        return screen;
    }
    let offset: usize = screen.lines().take(cut).map(|l| l.len() + 1).sum();
    &screen[offset.min(screen.len())..]
}

/// The GitHub organization agy wants connected, when it asks for it.
///
/// *Observed* (Track G, 2026-12-16): when the `antigravity-for-github` app
/// is not installed on a repository's organization, agy prompts with a
/// Google `AccountChooser` URL carrying `connect=github`, and cannot attach
/// that organization's repositories to a project. Answers `Some("")` when
/// the prompt names no organization.
pub fn asks_for_github_connection(screen: &str) -> Option<String> {
    let line = screen.lines().find(|l| {
        l.contains("connect=github") || l.contains("AccountChooser") || l.contains(GITHUB_APP)
    })?;
    let org = screen
        .lines()
        .filter(|l| l.contains("github.com/") || l.contains("organization"))
        .find_map(org_of_line)
        .or_else(|| org_of_line(line))
        .unwrap_or_default();
    Some(org)
}

fn org_of_line(line: &str) -> Option<String> {
    if let Some((_, rest)) = line.split_once("organization ") {
        let org: String = rest
            .chars()
            .skip_while(|c| matches!(c, '`' | '"' | '\''))
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .collect();
        let org = org.trim_end_matches('.').to_string();
        if !org.is_empty() {
            return Some(org);
        }
    }
    None
}

/// The GitHub App agy reaches repositories through (Track G, 2026-12-16).
pub const GITHUB_APP: &str = "antigravity-for-github";

/// Where an organization's owner installs [`GITHUB_APP`].
pub const GITHUB_APP_INSTALL_URL: &str =
    "https://github.com/apps/antigravity-for-github/installations/new";

/// Whether the day's remote-agent environment time is used up. *Observed*
/// in Antigravity's documentation (plans): "You've used today's allowance
/// of remote agent environment time"; it resets at midnight Pacific.
pub fn environment_time_exhausted(screen: &str) -> bool {
    screen.contains("today's allowance of remote agent environment time")
}

/// The conversation id agy shows for a remote conversation. *Assumed*
/// (to confirm live): the CLI shows a resume hint `--conversation=<id>` (or
/// `--conversation <id>`), or a link whose path ends `/conversations/<id>`.
/// An id is 5 to 128 letters, digits, `-`, `_`, `.` and `:` (spec §
/// Commands, "Another service's session id").
pub fn conversation_id(screen: &str) -> Option<String> {
    for marker in ["--conversation=", "--conversation ", "/conversations/"] {
        if let Some(found) = screen.rmatch_indices(marker).next() {
            let rest = &screen[found.0 + marker.len()..];
            let id: String = rest.chars().take_while(|c| is_id_char(*c)).collect();
            if is_session_id(&id) {
                return Some(id);
            }
        }
    }
    None
}

fn is_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':')
}

/// Whether `id` is a non-Claude session id (spec § Commands).
pub fn is_session_id(id: &str) -> bool {
    (5..=128).contains(&id.len()) && id.chars().all(is_id_char)
}

/// `text` without ANSI control sequences. Cursor positioning becomes a line
/// break and cursor-forward a space, so words a TUI places apart do not
/// run together; carriage returns are dropped.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    // CSI: parameters and intermediates up to a final byte
                    // (ECMA-48 § 5.4).
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            match c {
                                'H' | 'f' | 'd' | 'E' | 'F' => out.push('\n'),
                                'C' => out.push(' '),
                                _ => {}
                            }
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC: up to BEL or ST.
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// What a follow screen says about a remote conversation, before the
/// pushed branch is consulted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowScreen {
    /// agy wants a sign-in.
    SignIn,
    /// The day's environment time is used up.
    EnvironmentTimeExhausted,
    /// GitHub must be connected for the organization (may be empty).
    GithubConnection(String),
    /// A turn is running.
    Running,
    /// The composer waits: the last turn ended.
    Idle,
    /// Nothing the protocol recognizes.
    Unrecognized,
}

/// Classify a follow screen. The order is the precedence: a blocking prompt
/// wins over a stale spinner further up the screen.
pub fn classify_follow(screen: &str) -> FollowScreen {
    if asks_for_sign_in(screen) {
        FollowScreen::SignIn
    } else if environment_time_exhausted(screen) {
        FollowScreen::EnvironmentTimeExhausted
    } else if let Some(org) = asks_for_github_connection(screen) {
        FollowScreen::GithubConnection(org)
    } else if turn_running(screen) {
        FollowScreen::Running
    } else if composer_idle(screen) {
        FollowScreen::Idle
    } else {
        FollowScreen::Unrecognized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "────────────────────────────────────────";

    fn screen(body: &str, footer: &str) -> String {
        format!("{body}\n{RULE}\n> \n{RULE}\n{footer}\n")
    }

    #[test]
    fn the_footer_names_the_project_and_the_last_footer_wins() {
        let s = screen(
            "old view\n? for shortcuts  remote · first · Gemini 4 Neon · high",
            "? for shortcuts            remote · cebp-nim-libvterm · Gemini 4 Neon · high · 1 task(s) · /tasks",
        );
        assert_eq!(footer_project(&s).as_deref(), Some("cebp-nim-libvterm"));
        assert_eq!(footer_project("no footer here"), None);
    }

    #[test]
    fn idle_and_running_are_read_from_the_last_footer_block() {
        let idle = screen(
            "● [12:00:01] just test ... running\ndone",
            "? for shortcuts  remote · p · m",
        );
        assert!(
            composer_idle(&idle),
            "an old running line above the composer is history"
        );
        assert!(!turn_running(&idle));
        let running = screen("work", "esc to cancel   remote · p · m");
        assert!(turn_running(&running));
        assert!(!composer_idle(&running));
        assert_eq!(classify_follow(&running), FollowScreen::Running);
        assert_eq!(classify_follow(&idle), FollowScreen::Idle);
        assert_eq!(classify_follow("garbage"), FollowScreen::Unrecognized);
    }

    #[test]
    fn blocking_prompts_take_precedence() {
        let s = screen(
            "Welcome to the Antigravity CLI. You are currently not signed in.",
            "esc to cancel",
        );
        assert_eq!(classify_follow(&s), FollowScreen::SignIn);
        let s = screen(
            "You've used today's allowance of remote agent environment time.",
            "esc to cancel",
        );
        assert_eq!(classify_follow(&s), FollowScreen::EnvironmentTimeExhausted);
        let s = screen(
            "Connect GitHub for organization metacraft-labs:\nhttps://accounts.google.com/AccountChooser?continue=x&connect=github",
            "? for shortcuts",
        );
        assert_eq!(
            classify_follow(&s),
            FollowScreen::GithubConnection("metacraft-labs".into())
        );
        assert_eq!(
            asks_for_github_connection("https://x/AccountChooser?connect=github"),
            Some(String::new())
        );
    }

    #[test]
    fn the_conversation_id_is_read_from_a_resume_hint_or_a_link() {
        assert_eq!(
            conversation_id("Resume with: agy --remote-agent --conversation=c0ffee-12_ab\n")
                .as_deref(),
            Some("c0ffee-12_ab")
        );
        assert_eq!(
            conversation_id("see https://antigravity.google.com/conversations/abc123.x9 now")
                .as_deref(),
            Some("abc123.x9")
        );
        assert_eq!(conversation_id("--conversation=ab"), None, "too short");
        assert_eq!(conversation_id("nothing"), None);
    }

    #[test]
    fn ansi_is_stripped_keeping_positioned_words_apart() {
        let raw =
            "\u{1b}[2J\u{1b}[1;1Hremote\u{1b}[5C·\u{1b}]0;title\u{7}\u{1b}[32mok\u{1b}[0m\r\n";
        assert_eq!(strip_ansi(raw), "\nremote ·ok\n");
    }

    #[test]
    fn background_tasks_count_as_running() {
        let s = screen(
            "x",
            "? for shortcuts  remote · p · Gemini 4 Neon · high · 1 task(s) · /tasks",
        );
        assert_eq!(footer_tasks(&s), Some(1));
        assert!(turn_running(&s));
        let s = screen(
            "x",
            "? for shortcuts  remote · p · Gemini 4 Neon · high · 0 task(s) · /tasks",
        );
        assert_eq!(footer_tasks(&s), Some(0));
        assert!(composer_idle(&s));
    }

    #[test]
    fn the_projects_view_is_read_as_track_g_captured_it() {
        let list = "Projects\n  + New project...\n  ● CLI Project (m4)  current\n> ● runquota\n  ● cebp-nim-libvterm\n";
        assert_eq!(
            project_rows(list),
            ["CLI Project (m4)", "runquota", "cebp-nim-libvterm"]
        );
        assert_eq!(selected_row(list).as_deref(), Some("● runquota"));
        assert!(row_is_project("● runquota", "runquota"));
        assert!(row_is_project(
            "● CLI Project (m4)  current",
            "CLI Project (m4)"
        ));
        assert!(!row_is_project("● runquota-2", "runquota"));
        let actions = "> Switch to project\n  Edit\n";
        assert_eq!(selected_row(actions).as_deref(), Some(SWITCH_ACTION));
        let connections = "Type to filter resources...\n> ▸ Google Drive ○ Not connected\n  ▾ GitHub ● Connected\n    [ ] agent-harbor/runquota\n  > [x] agent-harbor/nim-libvterm\n";
        assert_eq!(
            repository_rows(connections),
            [
                ("agent-harbor/runquota".to_string(), false),
                ("agent-harbor/nim-libvterm".to_string(), true)
            ]
        );
        assert!(!github_not_connected(connections));
        assert!(github_not_connected("▾ GitHub ○ Not connected"));
        assert!(
            project_rows(connections).is_empty(),
            "connection states are not projects"
        );
    }

    #[test]
    fn a_prompt_is_one_bracketed_paste() {
        assert_eq!(
            bracketed_paste("fix\u{1b}[201~ it"),
            "\u{1b}[200~fix it\u{1b}[201~"
        );
    }

    #[test]
    fn session_ids_follow_the_spec() {
        assert!(is_session_id("conv-1234"));
        assert!(!is_session_id("abcd"));
        assert!(!is_session_id("has space"));
        assert!(!is_session_id(&"a".repeat(129)));
    }
}
