/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Seed the throwaway breakage database used by the admin breakage triage spec
 * (specs/Breakage-Ingestion-API.md, milestone BI6).
 *
 * start-servers.sh runs `ah-breakage-ingest serve-ingest` over a fresh
 * ephemeral Postgres; this script creates every group the spec triages
 * through the REAL public ingest routes, never through SQL: it registers
 * three installations (`POST /api/v1/breakage-reports/installations`) and
 * submits reports as each (`POST /api/v1/breakage-reports`). The groups, their
 * occurrence sums, daily breakdown and distinct reporters are therefore
 * produced by the same validation, grouping and accept transaction a real
 * client goes through.
 *
 * Every value is invented: registry ids of the report contract, versions like
 * `0.7.3`, and field paths of the account-limits parsers. The installation
 * tokens the service returns stay in this process; they are neither printed
 * nor logged.
 *
 * Usage (from start-servers.sh):
 *
 *   eval "$(node seed-breakage-ingest.mjs)"
 *
 * Prints `NAME=value` lines on stdout for the caller to eval, and progress on
 * stderr.
 *
 * Environment:
 *   BREAKAGE_INGEST_BASE_URL - base URL of the running serve-ingest (required)
 */

const baseUrl = (process.env['BREAKAGE_INGEST_BASE_URL'] || '').replace(/\/+$/, '');
if (!baseUrl) {
  console.error('seed-breakage-ingest: BREAKAGE_INGEST_BASE_URL is not set');
  process.exit(1);
}

/** The reason of a Problem+JSON answer, for an error message (never a value). */
async function problemReason(response) {
  try {
    const body = await response.json();
    return typeof body?.type === 'string' ? body.type : 'no problem type';
  } catch {
    return 'no JSON body';
  }
}

/** Register one installation; returns its token. */
async function register() {
  const response = await fetch(`${baseUrl}/api/v1/breakage-reports/installations`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ schema_version: 1 }),
  });
  if (response.status !== 201) {
    throw new Error(`registration answered ${response.status} (${await problemReason(response)})`);
  }
  const { token } = await response.json();
  if (typeof token !== 'string' || !token.startsWith('ahbr1.')) {
    throw new Error('registration returned no installation token');
  }
  return token;
}

/** The whole UTC hour `hoursAgo` hours before now (`YYYY-MM-DDTHH:00:00Z`). */
function hourAgo(hoursAgo) {
  const hour = Math.floor(Date.now() / 3_600_000) - hoursAgo;
  return `${new Date(hour * 3_600_000).toISOString().slice(0, 13)}:00:00Z`;
}

/** Submit one report as `token`; it must be accepted. */
async function submit(token, report) {
  const response = await fetch(`${baseUrl}/api/v1/breakage-reports`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${token}` },
    body: JSON.stringify({ schema_version: 1, ...report }),
  });
  if (response.status !== 202) {
    throw new Error(`a report answered ${response.status} (${await problemReason(response)})`);
  }
  const { disposition } = await response.json();
  if (disposition !== 'accepted') {
    throw new Error(`a report was not accepted (disposition ${disposition})`);
  }
}

/** The three seeded shapes. */
const ANTHROPIC_TYPE_MISMATCH = {
  subsystem: 'account-limits',
  provider: 'anthropic',
  collection_path: 'provider_api',
  surface: 'anthropic.oauth_usage',
  variant: 'v1',
  error_class: 'type_mismatch',
  changed_fields: [{ path: 'five_hour.utilization', expected: 'number', observed: 'string' }],
};
const CHATGPT_NOT_FOUND = {
  subsystem: 'account-limits',
  provider: 'openai-chatgpt',
  collection_path: 'provider_api',
  surface: 'openai_chatgpt.wham_usage',
  variant: 'v1',
  error_class: 'http_404',
  changed_fields: [],
};
const GOOGLE_UNKNOWN_VARIANT = {
  subsystem: 'account-limits',
  provider: 'google-code-assist',
  collection_path: 'proxy_body',
  surface: 'google_code_assist.retrieve_user_quota',
  variant: 'unknown',
  error_class: 'unknown_variant',
  changed_fields: [],
};

function client(appVersion, component, osFamily) {
  return { app_version: appVersion, component, os_family: osFamily };
}

async function main() {
  const [first, second, third] = [await register(), await register(), await register()];
  console.error('seed-breakage-ingest: registered 3 installations');

  // The anthropic group: 4 reports from 3 installations over 3 days and two
  // versions; occurrences at least 10 + 100 + 1 + 10 = 121.
  await submit(first, {
    ...ANTHROPIC_TYPE_MISMATCH,
    client: client('0.7.2', 'daemon', 'linux'),
    window_start: hourAgo(48),
    occurrences: 10,
  });
  await submit(first, {
    ...ANTHROPIC_TYPE_MISMATCH,
    client: client('0.7.3', 'daemon', 'linux'),
    window_start: hourAgo(24),
    occurrences: 100,
  });
  await submit(second, {
    ...ANTHROPIC_TYPE_MISMATCH,
    client: client('0.7.3', 'cli', 'macos'),
    window_start: hourAgo(24),
    occurrences: 1,
  });
  await submit(third, {
    ...ANTHROPIC_TYPE_MISMATCH,
    client: client('0.7.3', 'daemon', 'windows'),
    window_start: hourAgo(0),
    occurrences: 10,
  });

  // The ChatGPT group: 2 reports from 2 installations; at least 11.
  await submit(first, {
    ...CHATGPT_NOT_FOUND,
    client: client('0.7.3', 'daemon', 'linux'),
    window_start: hourAgo(0),
    occurrences: 1,
  });
  await submit(second, {
    ...CHATGPT_NOT_FOUND,
    client: client('0.7.3', 'cli', 'macos'),
    window_start: hourAgo(0),
    occurrences: 10,
  });

  // The Google group: 1 report; at least 1000.
  await submit(third, {
    ...GOOGLE_UNKNOWN_VARIANT,
    client: client('0.7.2', 'proxy', 'linux'),
    window_start: hourAgo(24),
    occurrences: 1000,
  });
  console.error('seed-breakage-ingest: submitted 7 reports in 3 groups');

  process.stdout.write('AH_E2E_BREAKAGE_SEEDED_GROUPS=3\n');
}

main().catch(error => {
  console.error(`seed-breakage-ingest: ${error.message}`);
  process.exit(1);
});
