/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * SupportTicketForm Component
 *
 * Allows tenant users to submit support tickets.
 * Includes priority selection, category, and description fields.
 */

import { createSignal, Show, For } from 'solid-js';
import { format, t, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import type {
  CreateSupportTicketRequest,
  CreateSupportTicketResponse,
  SupportTicketPriority,
  SupportTicketCategory,
} from '~/services/portal/types';
import { PortalApiError } from '~/services/portal/api';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { usePortalApi } from '~/services/portal/context';

import { aroundLink, LINK_MARK } from '../common/message-link';

export interface SupportTicketFormProps {
  /** Callback when ticket is successfully submitted */
  onSuccess?: (response: CreateSupportTicketResponse) => void;
}

/**
 * Priority options with descriptions.
 */
const PRIORITY_OPTIONS: { value: SupportTicketPriority; label: Msg; description: Msg }[] = [
  {
    value: 'low',
    label: t({ ctx: 'ticket priority' })`Low`,
    description: t`General questions, minor issues`,
  },
  {
    value: 'medium',
    label: t({ ctx: 'ticket priority' })`Medium`,
    description: t`Issues affecting functionality`,
  },
  {
    value: 'high',
    label: t({ ctx: 'ticket priority' })`High`,
    description: t`Critical issues affecting work`,
  },
  {
    value: 'urgent',
    label: t({ ctx: 'ticket priority' })`Urgent`,
    description: t`Service outage or security issue`,
  },
];

/** A priority option's text: its label and what it is for. */
function priorityOptionText(option: { label: Msg; description: Msg }): string {
  const label = format(option.label);
  const description = format(option.description);
  return format(
    t({
      comment: 'label: a ticket priority (e.g. High); description: what it is for',
    })`${label} - ${description}`,
  );
}

/**
 * Category options.
 */
const CATEGORY_OPTIONS: { value: SupportTicketCategory; label: Msg }[] = [
  { value: 'general', label: t`General Inquiry` },
  { value: 'technical', label: t`Technical Support` },
  { value: 'billing', label: t`Billing Question` },
  { value: 'security', label: t`Security Concern` },
  { value: 'feature_request', label: t`Feature Request` },
  { value: 'other', label: t({ ctx: 'ticket category' })`Other` },
];

export function SupportTicketForm(props: SupportTicketFormProps) {
  const api = usePortalApi();
  const [subject, setSubject] = createSignal('');
  const [description, setDescription] = createSignal('');
  const [priority, setPriority] = createSignal<SupportTicketPriority>('medium');
  const [category, setCategory] = createSignal<SupportTicketCategory>('general');
  const [contactEmail, setContactEmail] = createSignal('');

  const [submitting, setSubmitting] = createSignal(false);
  const [error, setError] = createSignal<Msg | null>(null);
  const [success, setSuccess] = createSignal<CreateSupportTicketResponse | null>(null);

  /**
   * Handle form submission.
   */
  async function handleSubmit(e: Event) {
    e.preventDefault();

    // Validate required fields
    if (!subject().trim()) {
      setError(t`Subject is required`);
      return;
    }
    if (!description().trim()) {
      setError(t`Description is required`);
      return;
    }

    setSubmitting(true);
    setError(null);

    try {
      // Build request object
      const request: CreateSupportTicketRequest = {
        subject: subject().trim(),
        description: description().trim(),
        priority: priority(),
        category: category(),
      };

      // Only add email if provided
      const email = contactEmail().trim();
      if (email) {
        request.contact_email = email;
      }

      const response = await api.submitSupportTicket(request);

      setSuccess(response);
      props.onSuccess?.(response);

      // Reset form
      setSubject('');
      setDescription('');
      setPriority('medium');
      setCategory('general');
      setContactEmail('');
    } catch (err) {
      console.error('Failed to submit support ticket:', err);
      if (err instanceof PortalApiError) {
        setError(verbatim(err.message));
      } else {
        setError(err instanceof Error ? verbatim(err.message) : t`Failed to submit ticket`);
      }
    } finally {
      setSubmitting(false);
    }
  }

  /**
   * Reset the success state to submit another ticket.
   */
  function handleNewTicket() {
    setSuccess(null);
  }

  /** The help section's sentence around its link to the documentation. */
  const docsSentence = () => {
    const docs = LINK_MARK;
    return aroundLink(
      format(
        t({
          comment: 'docs: a link whose text is the message "API documentation"',
        })`Check our ${docs} for guides and reference materials.`,
      ),
    );
  };

  return (
    <div class="max-w-2xl space-y-6">
      {/* Header */}
      <div>
        <h2 class="text-xl font-semibold text-heading">{format(t`Contact Support`)}</h2>
        <p class="mt-1 text-sm text-muted">
          {format(t`Submit a support ticket and we'll get back to you as soon as possible.`)}
        </p>
      </div>

      {/* Success Message */}
      <Show when={success()}>
        {ticket => (
          <div class="rounded-lg border border-status-success/40 bg-status-success/10 p-6">
            <div class="flex items-start">
              <div class="flex h-10 w-10 flex-shrink-0 items-center justify-center rounded-full bg-status-success/15">
                <svg
                  class="h-6 w-6 text-status-success-text"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M9 12l2 2 4-4m6 2a9 9 0 11-18 0 9 9 0 0118 0z"
                  />
                </svg>
              </div>
              <div class="ms-4 flex-1">
                <h3 class="text-lg font-medium text-heading">
                  {format(t`Ticket Submitted Successfully`)}
                </h3>
                <div class="mt-2 text-sm text-primary">
                  <p>{ticket().message}</p>
                  <p class="mt-2">
                    <strong>{format(t`Ticket Number:`)}</strong>{' '}
                    <code class="rounded bg-status-success/15 px-1 py-0.5" dir="ltr">
                      {ticket().ticket_number}
                    </code>
                  </p>
                  <p class="mt-1">
                    <strong>{format(t`Estimated Response:`)}</strong>{' '}
                    {ticket().estimated_response_time}
                  </p>
                </div>
                <div class="mt-4">
                  <button
                    onClick={handleNewTicket}
                    class="text-sm font-medium text-status-success-text hover:underline"
                  >
                    {format(t`Submit another ticket`)}
                  </button>
                </div>
              </div>
            </div>
          </div>
        )}
      </Show>

      {/* Error Message */}
      <Show when={error()}>
        <div
          class="rounded-lg border border-status-error/40 bg-status-error/10 p-4 text-sm text-primary"
          role="alert"
        >
          {format(error()!)}
          <button
            onClick={() => setError(null)}
            class="ms-2 text-status-error-text underline hover:underline"
          >
            {format(t`Dismiss`)}
          </button>
        </div>
      </Show>

      {/* Support Form */}
      <Show when={!success()}>
        <form onSubmit={handleSubmit} class="space-y-6">
          <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-6`}>
            {/* Subject */}
            <div>
              <label for="subject" class="block text-sm font-medium text-primary">
                {format(t`Subject`)} <span class="text-status-error-text">*</span>
              </label>
              <input
                type="text"
                id="subject"
                value={subject()}
                onInput={e => setSubject(e.currentTarget.value)}
                placeholder={format(t`Brief summary of your issue`)}
                maxLength={200}
                required
                class="input mt-1 block w-full px-3"
              />
            </div>

            {/* Category and Priority Row */}
            <div class="mt-6 grid grid-cols-1 gap-6 sm:grid-cols-2">
              {/* Category */}
              <div>
                <label for="category" class="block text-sm font-medium text-primary">
                  {format(t`Category`)}
                </label>
                <div class="relative">
                  <select
                    id="category"
                    value={category()}
                    onChange={e => setCategory(e.currentTarget.value as SupportTicketCategory)}
                    class="appearance-none cursor-pointer mt-1 block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 pe-8 shadow-sm focus:border-brand/50 focus-ring focus:outline-none"
                  >
                    <For each={CATEGORY_OPTIONS}>
                      {option => <option value={option.value}>{format(option.label)}</option>}
                    </For>
                  </select>
                  <svg
                    class="pointer-events-none absolute end-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                    aria-hidden="true"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M19 9l-7 7-7-7"
                    />
                  </svg>
                </div>
              </div>

              {/* Priority */}
              <div>
                <label for="priority" class="block text-sm font-medium text-primary">
                  {format(t`Priority`)}
                </label>
                <div class="relative">
                  <select
                    id="priority"
                    value={priority()}
                    onChange={e => setPriority(e.currentTarget.value as SupportTicketPriority)}
                    class="appearance-none cursor-pointer mt-1 block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 pe-8 shadow-sm focus:border-brand/50 focus-ring focus:outline-none"
                  >
                    <For each={PRIORITY_OPTIONS}>
                      {option => <option value={option.value}>{priorityOptionText(option)}</option>}
                    </For>
                  </select>
                  <svg
                    class="pointer-events-none absolute end-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                    aria-hidden="true"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M19 9l-7 7-7-7"
                    />
                  </svg>
                </div>
              </div>
            </div>

            {/* Description */}
            <div class="mt-6">
              <label for="description" class="block text-sm font-medium text-primary">
                {format(t`Description`)} <span class="text-status-error-text">*</span>
              </label>
              <textarea
                id="description"
                value={description()}
                onInput={e => setDescription(e.currentTarget.value)}
                placeholder={format(
                  t`Please provide as much detail as possible about your issue...`,
                )}
                rows={6}
                required
                maxLength={10000}
                class="input mt-1 block w-full px-3 py-2"
              />
              <p class="mt-1 text-xs text-muted">
                {format(
                  t`Include error messages, steps to reproduce, and any other relevant information.`,
                )}
              </p>
            </div>

            {/* Contact Email (Optional) */}
            <div class="mt-6">
              <label for="contactEmail" class="block text-sm font-medium text-primary">
                {format(t`Contact Email (optional)`)}
              </label>
              <input
                type="email"
                id="contactEmail"
                value={contactEmail()}
                onInput={e => setContactEmail(e.currentTarget.value)}
                placeholder={format(t({ comment: 'an example email address' })`your@email.com`)}
                class="input mt-1 block w-full px-3"
              />
              <p class="mt-1 text-xs text-muted">
                {format(t`Leave empty to use your account email address.`)}
              </p>
            </div>
          </div>

          {/* Submit Button */}
          <div class="flex justify-end">
            <button type="submit" disabled={submitting()} class="btn btn-primary">
              <Show when={submitting()}>
                <div class="me-2 h-4 w-4 animate-spin rounded-full border-2 border-current border-t-transparent" />
              </Show>
              {submitting() ? format(t`Submitting...`) : format(t`Submit Ticket`)}
            </button>
          </div>
        </form>
      </Show>

      {/* Help Section */}
      <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-6`}>
        <h2 class="text-lg font-medium text-heading">{format(t`Need Immediate Help?`)}</h2>
        <div class="mt-4 space-y-4">
          <div class="flex items-start space-x-3">
            <svg
              class="mt-0.5 h-5 w-5 text-brand"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
              />
            </svg>
            <div>
              <h3 class="text-sm font-medium text-heading">{format(t`Documentation`)}</h3>
              <p class="text-sm text-muted">
                {docsSentence()[0]}
                <a href="/portal/docs" class="text-brand hover:underline">
                  {format(t`API documentation`)}
                </a>
                {docsSentence()[1]}
              </p>
            </div>
          </div>
          <div class="flex items-start space-x-3">
            <svg
              class="mt-0.5 h-5 w-5 text-brand"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M8 12h.01M12 12h.01M16 12h.01M21 12c0 4.418-4.03 8-9 8a9.863 9.863 0 01-4.255-.949L3 20l1.395-3.72C3.512 15.042 3 13.574 3 12c0-4.418 4.03-8 9-8s9 3.582 9 8z"
              />
            </svg>
            <div>
              <h3 class="text-sm font-medium text-heading">{format(t`Response Time`)}</h3>
              <p class="text-sm text-muted">
                {format(
                  t`We typically respond within 24 hours for standard tickets, and within 4 hours for urgent issues.`,
                )}
              </p>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
