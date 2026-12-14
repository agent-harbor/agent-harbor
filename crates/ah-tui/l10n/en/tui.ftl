## Keyboard operations: the descriptions the TUI shows in its shortcut help
## and hints (specs/Localization.md § TUI). One message per KeyboardOperation.
##
## For translators: each message names what a keyboard shortcut does, shown
## next to its keys in the `?` help, the command palette and the footer. Write
## it as a short command in the imperative ("Open …", "Move cursor …"), as the
## English does. "Task", "session", "workspace", "branch", "snapshot" and
## "pane" are Agent Harbor terms (l10n/terms/<locale>.toml); "Agent Harbor",
## "AH", "TUI" and "VCS" stay as written.

tui-keyboard-move-to-beginning-of-line = Move cursor to beginning of line
tui-keyboard-move-to-end-of-line = Move cursor to end of line
tui-keyboard-move-forward-one-character = Move cursor forward one character
tui-keyboard-move-backward-one-character = Move cursor backward one character
tui-keyboard-move-to-next-line = Move cursor to next line
tui-keyboard-move-to-previous-line = Move cursor to previous line
tui-keyboard-move-forward-one-word = Move cursor forward one word
tui-keyboard-move-backward-one-word = Move cursor backward one word
tui-keyboard-move-to-beginning-of-sentence = Move cursor to beginning of sentence
tui-keyboard-move-to-end-of-sentence = Move cursor to end of sentence
tui-keyboard-scroll-down-one-screen = Scroll viewport down
tui-keyboard-scroll-up-one-screen = Scroll viewport up
tui-keyboard-recenter-screen-on-cursor = Recenter screen on cursor
tui-keyboard-move-to-beginning-of-document = Move cursor to beginning of document
tui-keyboard-move-to-end-of-document = Move cursor to end of document
tui-keyboard-move-to-beginning-of-paragraph = Move cursor to beginning of paragraph
tui-keyboard-move-to-end-of-paragraph = Move cursor to end of paragraph
tui-keyboard-go-to-line-number = Open go to line dialog
tui-keyboard-move-to-matching-parenthesis = Jump to matching parenthesis
tui-keyboard-delete-character-forward = Delete character forward
tui-keyboard-delete-character-backward = Delete character backward
tui-keyboard-delete-word-forward = Delete word forward
tui-keyboard-delete-word-backward = Delete word backward
tui-keyboard-delete-to-end-of-line = Delete to end of line
tui-keyboard-cut = Cut selection
tui-keyboard-copy = Copy selection
tui-keyboard-paste = Paste
tui-keyboard-cycle-through-clipboard = Cycle clipboard entries
tui-keyboard-transpose-characters = Transpose characters
tui-keyboard-transpose-words = Transpose words
tui-keyboard-undo = Undo last edit
tui-keyboard-redo = Redo last edit
tui-keyboard-open-new-line = New line
tui-keyboard-indent-or-complete = Launch task
tui-keyboard-move-to-next-field = Next field
tui-keyboard-move-to-previous-field = Previous field
tui-keyboard-delete-to-beginning-of-line = Delete to beginning of line
# Closes the open overlay (a dialog, the help, the palette) and returns to the
# view under it; it does not quit Agent Harbor. Translate as "close", not "exit".
tui-keyboard-dismiss-overlay = Quit
tui-keyboard-toggle-insert-mode = Toggle insert/overwrite mode
tui-keyboard-increment-value = Increment value
tui-keyboard-decrement-value = Decrement value
tui-keyboard-uppercase-word = Uppercase word
tui-keyboard-lowercase-word = Lowercase word
tui-keyboard-capitalize-word = Capitalize word
tui-keyboard-justify-paragraph = Justify paragraph
tui-keyboard-join-lines = Join lines
tui-keyboard-move-to-next-snapshot = Move to next snapshot
tui-keyboard-move-to-previous-snapshot = Move to previous snapshot
tui-keyboard-bold = Toggle bold formatting
tui-keyboard-italic = Toggle italic formatting
tui-keyboard-underline = Toggle underline formatting
tui-keyboard-toggle-comment = Toggle comment
tui-keyboard-duplicate-line-selection = Duplicate line or selection
tui-keyboard-move-line-up = Move line up
tui-keyboard-move-line-down = Move line down
tui-keyboard-indent-region = Indent region
tui-keyboard-dedent-region = Dedent region
tui-keyboard-incremental-search-forward = Search tasks
tui-keyboard-incremental-search-backward = Incremental search backward
tui-keyboard-find-and-replace = Find and replace
tui-keyboard-find-and-replace-with-regex = Find and replace with regex
tui-keyboard-find-next = Find next match
tui-keyboard-find-previous = Find previous match
tui-keyboard-set-mark = Set mark for selection
tui-keyboard-select-all = Select all text
tui-keyboard-select-word-under-cursor = Select word under cursor
tui-keyboard-navigate-up = Navigate up
tui-keyboard-navigate-down = Navigate down
tui-keyboard-navigate-left = Navigate left
tui-keyboard-navigate-right = Navigate right
tui-keyboard-draft-new-task = New task
tui-keyboard-new-conversation = New conversation
tui-keyboard-show-launch-options = Launch options
tui-keyboard-launch-and-focus = Launch task and focus
tui-keyboard-launch-in-split-view = Launch task in split view
tui-keyboard-launch-in-split-view-and-focus = Launch task in split view and focus
tui-keyboard-launch-in-horizontal-split = Launch task in horizontal split
tui-keyboard-launch-in-vertical-split = Launch task in vertical split
tui-keyboard-activate-current-item = Launch task
tui-keyboard-delete-current-task = Delete current task
tui-keyboard-share-session = Share session
tui-keyboard-open-account-limits = Account limits
# Moves the focus to the dashboard; shown as the name of the place it goes to.
tui-keyboard-focus-dashboard = Dashboard
tui-keyboard-close-session-to-dashboard = Close session, return to dashboard
tui-keyboard-open-repository-switcher = Open repository switcher
tui-keyboard-open-branch-switcher = Open branch switcher
tui-keyboard-toggle-context-sidebar = Toggle the context sidebar
tui-keyboard-cycle-verbosity = Cycle the activity verbosity
tui-keyboard-show-context-breakdown = Show the context breakdown
tui-keyboard-show-cost-breakdown = Show the session cost
tui-keyboard-show-version-popup = Show the Agent Harbor versions
tui-keyboard-show-account-popup = Show the session's account
tui-keyboard-toggle-real-cost = Show real cost
tui-keyboard-toggle-agent-activity-ui = Switch between the agent's TUI and the AH TUI
tui-keyboard-open-view-switcher = Open the view switcher sub-menu
tui-keyboard-show-execution-follower = Show sandbox execution follower pane
tui-keyboard-ah-leader = Leader for Agent Harbor commands in the live recorder
tui-keyboard-open-command-palette = Show all commands
tui-keyboard-switch-to-ah-tui = Switch to the AH TUI
tui-keyboard-open-workspace-terminal = Open (or focus) a terminal in the task's workspace
tui-keyboard-open-workspace-changes = Open (or focus) the configured VCS changes viewer on the task's branch
tui-keyboard-open-workspace-editor = Open (or focus) the configured editor on the task's workspace
tui-keyboard-open-new-workspace-terminal = Open another terminal
tui-keyboard-open-new-workspace-changes = Open another changes viewer
tui-keyboard-open-new-workspace-editor = Open another editor
tui-keyboard-inbox-next = Next in inbox
tui-keyboard-inbox-prev = Previous in inbox
tui-keyboard-show-recorded-changes = Open the recorded-changes management modal
tui-keyboard-scroll-up-three-lines = Scroll the session view up three lines
tui-keyboard-scroll-down-three-lines = Scroll the session view down three lines
tui-keyboard-mux-split-horizontal = Split pane horizontally
tui-keyboard-mux-split-vertical = Split pane vertically
tui-keyboard-mux-focus-left = Focus pane to the left
tui-keyboard-mux-focus-right = Focus pane to the right
tui-keyboard-mux-focus-up = Focus pane above
tui-keyboard-mux-focus-down = Focus pane below
tui-keyboard-mux-close-focused-pane = Close focused pane
tui-keyboard-mux-toggle-zoom = Toggle pane zoom
tui-keyboard-mux-new-tab = Create new tab
tui-keyboard-mux-close-tab = Close current tab
tui-keyboard-mux-next-tab = Switch to next tab
tui-keyboard-mux-previous-tab = Switch to previous tab
tui-keyboard-mux-switch-to-tab1 = Switch to tab 1
tui-keyboard-mux-switch-to-tab2 = Switch to tab 2
tui-keyboard-mux-switch-to-tab3 = Switch to tab 3
tui-keyboard-mux-switch-to-tab4 = Switch to tab 4
tui-keyboard-mux-switch-to-tab5 = Switch to tab 5
tui-keyboard-mux-switch-to-tab6 = Switch to tab 6
tui-keyboard-mux-switch-to-tab7 = Switch to tab 7
tui-keyboard-mux-switch-to-tab8 = Switch to tab 8
tui-keyboard-mux-switch-to-tab9 = Switch to tab 9

