/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shell's slots are built once: the top bar's, the status bar's, the
 * instructions card's and the three columns'. A slot that a component reads
 * twice (its `Show` and its body) builds its JSX twice: two model chips, two
 * subscriptions, an anchor that is not the element on screen.
 */

import { cleanup, render } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';
import type { JSX } from 'solid-js';

import { InstructionsCard } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';
import { PageStatusBar } from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { TaskDetailsShell } from '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell';
import { TaskDetailsLayoutVM } from '@agent-harbor/webui-shared/viewmodel/task-details-layout-vm';

afterEach(() => cleanup());

/** A slot's content that counts how often it is built. */
function counted() {
  const built: Record<string, number> = {};
  const slot = (name: string): JSX.Element => {
    const Counted = () => {
      built[name] = (built[name] ?? 0) + 1;
      return <span data-slot={name}>{name}</span>;
    };
    return <Counted />;
  };
  return { built, slot };
}

describe('the shell builds each slot once', () => {
  it('the top bar', () => {
    const { built, slot } = counted();
    render(() => (
      <PageTopBar
        left={slot('left')}
        crumbs={slot('crumbs')}
        actions={slot('actions')}
        right={slot('right')}
        edge={slot('edge')}
      />
    ));
    expect(built).toEqual({ left: 1, crumbs: 1, actions: 1, right: 1, edge: 1 });
  });

  it('the instructions card', () => {
    const { built, slot } = counted();
    render(() => (
      <InstructionsCard
        onSubmit={() => undefined}
        showModelSelector={false}
        leading={slot('leading')}
        center={slot('center')}
        trailing={slot('trailing')}
        composerControls={slot('composerControls')}
        attachments={slot('attachments')}
      />
    ));
    expect(built).toEqual({
      leading: 1,
      center: 1,
      trailing: 1,
      composerControls: 1,
      attachments: 1,
    });
  });

  it('the status bar', () => {
    const { built, slot } = counted();
    render(() => (
      <PageStatusBar start={slot('start')} end={slot('end')} trailing={slot('trailing')} />
    ));
    expect(built).toEqual({ start: 1, end: 1, trailing: 1 });
  });

  it('the three columns', () => {
    const { built, slot } = counted();
    render(() => (
      <TaskDetailsShell
        layout={new TaskDetailsLayoutVM()}
        taskList={slot('taskList')}
        center={slot('center')}
        files={slot('files')}
        taskListAlwaysVisible
        filesAlwaysVisible
        resizable
      />
    ));
    expect(built).toEqual({ taskList: 1, center: 1, files: 1 });
  });
});
