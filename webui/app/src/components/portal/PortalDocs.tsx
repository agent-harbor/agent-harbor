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
      <div class="flex h-10 w-10 flex-shrink-0 items-center justify-center rounded-lg bg-teal-100 text-teal-600">
        <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d={props.icon} />
        </svg>
      </div>
      <div class="flex-1">
        <h3 class="text-sm font-medium text-gray-900">{props.title}</h3>
        <p class="mt-1 text-sm text-gray-500">{props.description}</p>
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
          class="block rounded-lg border border-gray-200 bg-white p-6 shadow-sm transition-shadow hover:border-teal-500 hover:shadow-md"
        >
          {content}
          <div class="mt-3 flex items-center text-sm text-teal-600">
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
        class="block rounded-lg border border-gray-200 bg-white p-6 shadow-sm transition-shadow hover:border-teal-500 hover:shadow-md"
      >
        {content}
      </A>
    );
  }

  return (
    <div class="rounded-lg border border-gray-200 bg-white p-6 shadow-sm">{content}</div>
  );
}

/**
 * Code example block.
 */
function CodeExample(props: { title: string; language: string; code: string }) {
  return (
    <div class="rounded-lg border border-gray-200 bg-white shadow-sm">
      <div class="flex items-center justify-between border-b border-gray-200 px-4 py-2">
        <span class="text-sm font-medium text-gray-700">{props.title}</span>
        <span class="rounded bg-gray-100 px-2 py-0.5 text-xs text-gray-600">{props.language}</span>
      </div>
      <pre class="overflow-x-auto bg-gray-900 p-4 text-sm text-gray-100">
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
        <h1 class="text-2xl font-bold text-gray-900">API Documentation</h1>
        <p class="mt-1 text-sm text-gray-500">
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
      <div class="rounded-lg border border-gray-200 bg-white p-6 shadow-sm">
        <h2 class="text-lg font-medium text-gray-900">Quick Start Guide</h2>
        <p class="mt-2 text-sm text-gray-500">
          Get started with the Agent Harbor API in just a few steps.
        </p>

        <div class="mt-6 space-y-6">
          {/* Step 1 */}
          <div class="flex items-start space-x-4">
            <div class="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-full bg-teal-100 text-sm font-semibold text-teal-600">
              1
            </div>
            <div class="flex-1">
              <h3 class="text-sm font-medium text-gray-900">Create an API Key</h3>
              <p class="mt-1 text-sm text-gray-500">
                Go to the{' '}
                <A href="/portal/api-keys" class="text-teal-600 hover:underline">
                  API Keys page
                </A>{' '}
                and create a new API key. Store it securely.
              </p>
            </div>
          </div>

          {/* Step 2 */}
          <div class="flex items-start space-x-4">
            <div class="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-full bg-teal-100 text-sm font-semibold text-teal-600">
              2
            </div>
            <div class="flex-1">
              <h3 class="text-sm font-medium text-gray-900">Authenticate Your Requests</h3>
              <p class="mt-1 text-sm text-gray-500">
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
            <div class="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-full bg-teal-100 text-sm font-semibold text-teal-600">
              3
            </div>
            <div class="flex-1">
              <h3 class="text-sm font-medium text-gray-900">Make Your First Request</h3>
              <p class="mt-1 text-sm text-gray-500">
                Create a new agent session to start working with agents.
              </p>
              <div class="mt-3">
                <CodeExample
                  title="Create Session"
                  language="curl"
                  code={`curl -X POST https://api.agentharbor.io/v1/sessions \\
  -H "Authorization: Bearer YOUR_API_KEY" \\
  -H "Content-Type: application/json" \\
  -d '{"executor": "claude-code"}'`}
                />
              </div>
            </div>
          </div>

          {/* Step 4 */}
          <div class="flex items-start space-x-4">
            <div class="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-full bg-teal-100 text-sm font-semibold text-teal-600">
              4
            </div>
            <div class="flex-1">
              <h3 class="text-sm font-medium text-gray-900">Send Commands to the Agent</h3>
              <p class="mt-1 text-sm text-gray-500">
                Use the session to send commands and receive responses.
              </p>
              <div class="mt-3">
                <CodeExample
                  title="Send Command"
                  language="curl"
                  code={`curl -X POST https://api.agentharbor.io/v1/sessions/{session_id}/commands \\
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
      <div class="rounded-lg border border-gray-200 bg-white p-6 shadow-sm">
        <h2 class="text-lg font-medium text-gray-900">API Endpoints Overview</h2>
        <p class="mt-2 text-sm text-gray-500">
          Key endpoints available for your integration.
        </p>

        <div class="mt-4 overflow-hidden rounded-lg border border-gray-200">
          <table class="min-w-full divide-y divide-gray-200">
            <thead class="bg-gray-50">
              <tr>
                <th class="px-4 py-3 text-left text-xs font-medium uppercase tracking-wider text-gray-500">
                  Method
                </th>
                <th class="px-4 py-3 text-left text-xs font-medium uppercase tracking-wider text-gray-500">
                  Endpoint
                </th>
                <th class="px-4 py-3 text-left text-xs font-medium uppercase tracking-wider text-gray-500">
                  Description
                </th>
              </tr>
            </thead>
            <tbody class="divide-y divide-gray-200 bg-white">
              <tr>
                <td class="whitespace-nowrap px-4 py-3">
                  <span class="rounded bg-green-100 px-2 py-1 text-xs font-medium text-green-800">
                    GET
                  </span>
                </td>
                <td class="px-4 py-3 font-mono text-sm text-gray-900">/v1/sessions</td>
                <td class="px-4 py-3 text-sm text-gray-500">List all sessions</td>
              </tr>
              <tr>
                <td class="whitespace-nowrap px-4 py-3">
                  <span class="rounded bg-blue-100 px-2 py-1 text-xs font-medium text-blue-800">
                    POST
                  </span>
                </td>
                <td class="px-4 py-3 font-mono text-sm text-gray-900">/v1/sessions</td>
                <td class="px-4 py-3 text-sm text-gray-500">Create a new session</td>
              </tr>
              <tr>
                <td class="whitespace-nowrap px-4 py-3">
                  <span class="rounded bg-green-100 px-2 py-1 text-xs font-medium text-green-800">
                    GET
                  </span>
                </td>
                <td class="px-4 py-3 font-mono text-sm text-gray-900">/v1/sessions/:id</td>
                <td class="px-4 py-3 text-sm text-gray-500">Get session details</td>
              </tr>
              <tr>
                <td class="whitespace-nowrap px-4 py-3">
                  <span class="rounded bg-blue-100 px-2 py-1 text-xs font-medium text-blue-800">
                    POST
                  </span>
                </td>
                <td class="px-4 py-3 font-mono text-sm text-gray-900">/v1/sessions/:id/commands</td>
                <td class="px-4 py-3 text-sm text-gray-500">Send command to agent</td>
              </tr>
              <tr>
                <td class="whitespace-nowrap px-4 py-3">
                  <span class="rounded bg-red-100 px-2 py-1 text-xs font-medium text-red-800">
                    DELETE
                  </span>
                </td>
                <td class="px-4 py-3 font-mono text-sm text-gray-900">/v1/sessions/:id</td>
                <td class="px-4 py-3 text-sm text-gray-500">Terminate session</td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>

      {/* SDKs and Libraries */}
      <div class="rounded-lg border border-gray-200 bg-white p-6 shadow-sm">
        <h2 class="text-lg font-medium text-gray-900">SDKs and Libraries</h2>
        <p class="mt-2 text-sm text-gray-500">
          Client libraries to make integration easier.
        </p>

        <div class="mt-4 grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
          <div class="rounded-lg border border-gray-200 p-4">
            <div class="flex items-center space-x-3">
              <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-yellow-100">
                <span class="text-lg font-bold text-yellow-600">JS</span>
              </div>
              <div>
                <h3 class="text-sm font-medium text-gray-900">JavaScript/TypeScript</h3>
                <p class="text-xs text-gray-500">npm install @agentharbor/sdk</p>
              </div>
            </div>
          </div>

          <div class="rounded-lg border border-gray-200 p-4">
            <div class="flex items-center space-x-3">
              <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-blue-100">
                <span class="text-lg font-bold text-blue-600">Py</span>
              </div>
              <div>
                <h3 class="text-sm font-medium text-gray-900">Python</h3>
                <p class="text-xs text-gray-500">pip install agentharbor</p>
              </div>
            </div>
          </div>

          <div class="rounded-lg border border-gray-200 p-4">
            <div class="flex items-center space-x-3">
              <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-orange-100">
                <span class="text-lg font-bold text-orange-600">Rs</span>
              </div>
              <div>
                <h3 class="text-sm font-medium text-gray-900">Rust</h3>
                <p class="text-xs text-gray-500">cargo add agentharbor</p>
              </div>
            </div>
          </div>
        </div>

        <p class="mt-4 text-xs text-gray-500">
          More SDKs coming soon. You can also generate clients from the OpenAPI specification.
        </p>
      </div>
    </div>
  );
}
