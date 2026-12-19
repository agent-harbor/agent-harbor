/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The composer's autocomplete: the one ViewModel behind every instructions
 * composer of the WebUI (the new-conversation page, the task page's
 * follow-up, the Manager popup), drawn by the one `AutocompleteMenu` view
 * (specs/WebUI-PRD.md "Autocomplete System", WAC-AREQ1..WAC-AREQ8, which
 * follows specs/Task-Entry-TUI-PRD.md §6.1 and the token rules of
 * specs/CLI/completion.md "ah autocomplete").
 *
 * Framework-free: the composer reports its text and caret (`update`) and its
 * keys (`keydown`); the VM finds the trigger token under the caret, asks the
 * completion service (the server's `GET /api/v1/autocomplete`, WAC-AREQ6)
 * and answers with the menu's state and the edits a key makes. Listeners are
 * told of every change (`subscribe`), so a view can keep a signal of it.
 *
 * The composer's mode (`new-task` or `session`) decides which triggers are
 * live and what the server completes against (WAC-AREQ2): a new task
 * completes against the chosen repository's checkout; a running session
 * against the session's own workspace, with the agent's slash commands.
 */

import { format, t } from '../l10n';

// =============================================================================
// Types
// =============================================================================

/**
 * Where the composer sends what is typed (WAC-AREQ2): a new task or
 * conversation (the new-conversation page, the dashboard's draft), or a
 * running session (the task page's follow-up, the Manager popup).
 */
export type ComposerMode = 'new-task' | 'session';

/**
 * What a trigger completes (the server's `trigger` values, API.md
 * "Composer Autocomplete"):
 * - `at`: `@` workspace files (VCS-tracked, fuzzy, basename bonus);
 * - `slash`: `/` the repository's workflows (a new task), or the session's
 *   agent commands and then the workflows (a running session);
 * - `backtick`: `` ` `` shell commands (a new task only: the dashboard's
 *   command palette, specs/CLI/completion.md);
 * - `term`: workspace terms for a plain word (the TUI's
 *   `WorkspaceTermsEnumerator`; off unless the deployment turns it on).
 *
 * The TUI's `/` and `~` filesystem paths complete the operator's own
 * machine; the browser's composer has none, so they are the TUI's only
 * (WAC-AREQ2).
 */
export type TriggerKind = 'at' | 'slash' | 'backtick' | 'term';

/** What kind of thing one completion is; the menu shows it as an icon and a word. */
export type CompletionKind =
  | 'workspace-file'
  | 'file'
  | 'directory'
  | 'workflow'
  | 'agent-command'
  | 'command'
  | 'term';

/** One row of the menu. */
export interface CompletionItem {
  /** What the row shows (a path, a workflow's name, a command). */
  label: string;
  /**
   * What replaces the token, the trigger included (`@src/main.rs`,
   * `/review`): the server's contract (specs/CLI/completion.md).
   */
  replacement: string;
  kind: CompletionKind;
  /** A second line: a workflow's description, a command's summary. */
  detail?: string;
  /** Ranking, higher first; the server's order is kept. */
  score: number;
}

/** What the composer completes against (WAC-AREQ2). */
export interface CompletionContext {
  mode: ComposerMode;
  /** The repository a new task names (the draft's or the workspace's). */
  repositoryId?: string;
  /** The repository by its remote URL, when its id is not known (a session's `vcs.repo_url`). */
  repositoryUrl?: string;
  /** The branch a new task starts from. */
  branch?: string;
  /** The workspace a new conversation belongs to (WHOME-AREQ4 names no repository). */
  workspaceId?: string;
  /** The running session the follow-up goes to. */
  sessionId?: string;
}

export interface CompletionRequest {
  context: CompletionContext;
  trigger: TriggerKind;
  /** The text after the trigger up to the caret, the trigger excluded. */
  needle: string;
  limit: number;
}

/**
 * The service's answer: the candidates, or why there are none to ask for
 * (no repository chosen, the server lacks the route, the request failed):
 * the menu says so instead of staying silent (WAC-AREQ7).
 */
export type CompletionResult =
  | { status: 'ok'; items: CompletionItem[] }
  | { status: 'unavailable'; reason: string };

/** The completion service: live, the REST route; in stories, a stand-in. */
export interface ComposerAutocompleteService {
  complete(request: CompletionRequest, signal?: AbortSignal): Promise<CompletionResult>;
  /**
   * The operator's earlier prompts in this context, newest first (↑ in an
   * empty composer, Task-Entry-TUI-PRD §3.1 `keys:history-prev`; WAC-AREQ5).
   * Absent or unavailable: ↑ moves the caret only.
   */
  history?(context: CompletionContext, signal?: AbortSignal): Promise<HistoryResult>;
}

export type HistoryResult =
  | { status: 'ok'; prompts: string[] }
  | { status: 'unavailable'; reason: string };

/** A trigger the mode offers (WAC-AREQ2's table). */
export interface TriggerSpec {
  kind: TriggerKind;
  /** The character that opens it; none for `term`. */
  char: string;
  /** The fewest needle characters before the menu opens. */
  minNeedle: number;
  /** What the menu's header calls the source. */
  title: string;
}

/**
 * The triggers each mode offers (WAC-AREQ2; specs/Task-Entry-TUI-PRD.md §3.1
 * and §6.1.1, specs/CLI/completion.md). `@` needs one character, as the TUI's
 * dashboard; `/` opens on the trigger with the cached list. The backtick
 * shell palette is the new task's only (a running agent is not a shell);
 * workspace terms are added by `terms: true`.
 */
export function triggersFor(mode: ComposerMode, options: { terms?: boolean } = {}): TriggerSpec[] {
  const common: TriggerSpec[] = [
    {
      kind: 'at',
      char: '@',
      minNeedle: 1,
      title: format(t({ ctx: 'autocomplete source' })`Files`),
    },
    {
      kind: 'slash',
      char: '/',
      minNeedle: 0,
      title:
        mode === 'session'
          ? format(t`Agent commands and workflows`)
          : format(t({ ctx: 'autocomplete source' })`Workflows`),
    },
  ];
  const shell: TriggerSpec[] =
    mode === 'new-task'
      ? [{ kind: 'backtick', char: '`', minNeedle: 0, title: format(t`Shell commands`) }]
      : [];
  const terms: TriggerSpec[] = options.terms
    ? [{ kind: 'term', char: '', minNeedle: 2, title: format(t`Workspace terms`) }]
    : [];
  return [...common, ...shell, ...terms];
}

/** The trigger token under the caret. */
export interface ActiveToken {
  trigger: TriggerSpec;
  /** Offset of the trigger character (of the word, for `term`). */
  start: number;
  /** Offset just past the token: the end of its non-space run. */
  end: number;
  /** The text after the trigger up to the caret. */
  needle: string;
}

/**
 * Finds the trigger token under the caret (specs/CLI/completion.md "Token
 * rules"): a trigger counts only at a token start (the line's start, or after
 * whitespace, `"` or `'`), so `src/lib.rs` and `user@example.com` open
 * nothing; the needle runs from the trigger to the caret and may hold `/` and
 * `.`; `//` is no token.
 */
export function findToken(
  text: string,
  caret: number,
  triggers: TriggerSpec[],
): ActiveToken | null {
  if (caret < 0 || caret > text.length) return null;
  let start = caret;
  while (start > 0 && !/[\s"']/.test(text[start - 1]!)) start--;
  let end = caret;
  while (end < text.length && !/\s/.test(text[end]!)) end++;
  const token = text.slice(start, caret);
  if (token.length === 0) return null;
  const char = token[0]!;
  const trigger = triggers.find(spec => spec.char !== '' && spec.char === char);
  if (trigger) {
    const needle = token.slice(1);
    if (trigger.kind === 'slash' && needle.startsWith('/')) return null;
    if (needle.length < trigger.minNeedle) return null;
    return { trigger, start, end, needle };
  }
  const term = triggers.find(spec => spec.kind === 'term');
  if (term && /^[A-Za-z_][\w-]*$/.test(token) && token.length >= term.minNeedle) {
    return { trigger: term, start, end, needle: token };
  }
  return null;
}

/**
 * A fuzzy score for stand-ins and tests (the server ranks the live rows): -1
 * when the needle's characters do not appear in order; else higher for a
 * prefix, a basename match and consecutive runs.
 */
export function fuzzyScore(needle: string, label: string): number {
  const n = needle.toLowerCase();
  const l = label.toLowerCase();
  if (!n) return 0;
  const base = l.slice(l.lastIndexOf('/') + 1);
  let score = 0;
  let at = -1;
  let run = 0;
  for (const ch of n) {
    const next = l.indexOf(ch, at + 1);
    if (next < 0) return -1;
    run = next === at + 1 ? run + 1 : 0;
    score += 1 + run * 2;
    at = next;
  }
  if (l.startsWith(n)) score += 40;
  if (base.startsWith(n)) score += 32;
  else if (base.includes(n)) score += 16;
  return score;
}

/** The longest common prefix of `values`, compared case-insensitively. */
function commonPrefix(values: string[]): string {
  if (values.length === 0) return '';
  let prefix = values[0]!;
  for (const value of values.slice(1)) {
    let i = 0;
    while (
      i < prefix.length &&
      i < value.length &&
      prefix[i]!.toLowerCase() === value[i]!.toLowerCase()
    )
      i++;
    prefix = prefix.slice(0, i);
    if (!prefix) break;
  }
  return prefix;
}

/**
 * The ghost text after the typed token (Task-Entry-TUI-PRD §6.1.2): the
 * continuation every candidate shares, then the rest of the shortest
 * candidate. Only candidates that extend what was typed count. While a row
 * is selected by the arrows, the ghost mirrors that row.
 */
export interface GhostText {
  shared: string;
  shortest: string;
}

export function ghostTextFor(typed: string, replacements: string[]): GhostText | null {
  const lower = typed.toLowerCase();
  const rests = replacements
    .filter(r => r.toLowerCase().startsWith(lower) && r.length > typed.length)
    .map(r => r.slice(typed.length));
  if (rests.length === 0) return null;
  const shared = commonPrefix(rests);
  const shortestRest = rests.reduce((a, b) => (b.length < a.length ? b : a));
  const shortest = shortestRest.slice(shared.length);
  return shared || shortest ? { shared, shortest } : null;
}

// =============================================================================
// State
// =============================================================================

export type MenuStatus = 'closed' | 'loading' | 'ready' | 'empty' | 'unavailable';

export interface AutocompleteState {
  status: MenuStatus;
  /** The token the menu completes; null while closed. */
  token: ActiveToken | null;
  items: CompletionItem[];
  /** The highlighted row; -1 before the arrows moved. */
  selected: number;
  /** Why nothing can be offered (`unavailable`). */
  reason: string | null;
  ghost: GhostText | null;
}

/** A change to the composer's text the VM asks for (an accepted completion). */
export interface TextEdit {
  text: string;
  caret: number;
}

/** What `keydown` did with a key. */
export interface KeyResult {
  /** The VM took the key: the composer must not act on it (preventDefault). */
  handled: boolean;
  edit?: TextEdit;
}

export interface KeyInput {
  key: string;
  shiftKey?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
  altKey?: boolean;
  isComposing?: boolean;
}

export interface AutocompleteConfig {
  service: ComposerAutocompleteService;
  /** What to complete against, read on each request (it may change). */
  context: () => CompletionContext;
  /** Offer workspace terms for plain words (the TUI's `workspace-terms-menu`). */
  terms?: boolean;
  /** Rows per request (the server caps at 50). */
  limit?: number;
  /** Wait after a keystroke before asking (the TUI's ~30 ms file refinement). */
  debounceMs?: number;
  /** Timer seam for tests. */
  schedule?: (fn: () => void, ms: number) => () => void;
}

const CLOSED: AutocompleteState = {
  status: 'closed',
  token: null,
  items: [],
  selected: -1,
  reason: null,
  ghost: null,
};

const defaultSchedule = (fn: () => void, ms: number) => {
  const handle = setTimeout(fn, ms);
  return () => clearTimeout(handle);
};

// =============================================================================
// ViewModel
// =============================================================================

export class AutocompleteVM {
  private readonly config: AutocompleteConfig;
  private _state: AutocompleteState = CLOSED;
  private text = '';
  private caret = 0;
  /** Escape hid the menu until the text changes (WebUI-PRD "Auto-complete"). */
  private suppressedFor: string | null = null;
  /** Tab's progress through the ghost: shared, then shortest. */
  private cancelPending: (() => void) | null = null;
  private abort: AbortController | null = null;
  private requestSeq = 0;
  /** Results per context, trigger and needle: the menu opens at once on a repeat. */
  private readonly cache = new Map<string, CompletionResult>();
  private readonly listeners = new Set<() => void>();

  constructor(config: AutocompleteConfig) {
    this.config = config;
  }

  get state(): AutocompleteState {
    return this._state;
  }

  get mode(): ComposerMode {
    return this.config.context().mode;
  }

  get triggers(): TriggerSpec[] {
    return triggersFor(this.mode, { terms: this.config.terms ?? false });
  }

  get isOpen(): boolean {
    return this._state.status !== 'closed';
  }

  /** The id of the selected row, for `aria-activedescendant`. */
  get selectedItem(): CompletionItem | null {
    return this._state.items[this._state.selected] ?? null;
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private set(next: AutocompleteState) {
    this._state = next;
    for (const listener of this.listeners) listener();
  }

  private cacheKey(token: ActiveToken): string {
    const ctx = this.config.context();
    return [
      ctx.mode,
      ctx.repositoryId ?? ctx.repositoryUrl ?? '',
      ctx.branch ?? '',
      ctx.sessionId ?? '',
      ctx.workspaceId ?? '',
      token.trigger.kind,
      token.needle,
    ].join('\u0000');
  }

  /** The composer's text or caret changed: re-evaluate the token under the caret. */
  update(text: string, caret: number): void {
    const textChanged = text !== this.text;
    this.text = text;
    this.caret = caret;
    if (textChanged) {
      this.suppressedFor = null;
      const showing = this.historyIndex >= 0 ? this.history?.[this.historyIndex] : undefined;
      if (text !== showing) this.historyIndex = -1;
    }
    const token = findToken(text, caret, this.triggers);
    if (!token || this.suppressedFor !== null) {
      this.close();
      return;
    }
    const prev = this._state.token;
    const same =
      prev &&
      prev.start === token.start &&
      prev.needle === token.needle &&
      prev.trigger.kind === token.trigger.kind;
    if (same && this._state.status !== 'closed') {
      this.set({ ...this._state, token });
      return;
    }
    const cached = this.cache.get(this.cacheKey(token));
    if (cached) {
      this.apply(token, cached, prev?.start === token.start);
    } else {
      this.set({
        ...this._state,
        status: this._state.status === 'closed' ? 'loading' : this._state.status,
        token,
        ...(this._state.status === 'closed' ? { items: [], selected: -1, ghost: null } : {}),
        reason: null,
      });
    }
    this.request(token);
  }

  private request(token: ActiveToken) {
    this.cancelPending?.();
    this.abort?.abort();
    const seq = ++this.requestSeq;
    const run = () => {
      this.cancelPending = null;
      const abort = new AbortController();
      this.abort = abort;
      const key = this.cacheKey(token);
      this.config.service
        .complete(
          {
            context: this.config.context(),
            trigger: token.trigger.kind,
            needle: token.needle,
            limit: this.config.limit ?? 25,
          },
          abort.signal,
        )
        .then(
          result => {
            if (result.status === 'ok') this.cache.set(key, result);
            if (seq !== this.requestSeq) return;
            this.apply(token, result, true);
          },
          (error: unknown) => {
            if (seq !== this.requestSeq || abort.signal.aborted) return;
            this.apply(
              token,
              {
                status: 'unavailable',
                reason: error instanceof Error ? error.message : String(error),
              },
              true,
            );
          },
        );
    };
    const delay = this.config.debounceMs ?? 30;
    if (delay <= 0) run();
    else this.cancelPending = (this.config.schedule ?? defaultSchedule)(run, delay);
  }

  private apply(token: ActiveToken, result: CompletionResult, keepSelection: boolean) {
    if (result.status === 'unavailable') {
      this.set({ ...CLOSED, status: 'unavailable', token, reason: result.reason });
      return;
    }
    const typed = this.typed(token);
    const items = result.items;
    // Nothing to offer, or the one match is what is typed: no menu (WebUI-PRD
    // "the only match equals the typed token").
    if (items.length === 0) {
      this.set({ ...CLOSED, status: 'empty', token });
      return;
    }
    if (items.length === 1 && items[0]!.replacement === typed) {
      this.set(CLOSED);
      return;
    }
    const previous = this.selectedItem;
    let selected = -1;
    if (keepSelection && previous) {
      selected = items.findIndex(i => i.replacement === previous.replacement);
    }
    this.set({
      status: 'ready',
      token,
      items,
      selected,
      reason: null,
      ghost: this.ghostFor(token, items, selected),
    });
  }

  /** The token as typed so far (trigger and needle), up to the caret. */
  private typed(token: ActiveToken): string {
    return this.text.slice(token.start, this.caret);
  }

  private ghostFor(
    token: ActiveToken,
    items: CompletionItem[],
    selected: number,
  ): GhostText | null {
    const typed = this.typed(token);
    if (selected >= 0) {
      const item = items[selected]!;
      return item.replacement.toLowerCase().startsWith(typed.toLowerCase())
        ? { shared: '', shortest: item.replacement.slice(typed.length) }
        : null;
    }
    return ghostTextFor(
      typed,
      items.map(i => i.replacement),
    );
  }

  /** Closes the menu (the token stays; a later keystroke may reopen it). */
  close(): void {
    this.cancelPending?.();
    this.cancelPending = null;
    this.abort?.abort();
    this.requestSeq++;
    if (this._state !== CLOSED) this.set(CLOSED);
  }

  /** Escape: hide the menu until another character is typed. */
  dismiss(): void {
    this.suppressedFor = this.text;
    this.close();
  }

  /** Highlights row `index` (the pointer's hover). */
  select(index: number): void {
    if (this._state.status !== 'ready' || !this._state.token) return;
    const selected = Math.max(-1, Math.min(index, this._state.items.length - 1));
    this.set({
      ...this._state,
      selected,
      ghost: this.ghostFor(this._state.token, this._state.items, selected),
    });
  }

  private move(delta: number) {
    const count = this._state.items.length;
    if (count === 0) return;
    const current = this._state.selected;
    // No wrap, as the TUI's menu: the ends stop the highlight.
    const next = current < 0 ? (delta > 0 ? 0 : count - 1) : current + delta;
    this.select(Math.max(0, Math.min(count - 1, next)));
  }

  /** Replaces the token with `insert`; a directory keeps the menu open to descend. */
  private replaceToken(insert: string, final: boolean): TextEdit {
    const token = this._state.token!;
    const end = final ? token.end : this.caret;
    const trailing = final && !insert.endsWith('/') && this.text[end] !== ' ' ? ' ' : '';
    const text = this.text.slice(0, token.start) + insert + trailing + this.text.slice(end);
    const caret = token.start + insert.length + trailing.length;
    this.update(text, caret);
    return { text, caret };
  }

  /** Accepts row `index` (default: the selected one, else the first). */
  accept(index?: number): TextEdit | null {
    if (this._state.status !== 'ready' || !this._state.token) return null;
    const at = index ?? (this._state.selected >= 0 ? this._state.selected : 0);
    const item = this._state.items[at];
    if (!item) return null;
    return this.replaceToken(item.replacement, true);
  }

  /**
   * Tab (Task-Entry-TUI-PRD §6.1.3): with one candidate, accept it; else
   * insert the shared continuation, then the shortest completion; with a
   * row selected, accept that row. Nothing to insert: not handled (Tab moves
   * the focus on).
   */
  private tab(): TextEdit | null {
    const { items, selected, ghost, token } = this._state;
    if (!token) return null;
    if (items.length === 1 || selected >= 0) return this.accept();
    if (!ghost) return null;
    const typed = this.typed(token);
    const insert = ghost.shared ? typed + ghost.shared : typed + ghost.shortest;
    const exact = items.find(i => i.replacement === insert);
    return this.replaceToken(insert, Boolean(exact) && !insert.endsWith('/'));
  }

  /**
   * A key in the composer while the menu may be open. Returns whether the VM
   * took it and the edit it made. Keys while closed pass through, except none.
   */
  keydown(event: KeyInput): KeyResult {
    if (event.isComposing) return { handled: false };
    const status = this._state.status;
    if (status === 'closed' || status === 'empty') {
      if (status === 'empty' && event.key === 'Escape') {
        this.dismiss();
        return { handled: true };
      }
      return this.historyKey(event);
    }
    if (event.key === 'Escape') {
      this.dismiss();
      return { handled: true };
    }
    if (status !== 'ready') return { handled: false };
    const modified = event.ctrlKey || event.metaKey || event.altKey;
    switch (event.key) {
      case 'ArrowDown':
        if (modified) return { handled: false };
        this.move(1);
        return { handled: true };
      case 'ArrowUp':
        if (modified) return { handled: false };
        this.move(-1);
        return { handled: true };
      case 'Enter': {
        // Ctrl/⌘+Enter and Shift+Enter keep their meaning (send and stay, a
        // new line); Enter takes the highlighted row, or the first.
        if (modified || event.shiftKey) return { handled: false };
        const edit = this.accept();
        return edit ? { handled: true, edit } : { handled: false };
      }
      case 'Tab': {
        if (modified || event.shiftKey) return { handled: false };
        const edit = this.tab();
        return edit ? { handled: true, edit } : { handled: false };
      }
      default:
        return { handled: false };
    }
  }

  // ---------------------------------------------------------------------------
  // Prompt history (↑/↓ in an empty composer, WAC-AREQ5)
  // ---------------------------------------------------------------------------

  private history: string[] | null = null;
  private historyLoading: Promise<void> | null = null;
  /** The recalled entry's index; -1 when none is shown. */
  private historyIndex = -1;

  /** Reads the history ahead of the first ↑ (on focus). */
  prefetchHistory(): Promise<void> {
    const service = this.config.service;
    if (this.history || this.historyLoading || !service.history) {
      return this.historyLoading ?? Promise.resolve();
    }
    this.historyLoading = service.history(this.config.context()).then(
      result => {
        this.history = result.status === 'ok' ? result.prompts : [];
        this.historyLoading = null;
      },
      () => {
        this.history = [];
        this.historyLoading = null;
      },
    );
    return this.historyLoading;
  }

  /** Adds a sent prompt to the front of the history (the server records it too). */
  remember(prompt: string): void {
    if (!prompt.trim()) return;
    this.history = [prompt, ...(this.history ?? []).filter(p => p !== prompt)];
    this.historyIndex = -1;
  }

  private historyKey(event: KeyInput): KeyResult {
    const plain = !event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey;
    if (!plain || (event.key !== 'ArrowUp' && event.key !== 'ArrowDown')) return { handled: false };
    const showing = this.historyIndex >= 0 ? this.history?.[this.historyIndex] : undefined;
    // Only an empty composer, or one still showing the recalled entry unedited.
    if (this.text !== '' && this.text !== showing) return { handled: false };
    if (!this.history) {
      void this.prefetchHistory();
      return { handled: false };
    }
    const next = this.historyIndex + (event.key === 'ArrowUp' ? 1 : -1);
    if (next >= this.history.length || (next < 0 && this.historyIndex < 0)) {
      return { handled: false };
    }
    this.historyIndex = next;
    const text = next < 0 ? '' : this.history[next]!;
    this.text = text;
    this.caret = text.length;
    return { handled: true, edit: { text, caret: text.length } };
  }

  /** Forgets the cached results (the workspace changed). */
  invalidate(): void {
    this.cache.clear();
  }

  dispose(): void {
    this.close();
    this.listeners.clear();
  }
}

/** A row's DOM id inside menu `menuId`, for `aria-activedescendant`. */
export const completionOptionId = (menuId: string, index: number) => `${menuId}-option-${index}`;
