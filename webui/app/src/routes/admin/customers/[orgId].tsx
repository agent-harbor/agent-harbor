/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin Customer Detail Page (M12)
 *
 * Shows organization info, members, subscription details, recent invoices,
 * and admin actions (suspend/unsuspend) for a specific customer organization.
 */

import { createSignal, For, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A } from '@solidjs/router';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import { formatCurrency } from '@agent-harbor/platform/src/viewmodel/billing-vm';
import {
  getCustomerStatusBadge,
  formatMrr,
} from '@agent-harbor/platform/src/viewmodel/admin-customers-vm';
import type { AdminCustomerDetail, OrgMember, SubscriptionInfo, Invoice } from '~/lib/api';

// =============================================================================
// Mock data — will be replaced with real API calls once admin endpoints are wired
// =============================================================================

const MOCK_CUSTOMER_DETAIL: AdminCustomerDetail = {
  orgId: 'org-1',
  orgName: 'Acme Corp',
  slug: 'acme-corp',
  plan: 'team',
  seatsUsed: 5,
  mrr: 7500,
  executorSpend: 2000,
  status: 'active',
  createdAt: '2025-01-15T10:00:00Z',
  members: [
    {
      userId: 'u-1',
      email: 'alice@acme.com',
      name: 'Alice Admin',
      role: 'admin',
      joinedAt: '2025-01-15T10:00:00Z',
    },
    {
      userId: 'u-2',
      email: 'bob@acme.com',
      name: 'Bob Operator',
      role: 'operator',
      joinedAt: '2025-02-01T14:00:00Z',
    },
    {
      userId: 'u-3',
      email: 'carol@acme.com',
      name: 'Carol Viewer',
      role: 'viewer',
      joinedAt: '2025-03-01T09:00:00Z',
    },
  ],
  subscriptionInfo: {
    id: 'sub-1',
    plan: 'team',
    status: 'active',
    seatsUsed: 5,
    seatsLimit: 50,
    currentPeriodEnd: '2026-05-15T00:00:00Z',
    cancelAtPeriodEnd: false,
  },
  recentInvoices: [
    {
      id: 'inv-2',
      number: 'INV-0002',
      amountDue: 7500,
      amountPaid: 7500,
      currency: 'usd',
      status: 'paid',
      periodStart: '2026-03-01T00:00:00Z',
      periodEnd: '2026-03-31T00:00:00Z',
      pdfUrl: 'https://stripe.com/invoice/inv-2.pdf',
      createdAt: '2026-04-01T00:00:00Z',
    },
    {
      id: 'inv-1',
      number: 'INV-0001',
      amountDue: 7500,
      amountPaid: 7500,
      currency: 'usd',
      status: 'paid',
      periodStart: '2026-02-01T00:00:00Z',
      periodEnd: '2026-02-28T00:00:00Z',
      pdfUrl: 'https://stripe.com/invoice/inv-1.pdf',
      createdAt: '2026-03-01T00:00:00Z',
    },
  ],
};

// =============================================================================
// Helpers
// =============================================================================

function formatDate(iso: string): string {
  try {
    return new Date(iso).toLocaleDateString('en-US', {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
    });
  } catch {
    return iso;
  }
}

function statusBadgeClasses(color: string): string {
  switch (color) {
    case 'green':
      return 'bg-green-900/40 text-green-400 border-green-700';
    case 'yellow':
      return 'bg-yellow-900/40 text-yellow-400 border-yellow-700';
    case 'red':
      return 'bg-red-900/40 text-red-400 border-red-700';
    default:
      return 'bg-gray-800 text-gray-400 border-gray-600';
  }
}

function roleBadgeClasses(role: string): string {
  switch (role) {
    case 'admin':
      return 'bg-cyan-900/40 text-cyan-400 border-cyan-700';
    case 'operator':
      return 'bg-yellow-900/40 text-yellow-400 border-yellow-700';
    default:
      return 'bg-gray-800 text-gray-400 border-gray-600';
  }
}

function invoiceStatusClasses(status: string): string {
  switch (status) {
    case 'paid':
      return 'bg-green-900/40 text-green-400 border-green-700';
    case 'open':
      return 'bg-yellow-900/40 text-yellow-400 border-yellow-700';
    case 'void':
    case 'uncollectible':
      return 'bg-red-900/40 text-red-400 border-red-700';
    default:
      return 'bg-gray-800 text-gray-400 border-gray-600';
  }
}

