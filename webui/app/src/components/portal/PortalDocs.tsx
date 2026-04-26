/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * PortalDocs Component
 *
 * Displays interactive API documentation for the tenant.
 * Provides links to OpenAPI specs and quick start guides.
 */

import { A } from '@solidjs/router';

export interface PortalDocsProps {
  /** Base URL for API documentation (defaults to '/api/docs') */
  docsUrl?: string;
  /** URL for OpenAPI spec (defaults to '/api/openapi.json') */
  openApiUrl?: string;
}

/**
 * Documentation section card.
 */
function DocSection(props: {
  title: string;
  description: string;
  icon: string;
  href?: string;
  external?: boolean;
  children?: any;
}) {
  const content = (
    <div class="flex items-start space-x-4">
      <div class="flex h-10 w-10 flex-shrink-0 items-center justify-center rounded-lg bg-brand/20 text-brand">
        <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d={props.icon} />
        </svg>
      </div>
      <div class="flex-1">
        <h3 class="text-sm font-medium text-heading">{props.title}</h3>
        <p class="mt-1 text-sm text-secondary">{props.description}</p>
        {props.children}
      </div>
    </div>
  );

  if (props.href) {
    if (props.external) {
      return (
        <a
          href={props.href}
          target="_blank"
          rel="noopener noreferrer"
          class="block rounded-lg border border-subtle bg-surface-overlay p-6 shadow-sm transition-all duration-200 hover:border-brand/30 hover:shadow-[0_0_20px_rgba(0,255,247,0.08)]"
        >
          {content}
          <div class="mt-3 flex items-center text-sm text-brand">
            <span>Open documentation</span>
            <svg class="ml-1 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M10 6H6a2 2 0 00-2 2v10a2 2 0 002 2h10a2 2 0 002-2v-4M14 4h6m0 0v6m0-6L10 14"
              />
            </svg>
          </div>
        </a>
      );
    }
    return (
      <A
        href={props.href}
        class="block rounded-lg border border-subtle bg-surface-overlay p-6 shadow-sm transition-all duration-200 hover:border-brand/30 hover:shadow-[0_0_20px_rgba(0,255,247,0.08)]"
      >
        {content}
      </A>
    );
  }

  return (
    <div class="rounded-lg border border-subtle bg-surface-overlay p-6 shadow-sm transition-all duration-200 hover:border-brand/30 hover:shadow-[0_0_20px_rgba(0,255,247,0.08)]">
      {content}
    </div>
  );
}

/**
 * Code example block.
 */
function CodeExample(props: { title: string; language: string; code: string }) {
  return (
    <div class="rounded-lg border border-subtle bg-surface-overlay shadow-sm">
      <div class="flex items-center justify-between border-b border-default px-4 py-2">
        <span class="text-sm font-medium text-primary">{props.title}</span>
        <span class="rounded bg-surface-hover px-2 py-0.5 text-xs text-secondary">
          {props.language}
        </span>
      </div>
      <pre class="overflow-x-auto bg-surface-overlay p-4 text-sm text-primary">
        <code>{props.code}</code>
      </pre>
    </div>
  );
}

