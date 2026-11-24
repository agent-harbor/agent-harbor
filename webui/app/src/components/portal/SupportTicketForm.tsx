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
import type {
  CreateSupportTicketRequest,
  CreateSupportTicketResponse,
  SupportTicketPriority,
  SupportTicketCategory,
} from '~/services/portal/types';
import { portalApiClient, PortalApiError } from '~/services/portal/api';

export interface SupportTicketFormProps {
  /** Callback when ticket is successfully submitted */
  onSuccess?: (response: CreateSupportTicketResponse) => void;
}

/**
 * Priority options with descriptions.
 */
const PRIORITY_OPTIONS: { value: SupportTicketPriority; label: string; description: string }[] = [
  { value: 'low', label: 'Low', description: 'General questions, minor issues' },
  { value: 'medium', label: 'Medium', description: 'Issues affecting functionality' },
  { value: 'high', label: 'High', description: 'Critical issues affecting work' },
  { value: 'urgent', label: 'Urgent', description: 'Service outage or security issue' },
];

/**
 * Category options.
 */
const CATEGORY_OPTIONS: { value: SupportTicketCategory; label: string }[] = [
  { value: 'general', label: 'General Inquiry' },
  { value: 'technical', label: 'Technical Support' },
  { value: 'billing', label: 'Billing Question' },
  { value: 'security', label: 'Security Concern' },
  { value: 'feature_request', label: 'Feature Request' },
  { value: 'other', label: 'Other' },
];

