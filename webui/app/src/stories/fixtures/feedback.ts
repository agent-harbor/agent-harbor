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

/** The agent's own form: a mockup, a table and a choice, answering by postMessage. */
function rotationPolicyForm(feedbackId: string): string {
  const html = `<!doctype html><html><head><meta charset="utf-8"><style>
body{font:14px system-ui,sans-serif;margin:0;padding:16px;color:#0f172a;background:#fff}
h2{font-size:16px;margin:0 0 8px}table{border-collapse:collapse;width:100%;margin:12px 0}
td,th{border:1px solid #cbd5e1;padding:6px 8px;text-align:left;font-size:13px}th{background:#f1f5f9}
label{display:block;margin:6px 0}button{margin-top:10px;background:#0891b2;color:#fff;border:0;border-radius:4px;padding:6px 14px;font-size:13px;cursor:pointer}
.mock{border:1px solid #e2e8f0;border-radius:8px;padding:10px;background:#f8fafc}
.bar{height:10px;border-radius:5px;background:#e2e8f0;margin:6px 0}.bar i{display:block;height:100%;border-radius:5px;background:#0891b2}
</style></head><body>
<h2>Refresh-token rotation policy</h2>
<div class="mock"><b>Session list (mockup)</b><div>alice@example.com · rotated 2 min ago</div><div class="bar"><i style="width:70%"></i></div><div>bob@example.com · rotated 40 min ago</div><div class="bar"><i style="width:20%"></i></div></div>
<table><tr><th>Policy</th><th>Grace window</th><th>Reuse detection</th><th>Cost</th></tr>
<tr><td>Strict</td><td>0 s</td><td>Revoke the family</td><td>More sign-ins</td></tr>
<tr><td>Lenient</td><td>30 s</td><td>Revoke the family</td><td>Races tolerated</td></tr>
<tr><td>Legacy</td><td>none</td><td>None</td><td>Stolen tokens live on</td></tr></table>
<form id="f"><label><input type="radio" name="p" value="strict"> Strict</label>
<label><input type="radio" name="p" value="lenient" checked> Lenient (30 s)</label>
<label><input type="radio" name="p" value="legacy"> Legacy</label>
<label>Comment <input name="c" style="width:60%"></label>
<button type="submit">Send the policy</button></form>
<script>
var id=${JSON.stringify(feedbackId)};
function send(type,payload){parent.postMessage({protocol:'ah.feedback.v1',version:'1.0.0',type:type,feedbackId:id,payload:payload},'*');}
send('ah.feedback.ready');
send('ah.feedback.resize',{height:document.documentElement.scrollHeight+8});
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
