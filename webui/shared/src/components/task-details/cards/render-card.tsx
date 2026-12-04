/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The production cards the activity feed draws for the rows it does not draw
 * itself (activity-feed-gui.md FST-B-54): an agent question (its choices,
 * answer field and lifecycle), a plan, a sub-agent's or a delegation's
 * events. Every other row is the feed's own.
 */

import type { JSX } from 'solid-js';

import type {
  AgentPromptAutoAnswer,
  AgentPromptDanger,
  AgentPromptKind,
  AgentQuestionAnswer,
  SessionAgentQuestionKind,
  SessionAgentQuestionOption,
} from '../../../api.js';
import type { ActivityCard as ActivityCardType } from '../../../viewmodel/activity-timeline-vm.js';
import { DelegationActivityCard, SubAgentActivityCard } from '../HarnessActivityCards.js';
import { AgentQuestionCard } from './AgentQuestionCard.js';
import { PlanCard, type PlanEntry, type PlanEntryPriority } from './PlanCard.js';

/** The card types the feed draws as cards. */
export const CARD_ROW_TYPES: ReadonlySet<ActivityCardType['type']> = new Set([
  'agent-question',
  'plan',
  'sub-agent',
  'delegation',
]);

const TIME_FORMAT = new Intl.DateTimeFormat('en-US', {
  hour12: false,
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
});

/**
 * One of the feed's card rows; undefined for a card type the feed draws as
 * its own row.
 */
export function renderCardContent(
  card: ActivityCardType,
  isDimmed: boolean,
  onAnswerQuestion?: (requestId: string, answer: AgentQuestionAnswer) => void | Promise<void>,
  questionsResolved?: boolean,
): JSX.Element | undefined {
  const timestamp = TIME_FORMAT.format(card.timestamp);
  const content = card.content as Record<string, unknown>;

  switch (card.type) {
    case 'plan': {
      const entries =
        (content['entries'] as Array<{
          content: string;
          status: string;
          priority?: string;
        }>) ?? [];
      const isUpdate = (content['isUpdate'] as boolean) ?? false;

      const planEntries = entries.map((e): PlanEntry => {
        const base = {
          content: e.content,
          status: (e.status as PlanEntry['status']) ?? 'pending',
        };
        return e.priority !== undefined
          ? { ...base, priority: e.priority as PlanEntryPriority }
          : base;
      });

      const planProps: import('./PlanCard.js').PlanCardProps = {
        entries: planEntries,
        timestamp,
        isDimmed,
      };
      if (isUpdate) planProps.isUpdate = isUpdate;

      return <PlanCard {...planProps} />;
    }

    case 'sub-agent': {
      const subAgentId = (content['subAgentId'] as string) ?? '';
      const parentSessionId = (content['parentSessionId'] as string) ?? '';
      const latestActivity = (content['latestActivity'] as string) ?? '';
      const activityLines = content['activityLines'] as string[] | undefined;
      const status = content['status'] as
        | 'spawned'
        | 'running'
        | 'completed'
        | 'failed'
        | undefined;
      const eventCount = content['eventCount'] as number | undefined;
      const isActive = content['isActive'] as boolean | undefined;

      const subAgentProps: import('../HarnessActivityCards.js').SubAgentActivityCardProps = {
        subAgentId,
        parentSessionId,
        latestActivity,
        timestamp,
      };
      if (activityLines !== undefined) subAgentProps.activityLines = activityLines;
      if (status !== undefined) subAgentProps.status = status;
      if (eventCount !== undefined) subAgentProps.eventCount = eventCount;
      if (isActive !== undefined) subAgentProps.isActive = isActive;
      if (isDimmed) subAgentProps.isDimmed = isDimmed;

      return <SubAgentActivityCard {...subAgentProps} />;
    }

    case 'delegation': {
      const delegationProps: import('../HarnessActivityCards.js').DelegationActivityCardProps = {
        kind: (content['kind'] as string) ?? 'step',
        description: (content['description'] as string) ?? '',
        activeSubAgents: (content['activeSubAgents'] as number) ?? 0,
        totalSubAgents: (content['totalSubAgents'] as number) ?? 0,
        timestamp,
      };
      if (isDimmed) delegationProps.isDimmed = isDimmed;
      return <DelegationActivityCard {...delegationProps} />;
    }

    case 'agent-question': {
      const request = (content['request'] as string) ?? '';
      const kind = (content['kind'] as SessionAgentQuestionKind) ?? 'free_form';
      const prompt = (content['prompt'] as string) ?? '';
      const options = (content['options'] as SessionAgentQuestionOption[]) ?? [];

      const questionProps: import('./AgentQuestionCard.js').AgentQuestionCardProps = {
        answered: questionsResolved || content['answered'] === true,
        request,
        kind,
        prompt,
        options,
        timestamp,
      };
      // AQA-AREQ4: the rest of the one prompt shape.
      if (content['promptKind'])
        questionProps.promptKind = content['promptKind'] as AgentPromptKind;
      if (typeof content['title'] === 'string') questionProps.title = content['title'];
      if (typeof content['detail'] === 'string') questionProps.detail = content['detail'];
      if (typeof content['command'] === 'string') questionProps.command = content['command'];
      if (content['danger']) questionProps.danger = content['danger'] as AgentPromptDanger;
      if (content['autoAnswer'])
        questionProps.autoAnswer = content['autoAnswer'] as AgentPromptAutoAnswer;
      if (content['step']) questionProps.step = content['step'] as { index: number; count: number };
      if (content['answer']) questionProps.answer = content['answer'] as AgentQuestionAnswer;
      if (content['submittedAnswer'])
        questionProps.submittedAnswer = content['submittedAnswer'] as AgentQuestionAnswer;
      if (isDimmed) questionProps.isDimmed = isDimmed;
      if (onAnswerQuestion) {
        questionProps.onSubmit = answer => onAnswerQuestion(request, answer);
      }

      return <AgentQuestionCard {...questionProps} />;
    }

    default:
      return undefined;
  }
}
