/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feedback requests with the rich content agents write (specs/Agent-Feedback.md:
 * the content layer, rich media attachments, `custom_form`): a form of the
 * agent's own HTML in the sandboxed iframe (a mockup, a table and choices,
 * answering through the postMessage protocol), a choice between two mockups,
 * and a question about two screenshots. The pictures are SVG drawn here, as
 * data URLs, so the stories need no server. Stand-in data only.
 */

import type { FeedbackResponseItem } from '@agent-harbor/webui-shared/api';

import { feedbackContentPath } from './feedback-templates';

const svg = (body: string, width = 480, height = 300) =>
  `data:image/svg+xml;utf8,${encodeURIComponent(
    `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}" font-family="sans-serif">${body}</svg>`,
  )}`;

/** A sign-in screen mockup: `variant` a puts the passkey first, b the password. */
function signInMockup(variant: 'a' | 'b'): string {
  const passkey = `<rect x="140" y="${variant === 'a' ? 120 : 200}" width="200" height="36" rx="6" fill="#2563eb"/><text x="240" y="${variant === 'a' ? 143 : 223}" fill="#fff" font-size="14" text-anchor="middle">Sign in with a passkey</text>`;
  const password = `<rect x="140" y="${variant === 'a' ? 200 : 110}" width="200" height="28" rx="4" fill="#fff" stroke="#94a3b8"/><text x="150" y="${variant === 'a' ? 219 : 129}" fill="#94a3b8" font-size="12">Password</text>`;
  return svg(
    `<rect width="480" height="300" fill="#f8fafc"/><rect x="100" y="40" width="280" height="230" rx="12" fill="#fff" stroke="#e2e8f0"/><text x="240" y="85" font-size="18" text-anchor="middle" fill="#0f172a">Sign in</text>${passkey}${password}<text x="240" y="258" font-size="11" text-anchor="middle" fill="#64748b">Mockup ${variant.toUpperCase()}</text>`,
  );
}

/** A screenshot of the token dashboard with `rows` sessions listed. */
function dashboardShot(title: string, rows: number, alert: boolean): string {
  const list = Array.from(
    { length: rows },
    (_, i) =>
      `<rect x="30" y="${80 + i * 34}" width="420" height="26" rx="4" fill="${i % 2 ? '#eef2ff' : '#fff'}"/><text x="40" y="${97 + i * 34}" font-size="12" fill="#334155">session ${i + 1} · token rotated ${i + 2} min ago</text>`,
  ).join('');
  const banner = alert
    ? '<rect x="30" y="250" width="420" height="30" rx="4" fill="#fee2e2"/><text x="40" y="270" font-size="12" fill="#b91c1c">A reused refresh token revoked 3 sessions</text>'
    : '';
  return svg(
    `<rect width="480" height="300" fill="#f1f5f9"/><rect width="480" height="44" fill="#0f172a"/><text x="20" y="28" font-size="15" fill="#fff">${title}</text>${list}${banner}`,
  );
}

/**
 * The agent's own form: a mockup, a table and a choice, answering by
 * postMessage. Styled by the feedback kit's stylesheet (the one the server
 * serves at /api/v1/feedback-kit.css; Storybook serves the same file), linked
 * by absolute URL since a `data:` page has no base to resolve a path against.
 * It speaks the protocol itself (feedback-client.js finds its feedback id in
 * the content path, which a `data:` page has not), so it also applies the
 * theme's tokens and adds the host's face from `init` as the client does: without it the kit's `--ah-font` fell
 * back to the platform sans (Arial) while the template forms had Manrope.
 */
function rotationPolicyForm(feedbackId: string): string {
  const origin = typeof location === 'undefined' ? '' : location.origin;
  const html = `<!doctype html><html><head><meta charset="utf-8">
