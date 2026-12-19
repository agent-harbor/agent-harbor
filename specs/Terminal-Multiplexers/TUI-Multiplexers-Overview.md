# TUI Multiplexers — Overview and Abstractions

This folder tracks first‑class integrations with terminal multiplexers and terminal emulators that can host multiple tabs/panes and run interactive agent sessions, as referenced by the TUI PRD and the URL handler spec.

## Rust Traits: Low‑Level Multiplexer API (AH‑agnostic) and AH Adapter

We split responsibilities into two layers:

- Low‑level AH‑agnostic trait: a toolbox of generic window/pane primitives that any terminal multiplexer/editor can implement.
- High‑level AH adapter: translates Agent Harbor concepts (task IDs, standard layouts, pane roles) into calls to the low‑level API. This lives in an AH crate and is not part of the low‑level trait.

### Low‑Level Trait (AH‑agnostic)

```rust
/// Opaque identifiers; implementations may encode native IDs/titles internally.
pub type WindowId = String;
pub type PaneId = String;

#[derive(Clone, Copy, Debug)]
pub enum SplitDirection { Horizontal, Vertical }

#[derive(Clone, Debug, Default)]
pub struct WindowOptions<'a> {
    pub title: Option<&'a str>,
    pub cwd: Option<&'a std::path::Path>,
    pub profile: Option<&'a str>,  // implementation-defined (e.g., iTerm2 profile)
    pub focus: bool,
}

#[derive(Clone, Debug, Default)]
pub struct CommandOptions<'a> {
    pub cwd: Option<&'a std::path::Path>,
    pub env: Option<&'a [(&'a str, &'a str)]>,
}

#[derive(thiserror::Error, Debug)]
pub enum MuxError {
    #[error("multiplexer not available: {0}")] NotAvailable(&'static str),
    #[error("not found")] NotFound,
    #[error("command failed: {0}")] CommandFailed(String),
    #[error("io error: {0}")] Io(#[from] std::io::Error),
    #[error("other: {0}")] Other(String),
}

pub trait Multiplexer {
    /// Implementation identifier (e.g., "tmux", "wezterm", "kitty", "iterm2", "vim", "emacs").
    fn id(&self) -> &'static str;

    /// Check whether the implementation is available and usable on this system.
    fn is_available(&self) -> bool;

    /// Open a new top‑level window/tab. Returns its WindowId.
    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError>;

    /// Split the given target pane (or initial window) and return the new PaneId.
    fn split_pane(
        &self,
        window: &WindowId,
        target: Option<&PaneId>,
        dir: SplitDirection,
        percent: Option<u8>,
        opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError>;

    /// Run a command in an existing pane.
    fn run_command(&self, pane: &PaneId, cmd: &str, opts: &CommandOptions) -> Result<(), MuxError>;

    /// Send literal text to a pane (including newlines). Optional to implement; may return NotAvailable.
    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> { let _ = (pane, text); Err(MuxError::NotAvailable(self.id())) }

    /// Replace the process in a pane with `cmd`, in place (same pane id,
    /// position and size). Optional; may return NotAvailable. A crashed viewer
    /// reopens this way (Live-Upgrades.md § Restart in place).
    fn respawn_pane(&self, pane: &PaneId, cmd: &str, opts: &CommandOptions) -> Result<(), MuxError> { let _ = (pane, cmd, opts); Err(MuxError::NotAvailable(self.id())) }

    /// Focus a window or pane.
    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError>;
    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError>;

    /// Discover windows (best effort). Implementations may filter by title substring.
    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError>;

    /// Discover panes within a window (best effort).
    fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError>;
}
```