export function PortalDocs(props: PortalDocsProps) {
  const docsUrl = props.docsUrl ?? '/api/docs';
  const openApiUrl = props.openApiUrl ?? '/api/openapi.json';

  return (
    <div class="space-y-6">
      {/* Header */}
      <div>
        <h1 class="text-2xl font-bold text-heading">API Documentation</h1>
        <p class="mt-1 text-sm text-secondary">
          Learn how to integrate with Agent Harbor using our APIs.
        </p>
      </div>

      {/* Quick Links */}
      <div class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
        <DocSection
          title="Interactive API Explorer"
          description="Try API endpoints directly in your browser with our Swagger UI."
          icon="M9.75 17L9 20l-1 1h8l-1-1-.75-3M3 13h18M5 17h14a2 2 0 002-2V5a2 2 0 00-2-2H5a2 2 0 00-2 2v10a2 2 0 002 2z"
          href={docsUrl}
          external={true}
        />
        <DocSection
          title="OpenAPI Specification"
          description="Download the OpenAPI 3.0 specification for code generation."
          icon="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
          href={openApiUrl}
          external={true}
        />
        <DocSection
          title="API Key Management"
          description="Create and manage API keys for authentication."
          icon="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z"
          href="/portal/api-keys"
        />
      </div>

      {/* Quick Start Guide */}
      <div class="rounded-lg border border-subtle bg-surface-overlay p-6 shadow-sm">
        <h2 class="text-lg font-medium text-heading">Quick Start Guide</h2>
        <p class="mt-2 text-sm text-secondary">
          Get started with the Agent Harbor API in just a few steps.
        </p>

        <div class="mt-6 space-y-6">
          {/* Step 1 */}
          <div class="flex items-start space-x-4">
            <div class="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-xl bg-brand/20 text-sm font-semibold text-brand">
              1
            </div>
            <div class="flex-1">
              <h3 class="text-sm font-medium text-heading">Create an API Key</h3>
              <p class="mt-1 text-sm text-secondary">
                Go to the{' '}
                <A href="/portal/api-keys" class="text-brand hover:underline">
                  API Keys page
                </A>{' '}
                and create a new API key. Store it securely.
              </p>
            </div>
          </div>

          {/* Step 2 */}
          <div class="flex items-start space-x-4">
            <div class="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-xl bg-brand/20 text-sm font-semibold text-brand">
              2
            </div>
            <div class="flex-1">
              <h3 class="text-sm font-medium text-heading">Authenticate Your Requests</h3>
              <p class="mt-1 text-sm text-secondary">
                Include your API key in the Authorization header of all requests.
              </p>
              <div class="mt-3">
                <CodeExample
                  title="Authentication Header"
                  language="HTTP"
                  code={`Authorization: Bearer YOUR_API_KEY`}
                />
              </div>
            </div>
          </div>

          {/* Step 3 */}
          <div class="flex items-start space-x-4">
            <div class="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-xl bg-brand/20 text-sm font-semibold text-brand">
              3
            </div>
            <div class="flex-1">
              <h3 class="text-sm font-medium text-heading">Make Your First Request</h3>
              <p class="mt-1 text-sm text-secondary">
                Create a new agent session to start working with agents.
              </p>
              <div class="mt-3">
                <CodeExample
                  title="Create Session"
                  language="curl"
                  code={`curl -X POST https://api.agent-harbor.com/v1/sessions \\
  -H "Authorization: Bearer YOUR_API_KEY" \\
  -H "Content-Type: application/json" \\
  -d '{"executor": "claude-code"}'`}
                />
              </div>
            </div>
          </div>

          {/* Step 4 */}
          <div class="flex items-start space-x-4">
            <div class="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-xl bg-brand/20 text-sm font-semibold text-brand">
              4
            </div>
            <div class="flex-1">
              <h3 class="text-sm font-medium text-heading">Send Commands to the Agent</h3>
              <p class="mt-1 text-sm text-secondary">
                Use the session to send commands and receive responses.
              </p>
              <div class="mt-3">
                <CodeExample
                  title="Send Command"
                  language="curl"
                  code={`curl -X POST https://api.agent-harbor.com/v1/sessions/{session_id}/commands \\
  -H "Authorization: Bearer YOUR_API_KEY" \\
  -H "Content-Type: application/json" \\
  -d '{"command": "create a hello world python script"}'`}
                />
              </div>
            </div>
          </div>
        </div>
      </div>

      {/* API Endpoints Overview */}
      <div class="rounded-lg border border-subtle bg-surface-overlay p-6 shadow-sm">
        <h2 class="text-lg font-medium text-heading">API Endpoints Overview</h2>
        <p class="mt-2 text-sm text-secondary">Key endpoints available for your integration.</p>

        <div class="mt-4 overflow-hidden rounded-lg border border-default">
          <table class="min-w-full divide-y divide-border-subtle">
            <thead class="bg-surface-hover">
              <tr>
                <th class="px-4 py-3 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Method
                </th>
                <th class="px-4 py-3 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Endpoint
                </th>
                <th class="px-4 py-3 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Description
                </th>
              </tr>
            </thead>
            <tbody class="divide-y divide-border-subtle bg-surface-overlay">
              <tr>
                <td class="whitespace-nowrap px-4 py-3">
                  <span class="rounded bg-green-900/30 px-2 py-1 text-xs font-medium text-green-400">
                    GET
                  </span>
                </td>
                <td class="px-4 py-3 font-mono text-sm text-heading">/v1/sessions</td>
                <td class="px-4 py-3 text-sm text-muted">List all sessions</td>
              </tr>
              <tr>
                <td class="whitespace-nowrap px-4 py-3">
                  <span class="rounded bg-cyan-900/30 px-2 py-1 text-xs font-medium text-cyan-400">
                    POST
                  </span>
                </td>
                <td class="px-4 py-3 font-mono text-sm text-heading">/v1/sessions</td>
                <td class="px-4 py-3 text-sm text-muted">Create a new session</td>
              </tr>
              <tr>
                <td class="whitespace-nowrap px-4 py-3">
                  <span class="rounded bg-green-900/30 px-2 py-1 text-xs font-medium text-green-400">
                    GET
                  </span>
                </td>
                <td class="px-4 py-3 font-mono text-sm text-heading">/v1/sessions/:id</td>
                <td class="px-4 py-3 text-sm text-muted">Get session details</td>
              </tr>
              <tr>
                <td class="whitespace-nowrap px-4 py-3">
                  <span class="rounded bg-cyan-900/30 px-2 py-1 text-xs font-medium text-cyan-400">
                    POST
                  </span>
                </td>
                <td class="px-4 py-3 font-mono text-sm text-heading">/v1/sessions/:id/commands</td>
                <td class="px-4 py-3 text-sm text-muted">Send command to agent</td>
              </tr>
              <tr>
                <td class="whitespace-nowrap px-4 py-3">
                  <span class="rounded bg-red-900/30 px-2 py-1 text-xs font-medium text-red-400">
                    DELETE
                  </span>
                </td>
                <td class="px-4 py-3 font-mono text-sm text-heading">/v1/sessions/:id</td>
                <td class="px-4 py-3 text-sm text-muted">Terminate session</td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>

      {/* SDKs and Libraries */}
      <div class="rounded-lg border border-subtle bg-surface-overlay p-6 shadow-sm">
        <h2 class="text-lg font-medium text-heading">SDKs and Libraries</h2>
        <p class="mt-2 text-sm text-secondary">Client libraries to make integration easier.</p>

        <div class="mt-4 grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
          <div class="rounded-lg border border-default p-4 transition-all duration-200 hover:border-brand/20">
            <div class="flex items-center space-x-3">
              <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-yellow-900/30">
                <span class="text-lg font-bold text-yellow-400">JS</span>
              </div>
              <div>
                <h3 class="text-sm font-medium text-heading">JavaScript/TypeScript</h3>
                <p class="text-xs text-muted">npm install @agentharbor/sdk</p>
              </div>
            </div>
          </div>

          <div class="rounded-lg border border-default p-4 transition-all duration-200 hover:border-brand/20">
            <div class="flex items-center space-x-3">
              <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-cyan-900/30">
                <span class="text-lg font-bold text-cyan-400">Py</span>
              </div>
              <div>
                <h3 class="text-sm font-medium text-heading">Python</h3>
                <p class="text-xs text-muted">pip install agentharbor</p>
              </div>
            </div>
          </div>

          <div class="rounded-lg border border-default p-4 transition-all duration-200 hover:border-brand/20">
            <div class="flex items-center space-x-3">
              <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-orange-900/30">
                <span class="text-lg font-bold text-orange-400">Rs</span>
              </div>
              <div>
                <h3 class="text-sm font-medium text-heading">Rust</h3>
                <p class="text-xs text-muted">cargo add agentharbor</p>
              </div>
            </div>
          </div>
        </div>

        <p class="mt-4 text-xs text-muted">
          More SDKs coming soon. You can also generate clients from the OpenAPI specification.
        </p>
      </div>
    </div>
  );
}