## Labels the dashboard, the settings dialog and the launch options modal share
## (lanes tui-b and tui-c): one message each, used from more than one call site
## (specs/Localization.md § Message API, "Which form where").

# Option name: the agent's user-interface style (native client or Agent Harbor's).
tui-label-agent-ui-style = Agent UI Style
# Option value of Agent UI Style: the agent's own (native) interface.
tui-label-agent-ui-style-native = Native
# Option name: whether arena runs ask the user (interactive) or not.
tui-label-arena-mode = Arena Mode
# Option value of Arena Mode.
tui-label-arena-mode-interactive = Interactive
# Option value of Arena Mode.
tui-label-arena-mode-non-interactive = Non-Interactive
# A key hint's action: move the selection.
tui-label-hint-select = select
# A count of list entries (environment variables, labels).
tui-label-item-count =
    { $count ->
        [one] { $count } item
       *[other] { $count } items
    }
# Heading over a list of keyboard shortcuts.
tui-label-keyboard-shortcuts = Keyboard Shortcuts
# The dashboard's button that opens the account limits.
tui-label-limits = Limits
# Option name: the agent's output format.
tui-label-output-format = Output Format
# Option name: the sandbox profile a task runs under.
tui-label-sandbox-profile = Sandbox Profile
# Label before the configuration-scope choice (User, Project, …).
tui-label-scope = Scope:
# The settings dialog's title.
tui-label-settings = Settings
# Option name: how the task's working copy is made.
tui-label-working-copy-mode = Working Copy Mode

## Labels the TUI shows from more than one place (specs/Localization.md
## § Which form where).

# The account limits page while it reads its first list of accounts.
tui-account-limits-reading = Reading the account limits…
# A state the account limits page cannot name (an availability or a sign-in
# state it does not know).
tui-account-limits-unknown = unknown
# The weekly usage-limit window: its name in the row detail, and the column
# header when the table is too narrow for "Weekly limit".
tui-account-limits-weekly = Weekly
# A key hint: the arrow and j/k keys move the selection. Shown after the keys,
# as in "j/k move".
tui-key-hint-move = move
# The live recorder's leader-mode rows: the session's context breakdown, shown
# after its key ("c Context").
tui-leader-context = Context
# The live recorder's leader-mode rows: the session's cost, shown after its key
# ("$ Cost").
tui-leader-cost = Cost
# The LLM traffic view: the response tab's title and the heading of the
# response in the conversation tab.
tui-llm-traffic-response = Response