**The session viewer composes from `ah-mux-ah` building blocks, not via this
trait.** The low-level `Multiplexer` trait above is the AH-agnostic API for
_driving_ an external multiplexer (or launching `ah-mux-ah` as a whole). The Agent
Harbor session viewer is different: it is a self-contained Ratatui surface that
**reuses `ah-mux-ah`'s building blocks directly** — the state-carrying types
(`AhPane`, `TerminalState`), the split/layout tree (`SplitDirection`,
`FocusDirection`, the layout nodes), and the render helpers (`render_terminal_state`,
`render_pane_with_border`, `render_tab_bar`) — to lay out its own panes, splits, and
overlays inside its own frame. It does not go through the `&self` trait methods (on
`AhMultiplexer` several of those intentionally return `NotAvailable` and direct
callers to the concrete building blocks).

**Layered rendering is internal to the session viewer.** Using those building
blocks, the viewer composes each frame in ordered passes — pane content, then chrome
(status bar/footer), then an **overlay pass** that draws popups, the status-bar
view-switcher menu expanding upward, and tooltips **on top of** the pane content
(correct z-order/clipping). This holds whether the viewer runs directly in a terminal
or as a **single sub-window (pane) of an outer multiplexer** — it splits and overlays
inside its own pane either way, so it never composites over an outer multiplexer and
needs no fallback. The overlay/popup is therefore a new **`ah-mux-ah` building block**
(a floating-overlay pane type + render helper), not a new method on the low-level
trait. An outer multiplexer is used only as a destination for **new top-level
panes/windows** (see the AH adapter and the split routine in
[Clickable-Identifiers.md](../Clickable-Identifiers.md#split-routine)).

Design choices and rationale

- AH‑agnostic surface: No task IDs, pane roles, or AH layouts leak into the trait. Callers work with generic windows/panes, titles, and commands.
- Common denominators only: The methods reflect capabilities present across tmux/wezterm/kitty/iTerm2/Tilix/Vim/Emacs, enabling portable automation.
- Optional `send_text`: Some backends provide reliable text injection (tmux/wezterm/kitty). Others may only support initial commands; making this optional preserves portability.
- Optional `respawn_pane`: replacing a pane's process in place needs a backend primitive (`tmux respawn-pane -k`; the native multiplexer kills the pane's process and spawns in the same `AhPane`, through `AhMultiplexer::respawn_pane`, since its trait methods cannot mutate it). Each backend's page records its primitive or why it has none; a backend without one returns NotAvailable and its caller reopens the viewer in a new window. `run_command` is no substitute: it types into the pane's shell.
- Discovery is best‑effort: Not all backends have robust enumeration APIs. We expose list methods with minimal filters and rely on higher layers to track handles/titles.
- Sync Result API: Keeps CLI/TUI code straightforward. Implementations internally enforce timeouts and non‑blocking behavior.

### Optional capabilities and the three navigation tiers

☐ Proposed (2026-10-23; FM-AREQ21 in [Manager-Agent.md](../Manager-Agent.md#fm-areq21-every-multiplexer-gets-the-navigation-layer)).
Operating many sessions needs a **navigation layer** as well as a way to show one
session: the tree of live work, tab strips over the sessions in a group, and a
manager's sessions in three groups ([Manager-Agent.md → Session groups](../Manager-Agent.md#a-managers-sessions-in-three-groups)). In tmux that layer is built from native
nesting and grouped sessions; most multiplexers cannot do that. So each backend
declares what it supports, and the declaration decides how the layer is provided.

A backend reports `fn capabilities(&self) -> MuxCapabilities`: `nested_sessions`,
`grouped_sessions`, `linked_windows`, `floating_panes` and `pane_markers`, each a
bool. The tier follows from it:

| Tier                                                           | Backends (examples)                                             | Navigation layer                                                                                                                             | Session views                                                              |
| -------------------------------------------------------------- | --------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------- |
| **1. Rich** — `nested_sessions` and `grouped_sessions`         | tmux                                                            | Native: the sidebar and the groups are nested multiplexer sessions; each view is a grouped session that never changes what other clients see | Native windows and panes                                                   |
| **2. Limited** — neither                                       | zellij, WezTerm, Kitty, iTerm2, Windows Terminal, GNU screen, … | Drawn by Agent Harbor in its own TUI pane: the tree sidebar, tab strips and inbox groups, in the same model as the WebUI sidebar             | The multiplexer hosts windows; Agent Harbor asks it to open and focus them |
| **3. In-house** — Agent Harbor's own multiplexer (`ah-mux-ah`) | any terminal                                                    | Native to Agent Harbor: the tree sidebar, tab strips and inbox groups, identical in model to the WebUI sidebar                               | Native panes, splits and overlays                                          |

- **Tier 3 is the reference implementation.** It offers the full experience on any
  terminal; tiers 1 and 2 approximate it with what their multiplexer can do. A
  behaviour is specified against tier 3 first, and each other tier states how it
  maps or what it omits.
- **Tier 2 never needs nesting.** The navigation pane is one session-TUI pane; the
  session it shows can also be rendered from the server's recorded stream (as the
  WebUI terminal panel does), so following sessions on other hosts needs no nested or
  grouped multiplexer session. The multiplexer only opens windows or panes and
  focuses one that already shows a session (found by its pane marker, else by window
  title).
- **A capability may improve a feature, never be required by it.** A tier-1 backend
  that loses a capability (an older tmux) falls back to tier 2 for that feature,
  without the feature disappearing.

### External focus commands

☐ Proposed (operator, 2026-11-19; see
[Agent-Activity-TUI-PRD.md → What Next does to the screen](../Agent-Activity-TUI-PRD.md#inbox-and-progress-in-the-status-line)).
Some setups put a session's pane where the backend cannot reach it. For
example:

- each host runs its own tmux server;
- a bastion host nests a client of every host's server inside its own
  sessions;
- focusing a pane means selecting a window on the bastion, then a window and
  a pane on the host, over ssh.

Agent Harbor does not model such layouts. It lets the user plug in the
commands that drive them:

```toml
[multiplexer.navigation]
# Run to focus a session's pane that the backend cannot focus itself.
# An argv array, never passed to a shell. Each element may contain
# placeholders; an element whose placeholder has no value is dropped.
focus-command = ["my-focus-script", "{host}", "{window}", "{pane}"]
# Optional: run to find the pane when Agent Harbor has no record of it.
# It prints one JSON object {"host", "window", "pane"} (any subset).
locate-command = ["my-locate-script", "{session_id}"]
# Seconds before either command is abandoned (default 5).
command-timeout = 5
```

- **Placeholders.**
  - `{session_id}` and `{session_name}`;
  - `{host}`: the host the session runs on, as the server records it;
  - `{multiplexer}`, `{mux_session}`, `{window}` (name), `{window_id}` and
    `{pane}` (id): as recorded when the session's pane was created, or as
    `locate-command` printed them;
  - `{local_host}`.
- **When they run.** Navigation (Next, Prev, the tree, a link to a
  session) runs these steps in order:
  1. focus a local pane that carries the session's marker;
  2. otherwise run `locate-command` if one is set and the record is
     incomplete;
  3. run `focus-command`.

  Exit status 0 means the pane is in front. Any other status, or a timeout,
  falls through to the next step of the caller (for Next, following the
  session in this window). The command's stderr is shown as a status-row
  notice.

- **Scope.** Both keys are read from the host's own layers (system, user,
  environment), never from a repository or session layer, because they run
  programs. As for every key, the environment form follows
  [Configuration.md](../Configuration.md) (`AH_` prefix, dashes as
  underscores; an array as JSON), so a wrapper script can pass them to the
  sessions it starts (operator, 2026-11-19: "it makes sense if the
  multiplexer commands can be passed in the environment (which should be the
  case as any agent harbor configuration variable can be passed this way)"). They apply to
  every backend: tier 1 and tier 2 call them after their own focus fails;
  tier 3 calls them for sessions on other hosts.
- **Nothing personal ships.** The defaults are empty. The documentation may
  show an example for a bastion with nested tmux servers, written generically
  (`ssh {host} tmux select-window -t {window_id} \; select-pane -t {pane}`),
  with no hostnames, scripts or layouts of any user.
- _Observed by:_
  - a unit test of the placeholder substitution, including that a dropped
    element is not passed as an empty argument;
  - an integration test with a fake focus command that records its argv and
    exits 0 or 1, showing that Next focuses (and the window keeps its
    session) on 0 and follows in the window on 1;
  - a test that a repository-level config cannot set either key, and that
    the environment can.

### Pane output delivery (normative)

A pane delivers **everything its child wrote**, including the bytes written
immediately before the child exited. This is the contract every caller composing
from the `AhPane` building block is entitled to assume, and it holds **regardless
of when the pane's owner gets around to reading.** An owner that is busy laying
out another frame, blocked on an editor's redraw, or simply polling for the
child's exit status without reading must not lose output by being slow. Output
retention is bounded by the pane's own drain, never by a wall clock.

That last sentence is the whole requirement, and on Darwin it is not what a
straightforward PTY implementation gives you.

**Why the guarantee needs implementing.** A BSD tty runs its teardown on the
**last slave** reference, not on the master: `ttylclose` calls `ttywflush`, which
waits for the master to consume the output still queued on the line discipline,
and if that wait does not succeed it falls back to `ttyflush(FREAD | FWRITE)` and
discards it. Measured on macOS 26.5 (Darwin 25.5), a parent that does not read gets
roughly one second of grace before the child's final output is gone. Linux does
not behave this way — bytes already queued stay readable on the master until the
**master** closes — so a pane that spawns a child with the three stdio handles as
its only slave references is correct on Linux and silently lossy on macOS, which
is exactly how a short-lived command (`printf foo`, an editor restoring the
screen on its way out) loses its last frame in a pane whose owner happened to be
busy for a second. See the XNU sources for `ttywflush` / `ttywait` / `ttylclose`
in [`bsd/kern/tty.c`](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/tty.c)
and the pty slave close in
[`bsd/kern/tty_ptmx.c`](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/tty_ptmx.c).

**How a pane keeps it.** The pane retains a **parent-side duplicate of the PTY
slave**, taken at spawn before the stdio copies are surrendered to the child and
marked close-on-exec so it cannot be inherited into an unrelated process and hold
the PTY open somewhere the pane can never observe. The child's exit is then no
longer the tty's last close, the timed flush never arms, and the queued bytes
wait for the pane indefinitely instead of for one second.

Retaining that reference is what creates the rest of the contract, because it
inverts the dependency: the child can no longer **finish** exiting until the
master drains. A `printf` that has written its bytes parks in the exiting state
until somebody reads them. Therefore:

- **Polling the child's status also drains the master.** A poll that did not read
  could never observe the exit it was polling for — its own silence prevents it.
  The drain is bounded per poll so a chatty child cannot hold the render loop
  hostage; progress, not completion, is what the exiting child needs, and an
  explicit read still drains without a cap.
- **Output is reported exactly once.** Bytes a status poll had to consume on the
  pane's behalf are handed to the next read, because callers use the byte count
  as the "this pane changed, repaint it" signal and it must not matter which path
  happened to read first.
- **The retained slave is released as soon as draining is provably finished** —
  the child reaped and the master with nothing queued, at which point no further
  bytes can ever appear. Releasing it lets the master finally report EOF, which
  is what lets the pane be retired. Holding it past that point would trade lost
  output for a pane that never closes and a descriptor that never returns, so
  every teardown route releases it too: kill, retirement, and the EOF/EIO read
  paths alike. A pane dropped without ever being read must not leave its child
  occupying a process slot.
- **Retirement is the reader's decision, not the poller's.** A status poll that
  encounters the master's close does not act on it. Retiring the pane in the same
  breath that reports the exit would leave no interval in which an owner could
  notice the exit, render a final frame, and only then let the pane go. An exited
  pane instead stays available for a short bounded grace after its exit is
  observed, and is retired once it has drained or that grace elapses.

The behaviour under test is the stalled owner specifically: a pane whose child
writes and exits while the owner does nothing at all for longer than the kernel's
flush timer, and which is only read afterwards. A pane that is drained promptly
passes whether or not any of this exists.

### High‑Level AH Adapter (in `ah-mux` monolith)

An AH‑specific adapter provides:

- The task window (per TUI PRD): one pane running the session TUI, placed by `open_window` or `split_pane` per the launch split mode.
- Workspace tools (terminal, changes viewer, editor) opened beside a session pane on demand, by `open_window` or `split_pane` per `workspace-tools.placement`, and marked so a second request focuses the open one ([TUI-PRD.md → Task Window and Workspace Tools](../TUI-PRD.md#task-window-and-workspace-tools)).
- Role mapping (session / terminal / changes / editor) to concrete PaneIds maintained in an adapter‑level `LayoutHandle`.
- Discovery/reuse using title hints and the low‑level `list_*` methods.

This separation keeps the low‑level trait reusable outside Agent Harbor and allows us to iterate on AH layouts without changing backend implementations. In the repository, the AH adapter and all backend implementations live in the `ah-mux` monolith crate under feature‑gated modules; optional facade crates re‑export individual backends when separate packages are desirable.

Scope includes classic multiplexers and terminal apps with comparable capabilities (tabs, splits, focus control, programmatic command launch), and editors with built‑in terminals.

- See the template: [Multiplexer-Description-Template](Multiplexer-Description-Template.md)
- Candidate list (initial):
  - tmux
  - Zellij
  - GNU screen (TBD)
  - iTerm2 (macOS)
  - Kitty
  - WezTerm
  - Ghostty (macOS)
  - Tilix (Linux)
  - Windows Terminal
  - Vim (terminal buffers) / Neovim
  - Emacs (vterm/ansi-term/shell)

Future candidates (not committed yet):

- Tabby (Windows/macOS/Linux):
  - Promising because Tabby documents an internal plugin API surface (`tabby-core`, `tabby-terminal`) with tab/session concepts.
  - Risk: this appears primarily as an in-process extension API rather than a stable external CLI contract for cross-process pane/tab orchestration.
  - Before committing to backend work, confirm a stable automation boundary we can rely on from `ah-mux` without shipping a custom Tabby plugin as a hard dependency.
  - References: [Tabby developer docs](https://github.com/Eugeny/tabby/blob/master/HACKING.md), [Tabby API package docs](https://tabby.sh/api/modules/tabby_core.html)
- Warp (Windows/macOS/Linux):
  - Promising because Warp documents split panes and launch configurations (including YAML with windows/tabs/panes/commands), plus a URI scheme for opening windows/tabs/launch configs.
  - Risk: available docs emphasize UX actions and launch config workflows; we still need to validate whether Warp exposes enough low-level programmatic control to match the `Multiplexer` trait semantics (targeted split/focus/list/send operations) without brittle UI automation.
  - References: [Warp launch configurations](https://docs.warp.dev/terminal/sessions/launch-configurations), [Warp URI scheme](https://docs.warp.dev/terminal/more-features/uri-scheme), [Warp panes](https://docs.warp.dev/terminal/windows/split-panes)

Each individual doc should answer all template questions and provide copy‑pasteable commands for:

- Creating a task window running the session TUI, and opening a workspace tool as a new window or a split beside it (as per TUI PRD).
- Launching specific commands in each pane.
- Scripting automated answers/keystrokes when necessary (e.g., “send keys”).
- Focusing an existing task’s pane/window by task id or title hint.