export function SupportTicketForm(props: SupportTicketFormProps) {
  const [subject, setSubject] = createSignal('');
  const [description, setDescription] = createSignal('');
  const [priority, setPriority] = createSignal<SupportTicketPriority>('medium');
  const [category, setCategory] = createSignal<SupportTicketCategory>('general');
  const [contactEmail, setContactEmail] = createSignal('');

  const [submitting, setSubmitting] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [success, setSuccess] = createSignal<CreateSupportTicketResponse | null>(null);

  /**
   * Handle form submission.
   */
  async function handleSubmit(e: Event) {
    e.preventDefault();

    // Validate required fields
    if (!subject().trim()) {
      setError('Subject is required');
      return;
    }
    if (!description().trim()) {
      setError('Description is required');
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

      const response = await portalApiClient.submitSupportTicket(request);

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
        setError(err.message);
      } else {
        setError(err instanceof Error ? err.message : 'Failed to submit ticket');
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

  return (
    <div class="space-y-6">
      {/* Header */}
      <div>
        <h1 class="text-xl font-medium text-heading">Contact Support</h1>
        <p class="mt-1 text-sm text-muted">
          Submit a support ticket and we'll get back to you as soon as possible.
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
              <div class="ml-4 flex-1">
                <h3 class="text-lg font-medium text-heading">Ticket Submitted Successfully</h3>
                <div class="mt-2 text-sm text-primary">
                  <p>{ticket().message}</p>
                  <p class="mt-2">
                    <strong>Ticket Number:</strong>{' '}
                    <code class="rounded bg-status-success/15 px-1 py-0.5">
                      {ticket().ticket_number}
                    </code>
                  </p>
                  <p class="mt-1">
                    <strong>Estimated Response:</strong> {ticket().estimated_response_time}
                  </p>
                </div>
                <div class="mt-4">
                  <button
                    onClick={handleNewTicket}
                    class="text-sm font-medium text-status-success-text hover:underline"
                  >
                    Submit another ticket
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
          {error()}
          <button
            onClick={() => setError(null)}
            class="ml-2 text-status-error-text underline hover:underline"
          >
            Dismiss
          </button>
        </div>
      </Show>

      {/* Support Form */}
      <Show when={!success()}>
        <form onSubmit={handleSubmit} class="space-y-6">
          <div class="rounded-lg border border-bdr-subtle bg-surface-overlay p-6">
            {/* Subject */}
            <div>
              <label for="subject" class="block text-sm font-medium text-primary">
                Subject <span class="text-status-error-text">*</span>
              </label>
              <input
                type="text"
                id="subject"
                value={subject()}
                onInput={e => setSubject(e.currentTarget.value)}
                placeholder="Brief summary of your issue"
                maxLength={200}
                required
                class="mt-1 block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 shadow-sm focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
              />
            </div>

            {/* Category and Priority Row */}
            <div class="mt-6 grid grid-cols-1 gap-6 sm:grid-cols-2">
              {/* Category */}
              <div>
                <label for="category" class="block text-sm font-medium text-primary">
                  Category
                </label>
                <div class="relative">
                  <select
                    id="category"
                    value={category()}
                    onChange={e => setCategory(e.currentTarget.value as SupportTicketCategory)}
                    class="appearance-none cursor-pointer mt-1 block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 pr-8 shadow-sm focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                  >
                    <For each={CATEGORY_OPTIONS}>
                      {option => <option value={option.value}>{option.label}</option>}
                    </For>
                  </select>
                  <svg
                    class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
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
                  Priority
                </label>
                <div class="relative">
                  <select
                    id="priority"
                    value={priority()}
                    onChange={e => setPriority(e.currentTarget.value as SupportTicketPriority)}
                    class="appearance-none cursor-pointer mt-1 block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 pr-8 shadow-sm focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                  >
                    <For each={PRIORITY_OPTIONS}>
                      {option => (
                        <option value={option.value}>
                          {option.label} - {option.description}
                        </option>
                      )}
                    </For>
                  </select>
                  <svg
                    class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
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
                Description <span class="text-status-error-text">*</span>
              </label>
              <textarea
                id="description"
                value={description()}
                onInput={e => setDescription(e.currentTarget.value)}
                placeholder="Please provide as much detail as possible about your issue..."
                rows={6}
                required
                maxLength={10000}
                class="mt-1 block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 shadow-sm focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
              />
              <p class="mt-1 text-xs text-muted">
                Include error messages, steps to reproduce, and any other relevant information.
              </p>
            </div>

            {/* Contact Email (Optional) */}
            <div class="mt-6">
              <label for="contactEmail" class="block text-sm font-medium text-primary">
                Contact Email (optional)
              </label>
              <input
                type="email"
                id="contactEmail"
                value={contactEmail()}
                onInput={e => setContactEmail(e.currentTarget.value)}
                placeholder="your@email.com"
                class="mt-1 block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 shadow-sm focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
              />
              <p class="mt-1 text-xs text-muted">Leave empty to use your account email address.</p>
            </div>
          </div>

          {/* Submit Button */}
          <div class="flex justify-end">
            <button
              type="submit"
              disabled={submitting()}
              class="inline-flex items-center rounded-lg bg-brand px-6 py-3 text-sm font-medium text-black shadow-[0_0_15px_rgba(0,255,247,0.3)] hover:bg-brand-hover hover:shadow-[0_0_20px_rgba(0,255,247,0.4)] focus:outline-none focus:ring-2 focus:ring-brand focus:ring-offset-2 disabled:opacity-50"
            >
              <Show when={submitting()}>
                <div class="mr-2 h-4 w-4 animate-spin rounded-full border-2 border-white border-t-transparent" />
              </Show>
              {submitting() ? 'Submitting...' : 'Submit Ticket'}
            </button>
          </div>
        </form>
      </Show>

      {/* Help Section */}
      <div class="rounded-lg border border-bdr-subtle bg-surface-overlay p-6">
        <h2 class="text-lg font-medium text-heading">Need Immediate Help?</h2>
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
              <h3 class="text-sm font-medium text-heading">Documentation</h3>
              <p class="text-sm text-muted">
                Check our{' '}
                <a href="/portal/docs" class="text-brand hover:underline">
                  API documentation
                </a>{' '}
                for guides and reference materials.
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
              <h3 class="text-sm font-medium text-heading">Response Time</h3>
              <p class="text-sm text-muted">
                We typically respond within 24 hours for standard tickets, and within 4 hours for
                urgent issues.
              </p>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