// =============================================================================
// Component
// =============================================================================

export default function CustomerDetailsRoute() {
  const [detail] = createSignal<AdminCustomerDetail>(MOCK_CUSTOMER_DETAIL);
  const [actionError, setActionError] = createSignal('');

  const badge = () => getCustomerStatusBadge(detail().status);

  async function handleToggleSuspend() {
    setActionError('');
    // TODO: Wire to real admin API
    try {
      // Placeholder for suspend/unsuspend action
      console.log('Toggle suspend for', detail().orgId);
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Action failed');
    }
  }

  return (
    <>
      <Title>Customer Details - Agent Harbor Admin</Title>
      <PlatformOnly feature="billing" featureLabel="Customer Details">
        <div class="mx-auto max-w-5xl px-4 py-8">
          {/* Back link */}
          <A
            href="/admin/customers"
            class="mb-4 inline-block font-mono text-sm text-cyan-400 hover:text-cyan-300"
          >
            &larr; Back to Customers
          </A>

          {/* Action error */}
          <Show when={actionError()}>
            <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-red-400">
              {actionError()}
            </div>
          </Show>

          {/* Organization Info Card */}
          <div
            class="mb-8 rounded-lg border border-gray-800 bg-[#0d1117] p-6"
            data-testid="org-info-card"
          >
            <div class="flex items-start justify-between">
              <div>
                <h1 class="font-mono text-2xl font-bold text-gray-200">{detail().orgName}</h1>
                <p class="mt-1 font-mono text-sm text-gray-500">
                  <code class="rounded bg-gray-800 px-1.5 py-0.5">{detail().slug}</code>
                </p>
              </div>
              <div class="flex items-center gap-3">
                <span
                  class={`inline-block rounded border px-2 py-0.5 font-mono text-xs ${statusBadgeClasses(badge().color)}`}
                >
                  {badge().label}
                </span>
                <button
                  type="button"
                  onClick={handleToggleSuspend}
                  class={`rounded-md px-3 py-1.5 font-mono text-xs font-semibold transition-colors ${
                    detail().status === 'suspended'
                      ? 'bg-green-600 text-white hover:bg-green-500'
                      : 'bg-yellow-600 text-white hover:bg-yellow-500'
                  }`}
                >
                  {detail().status === 'suspended' ? 'Unsuspend' : 'Suspend'}
                </button>
              </div>
            </div>
            <div class="mt-4 grid grid-cols-2 gap-4 sm:grid-cols-4">
              <div>
                <span class="block font-mono text-xs text-gray-500">Plan</span>
                <span class="font-mono text-sm text-gray-200">{detail().plan}</span>
              </div>
              <div>
                <span class="block font-mono text-xs text-gray-500">Seats</span>
                <span class="font-mono text-sm text-gray-200">{detail().seatsUsed}</span>
              </div>
              <div>
                <span class="block font-mono text-xs text-gray-500">MRR</span>
                <span class="font-mono text-sm text-gray-200">{formatMrr(detail().mrr)}</span>
              </div>
              <div>
                <span class="block font-mono text-xs text-gray-500">Created</span>
                <span class="font-mono text-sm text-gray-200">
                  {formatDate(detail().createdAt)}
                </span>
              </div>
            </div>
          </div>

          {/* Members List */}
          <div
            class="mb-8 rounded-lg border border-gray-800 bg-[#0d1117] p-6"
            data-testid="members-section"
          >
            <h2 class="mb-4 font-mono text-lg font-semibold text-gray-200">
              Members ({detail().members.length})
            </h2>
            <table class="w-full">
              <thead>
                <tr class="border-b border-gray-800">
                  <th class="px-4 py-2 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                    Name
                  </th>
                  <th class="px-4 py-2 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                    Email
                  </th>
                  <th class="px-4 py-2 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                    Role
                  </th>
                  <th class="px-4 py-2 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                    Joined
                  </th>
                </tr>
              </thead>
              <tbody>
                <For each={detail().members}>
                  {member => (
                    <tr class="border-b border-gray-800/50 last:border-0">
                      <td class="px-4 py-2 font-mono text-sm text-gray-200">{member.name}</td>
                      <td class="px-4 py-2 font-mono text-sm text-gray-400">{member.email}</td>
                      <td class="px-4 py-2">
                        <span
                          class={`inline-block rounded border px-2 py-0.5 font-mono text-xs ${roleBadgeClasses(member.role)}`}
                        >
                          {member.role}
                        </span>
                      </td>
                      <td class="px-4 py-2 font-mono text-sm text-gray-400">
                        {formatDate(member.joinedAt)}
                      </td>
                    </tr>
                  )}
                </For>
              </tbody>
            </table>
          </div>

          {/* Subscription Details */}
          <Show when={detail().subscriptionInfo}>
            {subInfo => (
              <div
                class="mb-8 rounded-lg border border-gray-800 bg-[#0d1117] p-6"
                data-testid="subscription-section"
              >
                <h2 class="mb-4 font-mono text-lg font-semibold text-gray-200">Subscription</h2>
                <div class="grid grid-cols-2 gap-4 sm:grid-cols-4">
                  <div>
                    <span class="block font-mono text-xs text-gray-500">Plan</span>
                    <span class="font-mono text-sm text-gray-200">{subInfo().plan}</span>
                  </div>
                  <div>
                    <span class="block font-mono text-xs text-gray-500">Status</span>
                    <span class="font-mono text-sm text-gray-200">{subInfo().status}</span>
                  </div>
                  <div>
                    <span class="block font-mono text-xs text-gray-500">Seats</span>
                    <span class="font-mono text-sm text-gray-200">
                      {subInfo().seatsUsed} / {subInfo().seatsLimit}
                    </span>
                  </div>
                  <div>
                    <span class="block font-mono text-xs text-gray-500">Renews</span>
                    <span class="font-mono text-sm text-gray-200">
                      {formatDate(subInfo().currentPeriodEnd)}
                    </span>
                  </div>
                </div>
                <Show when={subInfo().cancelAtPeriodEnd}>
                  <p class="mt-3 font-mono text-xs text-yellow-400">
                    Subscription will cancel at end of current period
                  </p>
                </Show>
              </div>
            )}
          </Show>

          {/* Recent Invoices */}
          <div
            class="rounded-lg border border-gray-800 bg-[#0d1117] p-6"
            data-testid="invoices-section"
          >
            <h2 class="mb-4 font-mono text-lg font-semibold text-gray-200">Recent Invoices</h2>
            <Show
              when={detail().recentInvoices.length > 0}
              fallback={<p class="font-mono text-sm text-gray-500">No invoices yet</p>}
            >
              <table class="w-full">
                <thead>
                  <tr class="border-b border-gray-800">
                    <th class="px-4 py-2 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Invoice #
                    </th>
                    <th class="px-4 py-2 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Date
                    </th>
                    <th class="px-4 py-2 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Amount
                    </th>
                    <th class="px-4 py-2 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      Status
                    </th>
                    <th class="px-4 py-2 text-left font-mono text-xs font-semibold uppercase text-gray-400">
                      PDF
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={detail().recentInvoices}>
                    {invoice => (
                      <tr class="border-b border-gray-800/50 last:border-0">
                        <td class="px-4 py-2 font-mono text-sm text-gray-200">
                          {invoice.number ?? '\u2014'}
                        </td>
                        <td class="px-4 py-2 font-mono text-sm text-gray-400">
                          {formatDate(invoice.createdAt)}
                        </td>
                        <td class="px-4 py-2 font-mono text-sm text-gray-200">
                          {formatCurrency(invoice.amountDue, invoice.currency)}
                        </td>
                        <td class="px-4 py-2">
                          <span
                            class={`inline-block rounded border px-2 py-0.5 font-mono text-xs ${invoiceStatusClasses(invoice.status)}`}
                          >
                            {invoice.status}
                          </span>
                        </td>
                        <td class="px-4 py-2">
                          <Show when={invoice.pdfUrl}>
                            <a
                              href={invoice.pdfUrl!}
                              target="_blank"
                              rel="noopener noreferrer"
                              class="font-mono text-xs text-cyan-400 hover:text-cyan-300"
                            >
                              Download
                            </a>
                          </Show>
                        </td>
                      </tr>
                    )}
                  </For>
                </tbody>
              </table>
            </Show>
          </div>
        </div>
      </PlatformOnly>
    </>
  );
}
