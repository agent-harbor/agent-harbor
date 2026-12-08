/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Composers wrap and grow upwards (specs/Design-System/Design-System.md,
 * `ds-composer-grow`): for every WebUI composer, a line three times the box's
 * width wraps (no sideways scroll, no newline added to what is sent), the box
 * grows by whole lines up to 40% of the viewport and then scrolls, and a send
 * returns it to one line.
 *
 * jsdom lays nothing out: `test/composer-layout` stands in for the browser's
 * wrapping. Where the box's edges go in a real page (its bottom stays, the
 * feed above gives way) is the Storybook play tests' (`ComposerGrow.stories`).
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';

import { CommentComposer } from '@agent-harbor/webui-shared/components/common/CommentComposer';
import {
  COMPOSER_TEXTAREA_BASE,
  ComposerTextarea,
} from '@agent-harbor/webui-shared/components/common/ComposerTextarea';
import { InstructionsCard } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';
import { SuggestComposer } from '@agent-harbor/webui-shared/components/task-details/SuggestComposer';
import { AgentQuestionCard } from '@agent-harbor/webui-shared/components/task-details/cards/AgentQuestionCard';
import { DraftTaskCardView } from '@agent-harbor/webui-shared/components/task-feed/draft/DraftTaskCardView';
import type { DraftRepository } from '@agent-harbor/webui-shared/components/task-feed/draft/draftCardUtils';
import {
  COMPOSER_CAP_MIN_LINES,
  composerSize,
} from '@agent-harbor/webui-shared/lib/composer-autosize';
import type { DraftCardViewProps } from '@agent-harbor/webui-shared/viewmodel/draft-card-vm';
import { SuggestionVM } from '@agent-harbor/webui-shared/viewmodel/suggestion-vm';

import { FeedbackResponse } from '../task-details/FeedbackResponse';
import { SharedSessionView } from '../task-details/SharedSessionView';
import {
  heightInLines,
  installComposerLayout,
  lineHeightOf,
  longLine,
} from '~/test/composer-layout';

let removeLayout: (() => void) | undefined;
beforeEach(() => {
  removeLayout = installComposerLayout({ viewportHeight: 800 });
});
afterEach(() => {
  cleanup();
  removeLayout?.();
});

const LINE = longLine(3);

/** Types `text` into the box as the user does (the value, then the input event). */
function type(box: HTMLTextAreaElement, text: string) {
  box.focus();
  fireEvent.input(box, { target: { value: text } });
}

/**
 * The rule's observations on one box: empty it is one line; a line three
 * box widths long wraps to three lines, never sideways; the box grew.
 */
function expectWrapsAndGrows(box: HTMLTextAreaElement) {
  expect(box.getAttribute('rows')).toBe('1');
  expect(heightInLines(box)).toBe(1);
  const before = box.getBoundingClientRect();
  type(box, LINE);
  const after = box.getBoundingClientRect();
  // Wrapped: three lines, no sideways scroll, and no newline in the text.
  expect(heightInLines(box)).toBe(3);
  expect(box.className).toContain('overflow-x-hidden');
  expect(box.className).toContain('[overflow-wrap:anywhere]');
  expect(box.className).toContain('resize-none');
  expect(box.value).not.toContain('\n');
  expect(box.style.overflowY).toBe('hidden');
  // Docked: the top went up by two lines, the bottom stayed.
  expect(after.bottom).toBe(before.bottom);
  expect(before.top - after.top).toBe(2 * lineHeightOf(box));
}

describe('the rule (composerSize)', () => {
  it('grows by whole lines, caps at 40% of the viewport, never under three lines', () => {
    const box = { line: 20, padding: 8, border: 2, viewport: 1000 };
    expect(composerSize({ ...box, content: 28 })).toEqual({ height: 30, scrolls: false, lines: 1 });
    expect(composerSize({ ...box, content: 68 })).toEqual({ height: 70, scrolls: false, lines: 3 });
    // 40% of 1000 is 400: (400 - 10) / 20 = 19 whole lines.
    expect(composerSize({ ...box, content: 8 + 40 * 20 })).toEqual({
      height: 19 * 20 + 10,
      scrolls: true,
      lines: 40,
    });
    // A short window still shows three lines.
    expect(composerSize({ ...box, viewport: 100, content: 8 + 10 * 20 }).height).toBe(
      COMPOSER_CAP_MIN_LINES * 20 + 10,
    );
    // Empty is one line.
    expect(composerSize({ ...box, content: 8 }).lines).toBe(1);
  });
});