<link rel="stylesheet" href="${origin}/api/v1/feedback-kit.css">
<style>.bar{height:8px;border-radius:4px;background:var(--ah-border-subtle);margin:6px 0 10px}.bar i{display:block;height:100%;border-radius:4px;background:var(--ah-brand)}</style>
</head><body>
<form id="f" class="ah-stack">
<p>Reuse detection revokes the whole token family; the grace window decides how a racing tab is treated.</p>
<div class="ah-card"><b>Session list (mockup)</b><div>alice@example.com · rotated 2 min ago</div><div class="bar"><i style="width:70%"></i></div><div>bob@example.com · rotated 40 min ago</div><div class="bar"><i style="width:20%"></i></div></div>
<table><tr><th>Policy</th><th>Grace window</th><th>Reuse detection</th><th>Cost</th></tr>
<tr><td>Strict</td><td>0 s</td><td>Revoke the family</td><td>More sign-ins</td></tr>
<tr><td>Lenient</td><td>30 s</td><td>Revoke the family</td><td>Races tolerated</td></tr>
<tr><td>Legacy</td><td>none</td><td>None</td><td>Stolen tokens live on</td></tr></table>
<fieldset><legend>Policy</legend><div class="ah-row">
<label><input type="radio" name="p" value="strict"> Strict</label>
<label><input type="radio" name="p" value="lenient" checked> Lenient (30 s)</label>
<label><input type="radio" name="p" value="legacy"> Legacy</label></div></fieldset>
<label>Comment (optional) <input name="c"></label>
<div class="ah-actions"><button type="submit" data-ah-submit>Send the policy</button></div></form>
<script>
var id=${JSON.stringify(feedbackId)};
function send(type,payload){parent.postMessage({protocol:'ah.feedback.v1',version:'1.0.0',type:type,feedbackId:id,payload:payload},'*');}
function resize(){var b=document.body;send('ah.feedback.resize',{height:Math.ceil(b.getBoundingClientRect().bottom+parseFloat(getComputedStyle(b).marginBottom||'0'))});}
window.addEventListener('message',function(e){var m=e.data;if(!m||m.type!=='ah.feedback.init'||!m.payload)return;var p=m.payload;if(p.theme){document.documentElement.setAttribute('data-theme',p.theme);document.documentElement.setAttribute('data-ah-hosted','');}
if(p.tokens){for(var k in p.tokens){if(/^--ah-[a-z0-9-]+$/.test(k))document.documentElement.style.setProperty(k,String(p.tokens[k]));}}
if(p.font&&p.font.family&&p.font.data&&typeof FontFace==='function'&&document.fonts){try{document.fonts.add(new FontFace(p.font.family,p.font.data,{weight:p.font.weight||'normal'}));}catch(err){}}});
send('ah.feedback.ready');
window.addEventListener('load',resize);
if(typeof ResizeObserver==='function')new ResizeObserver(resize).observe(document.body);
document.getElementById('f').addEventListener('submit',function(e){e.preventDefault();var d=new FormData(e.target);
send('ah.feedback.submit',{response:{policy:d.get('p'),comment:d.get('c')||''}});});
</script></body></html>`;
  return `data:text/html;charset=utf-8,${encodeURIComponent(html)}`;
}

const STAMP = '2026-01-26T10:24:00Z';

/** Rich requests from the OAuth2 session: a custom form, a mockup choice, screenshots. */
export function richFeedbackRequests(
  sessionId: string,
  taskId = 'task-oauth2',
): FeedbackResponseItem[] {
  const base = { taskId, sessionId, status: 'pending', createdAt: STAMP, updatedAt: STAMP };
  return [
    {
      ...base,
      id: 'fb-rotation-policy',
      type: 'custom_form',
      question: 'Which refresh-token rotation policy should ship?',
      links: { self: '', content: rotationPolicyForm('fb-rotation-policy') },
    },
    {
      ...base,
      id: 'fb-signin-mockup',
      type: 'options',
      question: 'Which sign-in screen should we build?',
      options: [
        {
          id: 'a',
          label: 'Passkey first',
          description: 'The passkey button leads; the password is the fallback.',
          attachments: [
            {
              id: 'mock-a',
              type: 'image',
              src: signInMockup('a'),
              caption: 'Mockup A: passkey first',
              width: 480,
              height: 300,
            },
          ],
        },
        {
          id: 'b',
          label: 'Password first',
          description: 'As today, with the passkey below.',
          attachments: [
            {
              id: 'mock-b',
              type: 'image',
              src: signInMockup('b'),
              caption: 'Mockup B: password first',
              width: 480,
              height: 300,
            },
          ],
        },
      ],
      links: { self: '' },
    },
    {
      ...base,
      id: 'fb-dashboard-shots',
      type: 'question',
      question: 'Is the reuse alert on the token dashboard clear enough?',
      attachments: [
        {
          id: 'shot-before',
          type: 'image',
          src: dashboardShot('Tokens · before', 4, false),
          caption: 'Before: no alert',
          width: 480,
          height: 300,
        },
        {
          id: 'shot-after',
          type: 'image',
          src: dashboardShot('Tokens · after', 4, true),
          caption: 'After: the reuse alert',
          width: 480,
          height: 300,
        },
      ],
      links: { self: '' },
    },
  ] as unknown as FeedbackResponseItem[];
}

const MANY_QUESTIONS = [
  'Should the token family be revoked on the first reuse, or after two?',
  'Keep the legacy cookie for one more release?',
  'Which clock should the expiry checks trust: the database or the app server?',
  'Log the client address on a revoked family?',
  'May the rotation tests use the fake clock?',
  'Rename `refresh_tokens.family` to `lineage`?',
  'Which error code does a reused token get: 401 or 403?',
  'Run the migration online or in the maintenance window?',
  'Drop the unused `remember_me` column now?',
  'The staging database was reset at 10:05.',
  'Ship the rotation behind a flag?',
  'Who reviews the security notes: you or the security team?',
];

/**
 * `count` open questions of one session (the "too many questions" story,
 * TDP-AREQ22 amended 2026-11-19, later): mostly free-text questions, a
 * notice (`information`) among them.
 */
export function manyFeedbackRequests(
  sessionId: string,
  count = 12,
  taskId = 'task-oauth2',
): FeedbackResponseItem[] {
  return Array.from({ length: count }, (_, index) => {
    const question = MANY_QUESTIONS[index % MANY_QUESTIONS.length]!;
    return {
      id: `fb-many-${index + 1}`,
      taskId,
      sessionId,
      type: question.endsWith('.') ? 'information' : 'question',
      question,
      status: 'pending',
      createdAt: STAMP,
      updatedAt: STAMP,
      links: { self: '' },
    };
  }) as FeedbackResponseItem[];
}

/**
 * The richer agent-written questions (Agent-Feedback.md § WebUI presentation;
 * TDP-AREQ22 amended 2026-11-19, later), each backed by a feedback-kit
 * template (assets/feedback-kit/templates/, `STAND_IN_FEEDBACK_TEMPLATES`),
 * built on the kit's stylesheet and helper, and rendered in the
 * sandboxed iframe under the spec's CSP and postMessage protocol:
 * - an interactive `custom_form` that plots cost and throughput against a
 *   memory-budget slider and posts its JSON;
 * - a variant comparison: three rendered designs to choose from and annotate;
 * - a confirmation carrying a diff and a dependency diagram;
 * - a notice (`information`) with a short video.
 */
export function richQuestionExamples(
  sessionId: string,
  taskId = 'task-oauth2',
): FeedbackResponseItem[] {
  const base = { taskId, sessionId, status: 'pending', createdAt: STAMP, updatedAt: STAMP };
  // Each content directory is a feedback-kit template, at the REST route's path.
  const content = (id: string) => ({ self: '', content: feedbackContentPath(taskId, id) });
  const layout = (id: 'a' | 'b' | 'c', label: string, description: string) => ({
    id,
    label,
    description,
    attachments: [
      {
        id: `layout-${id}`,
        type: 'url',
        src: `previews/layout-${id}/index.html`,
        caption: `Layout ${id.toUpperCase()}: ${label.toLowerCase()}`,
        width: 1280,
        height: 800,
      },
    ],
  });
  return [
    {
      ...base,
      id: 'fb-memory-plot',
      type: 'custom_form',
      question: 'How much memory may the indexer use?',
      links: content('fb-memory-plot'),
    },
    {
      ...base,
      id: 'fb-layout-variants',
      type: 'options',
      question: 'Which layout should the indexer dashboard use?',
      options: [
        layout('a', 'A sidebar', 'Navigation in a dark sidebar; the numbers above the jobs.'),
        layout('b', 'A top bar', 'Navigation across the top; the jobs beside the numbers.'),
        layout('c', 'Cards', 'No navigation; every job is a card.'),
      ],
      links: content('fb-layout-variants'),
    },
    {
      ...base,
      id: 'fb-migration-confirm',
      type: 'confirmation',
      question: 'Run migration 0042 (token families) on staging?',
      attachments: [
        {
          id: 'migration-diff',
          type: 'url',
          src: 'previews/diff/index.html',
          caption: 'The diff: the new table and the reuse check',
          width: 960,
          height: 640,
        },
        {
          id: 'migration-dependencies',
          type: 'image',
          src: 'assets/dependencies.svg',
          caption: 'What depends on the new table',
          width: 960,
          height: 480,
        },
      ],
      links: content('fb-migration-confirm'),
    },
    {
      ...base,
      id: 'fb-release-demo',
      type: 'information',
      question: 'The dashboard now shows the indexing progress live.',
      attachments: [
        {
          id: 'release-demo',
          type: 'video',
          src: 'assets/demo.webm',
          caption: 'A four-second recording of the progress bar',
          width: 480,
          height: 270,
        },
      ],
      links: content('fb-release-demo'),
    },
  ] as unknown as FeedbackResponseItem[];
}

/** The Manager's session in the stand-in task (`agentsTaskDetailsFixture`). */
export const STAND_IN_MANAGER_SESSION = 'mgr-1';

/**
 * A Manager's reframed question and the original it stands for
 * (specs/WebUI-Task-Details-Page.md TDP-AREQ26; specs/Manager-Agent.md
 * FM-AREQ55): the implementation agent asked where to keep refresh tokens; the
 * Manager's fork found the specs silent on it and asks the operator in the
 * specs' terms, each option's implications in its description. The original
 * stays open (the Manager owns it) and its row says "Reframed by the Manager".
 */
export function reframedQuestionExamples(
  sessionId: string,
  managerSessionId = STAND_IN_MANAGER_SESSION,
  taskId = 'task-oauth2',
): FeedbackResponseItem[] {
  const original: FeedbackResponseItem = {
    id: 'fb-original-token-store',
    taskId,
    sessionId,
    type: 'options',
    question: 'Should I store the refresh tokens in Postgres or in Redis?',
    options: [
      { id: 'postgres', label: 'Postgres' },
      { id: 'redis', label: 'Redis' },
    ],
    status: 'pending',
    createdAt: STAMP,
    updatedAt: STAMP,
    links: { self: '', respond: '' },
  };
  const reframed: FeedbackResponseItem = {
    id: 'fb-reframed-token-store',
    taskId,
    sessionId: managerSessionId,
    type: 'options',
    question:
      'specs/Auth.md § Token storage settles the access tokens but not the refresh tokens: must a refresh token survive a cache flush?',
    options: [
      {
        id: 'durable',
        label: 'Durable (Postgres)',
        description:
          'Refresh tokens survive restarts and flushes; adds a table and a schema change (AUTH-AREQ7). Reversible later. Recommended: the spec already requires sign-ins to last 30 days.',
      },
      {
        id: 'cache',
        label: 'Cache only (Redis)',
        description:
          'A flush signs every user out; no schema change. Commits the product to short sessions.',
      },
    ],
    status: 'pending',
    createdAt: '2026-01-26T10:31:00Z',
    updatedAt: '2026-01-26T10:31:00Z',
    links: { self: '', respond: '' },
    reframes: {
      inboxItemId: 'inbox-token-store',
      sessionId,
      requestId: original.id,
    },
  };
  return [original, reframed];
}

/**
 * A question the Manager passed on with a proposal (FM-AREQ55 "Pass on"): it
 * is about the asking session's own context, so the Manager left it to the
 * operator with a one-line note and a draft answer (**Send draft**).
 */
export function passedOnQuestionExample(
  sessionId: string,
  taskId = 'task-oauth2',
): FeedbackResponseItem {
  return {
    id: 'fb-passed-on-port',
    taskId,
    sessionId,
    type: 'question',
    question: 'The dev server on 3000 is taken by something else here. Which port should I use?',
    status: 'pending',
    createdAt: STAMP,
    updatedAt: STAMP,
    links: { self: '', respond: '' },
  };
}

/**
 * Related options (specs/Agent-Feedback.md § "Related options"): one
 * `options` request asking several questions whose options require choices in
 * other questions. `tree` is a two-question tree with a follow-up question one
 * level deeper; `matrix` is two questions in which every option of the second
 * requires options of the first, so they are drawn as a grid with the cells
 * that cannot be chosen greyed out.
 */
export function relatedOptionsExample(
  kind: 'tree' | 'matrix',
  sessionId: string,
  taskId = 'task-oauth2',
): FeedbackResponseItem {
  const common = {
    taskId,
    sessionId,
    type: 'options' as const,
    status: 'pending' as const,
    createdAt: STAMP,
    updatedAt: STAMP,
    links: { self: '', respond: '' },
  };
  if (kind === 'tree') {
    return {
      ...common,
      id: 'fb-related-tree',
      question: 'Where does the retry budget apply?',
      questions: [
        {
          header: 'Scope',
          question: 'Where does the retry budget apply?',
          options: [
            {
              label: 'Per run',
              description: 'No spec change; each run carries its own budget in its RunSpec.',
            },
            {
              label: 'Fleet-wide',
              description: 'Adds an FM-AREQ; the hub keeps one budget for every run.',
            },
          ],
        },
        {
          header: 'Store',
          question: 'Where is the budget kept?',
          options: [
            {
              label: 'In the RunSpec',
              description: 'Travels with the run; nothing new on the hub.',
              requires: 'Scope: Per run',
            },
            {
              label: 'On the hub',
              description: 'One table on the hub; runs read it at start.',
              requires: 'Scope: Fleet-wide',
            },
          ],
        },
        {
          header: 'Reset',
          question: 'When does the hub budget reset?',
          options: [
            { label: 'Daily', requires: 'Store: On the hub' },
            { label: 'Never', requires: 'Store: On the hub' },
          ],
        },
      ],
    };
  }
  return {
    ...common,
    id: 'fb-related-matrix',
    question: 'Which database and which deployment?',
    questions: [
      {
        header: 'Database',
        question: 'Which database stores the sessions?',
        options: [
          { label: 'SQLite', description: 'One file; no server to run.' },
          { label: 'Postgres', description: 'A server; shared by every hub.' },
          { label: 'Redis', description: 'In memory; a flush signs everyone out.' },
        ],
      },
      {
        header: 'Deploy',
        question: 'Where does it run?',
        options: [
          { label: 'On the laptop', requires: ['Database: SQLite', 'Database: Redis'] },
          { label: 'On the hub', requires: ['Database: Postgres', 'Database: Redis'] },
          { label: 'Managed cloud', requires: 'Database: Postgres' },
        ],
      },
    ],
  };
}

/** The spec file the reframed question with links cites, as a diff the fixture holds. */
export const CITED_SPEC_PATH = 'specs/Auth.md';
export const CITED_SPEC_DIFF = [
  `diff --git a/${CITED_SPEC_PATH} b/${CITED_SPEC_PATH}`,
  `--- a/${CITED_SPEC_PATH}`,
  `+++ b/${CITED_SPEC_PATH}`,
  '@@ -10,3 +10,5 @@',
  ' ## Token storage',
  '+Access tokens live in Redis with a 15-minute lifetime.',
  '+Refresh tokens: not settled (AUTH-AREQ7).',
].join('\n');

/**
 * A Manager's reframed question whose option descriptions carry links and
 * citations (specs/Agent-Feedback.md § "Related options": "Each option's
 * description and its links show beside it"): a path to a spec the session's
 * workspace holds, a path it does not, and a web page.
 *
 * Stand-in note: the links resolve through the page's real terminal-link
 * resolver, whose network lookups are answered by the task-details stand-in
 * (`stand-ins/task-details.ts`, `resolveSessionPath`), a mock that matches a
 * token against the fixture's own files. The story's fixture therefore adds
 * {@link CITED_SPEC_PATH} to its files, and `docs/sessions-ttl.md`, which no
 * file matches, stays plain text.
 */
export function reframedQuestionWithLinksExample(
  sessionId: string,
  managerSessionId = STAND_IN_MANAGER_SESSION,
  taskId = 'task-oauth2',
): FeedbackResponseItem[] {
  const [original, reframed] = reframedQuestionExamples(sessionId, managerSessionId, taskId);
  return [
    original!,
    {
      ...reframed!,
      options: [
        {
          id: 'durable',
          label: 'Durable (Postgres)',
          description: `Refresh tokens survive restarts; ${CITED_SPEC_PATH}:12 asks for 30-day sign-ins. See https://datatracker.ietf.org/doc/html/rfc6749#section-1.5 for refresh tokens.`,
        },
        {
          id: 'cache',
          label: 'Cache only (Redis)',
          description: 'A flush signs every user out; docs/sessions-ttl.md would have to say so.',
        },
      ],
    },
  ];
}