describe('ComposerTextarea (the shared primitive)', () => {
  it('wraps, grows, caps with the caret in view, and shrinks back', () => {
    const [value, setValue] = createSignal('');
    render(() => (
      <ComposerTextarea
        value={value()}
        onInput={e => setValue(e.currentTarget.value)}
        aria-label="Box"
      />
    ));
    const box = screen.getByLabelText('Box') as HTMLTextAreaElement;
    expect(box.className).toContain(COMPOSER_TEXTAREA_BASE);
    expectWrapsAndGrows(box);

    // Past the cap (40% of 800 = 320 px = 20 lines of 16 px): it scrolls inside.
    type(box, longLine(30));
    expect(heightInLines(box)).toBe(20);
    expect(box.style.overflowY).toBe('auto');

    // Deleting shrinks it by the same rule; clearing returns it to one line.
    type(box, LINE.slice(0, 60));
    expect(heightInLines(box)).toBe(2);
    setValue('');
    expect(heightInLines(box)).toBe(1);
    expect(box.style.overflowY).toBe('hidden');
  });

  it('has no height transition', () => {
    render(() => <ComposerTextarea value="" aria-label="Box" />);
    const box = screen.getByLabelText('Box') as HTMLTextAreaElement;
    expect(box.className).not.toMatch(/transition-(all|\[height)/);
    expect(box.style.transition).toBe('');
  });
});

describe('the task details composer (InstructionsCard)', () => {
  it('wraps, grows upwards, sends the line as typed and returns to one line', () => {
    const onSubmit = vi.fn();
    render(() => <InstructionsCard flush onSubmit={onSubmit} />);
    const box = screen.getByTestId('instructions-input') as HTMLTextAreaElement;
    expectWrapsAndGrows(box);
    fireEvent.keyDown(box, { key: 'Enter' });
    expect(onSubmit).toHaveBeenCalledWith(LINE);
    expect(box.value).toBe('');
    expect(heightInLines(box)).toBe(1);
  });
});

const REPO: DraftRepository = { id: 'r-1', name: 'agent-harbor', mode: 'git' };

function draftProps(overrides: Partial<DraftCardViewProps>): DraftCardViewProps {
  return {
    draftId: 'draft-1',
    prompt: '',
    truncatedPrompt: '',
    isPromptEmpty: true,
    promptPlaceholder: 'Describe what you want the agent to do...',
    saveStatus: 'saved',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    hasAgentsSelected: true,
    totalAgentInstances: 1,
    agentSummary: '1 instance',
    availableRepositories: [REPO],
    availableBranches: ['main'],
    availableModels: ['Claude 3.5 Sonnet'],
    selectedRepository: REPO,
    selectedBranch: 'main',
    canSubmit: true,
    isSubmitting: false,
    submitButtonText: 'Go',
    isSelected: false,
    onPromptInput: () => {},
    onPromptKeyDown: () => {},
    onPromptFocus: () => {},
    registerPromptTextarea: () => {},
    onRepositoryChange: () => {},
    onBranchChange: () => {},
    onAgentSelectionsChange: () => {},
    onSubmit: () => {},
    onRemove: () => {},
    validationErrors: [],
    launchExtensions: [],
    onApplyLaunchOptions: () => {},
    specSuggestions: {
      items: [],
      status: 'idle',
      error: '',
      hasManualOverrides: false,
      isPanelVisible: false,
      isCollapsed: true,
      selectedCount: 0,
      totalCount: 0,
      onToggleCollapse: () => {},
      onCycleFileState: () => {},
      onClearOverrides: () => {},
    },
    ...overrides,
  };
}

describe("the home page's draft card (DraftTaskCardView)", () => {
  it('wraps and grows, launches the line as typed, and a new draft is one line', () => {
    const [prompt, setPrompt] = createSignal('');
    const launched: string[] = [];
    render(() => (
      <DraftTaskCardView
        {...draftProps({
          get prompt() {
            return prompt();
          },
          onPromptInput: setPrompt,
          // The DraftContext launches the draft; the feed's next draft is empty.
          onSubmit: () => {
            launched.push(prompt());
            setPrompt('');
          },
        })}
      />
    ));
    const box = screen.getByTestId('draft-task-textarea') as HTMLTextAreaElement;
    expectWrapsAndGrows(box);
    fireEvent.keyDown(box, { key: 'Enter' });
    expect(launched).toEqual([LINE]);
    expect(heightInLines(box)).toBe(1);
  });

  it('keeps its controls right under the text: the field is followed by the controls row', () => {
    render(() => <DraftTaskCardView {...draftProps({})} />);
    const box = screen.getByTestId('draft-task-textarea');
    const promptArea = box.closest('[data-composer-field]')!.parentElement!;
    // Nothing between the prompt area and the controls row grows with the
    // text; the card grows downwards (inline in the list, the page does not scroll).
    expect(promptArea.nextElementSibling?.className ?? '').toContain('border-t');
  });
});

describe("the question strip's typed answer (FeedbackResponse)", () => {
  it('wraps and grows, sends the answer as typed, and shrinks as text is deleted', () => {
    const onRespond = vi.fn();
    render(() => (
      <FeedbackResponse
        feedbackId="fb-1"
        feedbackType="question"
        question="Which index should the migration add?"
        onRespond={onRespond}
      />
    ));
    const box = screen.getByTestId('feedback-response-textarea') as HTMLTextAreaElement;
    expectWrapsAndGrows(box);
    fireEvent.click(screen.getByTestId('feedback-response-submit'));
    expect(onRespond).toHaveBeenCalledWith('fb-1', { text: LINE });
    // The strip closes the answered row; deleting the text shrinks it too.
    type(box, '');
    expect(heightInLines(box)).toBe(1);
  });
});

describe("the changes sidebar's selection comment and AREQ card (CommentComposer)", () => {
  it('wraps and grows, sends the comment as typed, and an emptied box is one line', () => {
    const [value, setValue] = createSignal('');
    const sent: string[] = [];
    render(() => (
      <CommentComposer
        quote="the selected text"
        value={value()}
        onInput={setValue}
        sending={false}
        sent={false}
        onCancel={() => {}}
        onSend={() => {
          sent.push(value());
          setValue('');
        }}
        testId={part => `comment-${part}`}
      />
    ));
    const box = screen.getByTestId('comment-input') as HTMLTextAreaElement;
    expectWrapsAndGrows(box);
    fireEvent.click(screen.getByTestId('comment-send'));
    expect(sent).toEqual([LINE]);
    expect(heightInLines(box)).toBe(1);
  });
});

describe('the shared session view (co-driver and suggest composers)', () => {
  it('the co-driver box wraps and grows, sends as typed, and returns to one line', () => {
    const onDriveSubmit = vi.fn();
    render(() => (
      <SharedSessionView
        sessionId="shared-drive-1"
        ownerName="Ada Lovelace"
        shareScope="Organization members"
        driveMode
        onDriveSubmit={onDriveSubmit}
        subscribeToSessionEvents={() => () => undefined}
      />
    ));
    const box = screen.getByTestId('co-driver-input') as HTMLTextAreaElement;
    expectWrapsAndGrows(box);
    fireEvent.click(screen.getByTestId('co-driver-submit'));
    expect(onDriveSubmit).toHaveBeenCalledWith(LINE);
    expect(box.value).toBe('');
    expect(heightInLines(box)).toBe(1);
  });

  it('the suggest box wraps and grows, sends as typed, and returns to one line', async () => {
    const submitSuggestion = vi.fn(async (_id: string, body: { input: string }) => ({
      suggestion: {
        id: 's',
        sessionId: 'sess-1',
        suggesterId: 'u',
        suggesterKind: 'guest' as const,
        suggesterDisplay: 'Bob',
        body: body.input,
        status: 'pending' as const,
        createdAt: 1,
      },
      autoApproved: false,
    }));
    const vm = new SuggestionVM({ sessionId: 'sess-1', submitSuggestion });
    render(() => <SuggestComposer vm={vm} />);
    const box = screen.getByTestId('suggest-composer-input') as HTMLTextAreaElement;
    expectWrapsAndGrows(box);
    fireEvent.click(screen.getByTestId('suggest-composer-submit'));
    await waitFor(() => expect(box.value).toBe(''));
    expect(submitSuggestion.mock.calls[0]?.[1]).toEqual({ input: LINE });
    expect(heightInLines(box)).toBe(1);
  });
});

describe("an agent question's typed answer (AgentQuestionCard)", () => {
  it('wraps and grows, and sends the answer as typed', () => {
    const onSubmit = vi.fn();
    render(() => (
      <AgentQuestionCard
        request="q-1"
        prompt="What should the cache key include?"
        kind="free_form"
        timestamp="10:02"
        onSubmit={onSubmit}
      />
    ));
    const box = screen.getByTestId('agent-question-text-input') as HTMLTextAreaElement;
    expectWrapsAndGrows(box);
    fireEvent.click(screen.getByTestId('agent-question-submit'));
    expect(onSubmit).toHaveBeenCalledWith({ text: LINE });
  });
});
