/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Static ChatGPT page fixtures for the answer reader (`chatgpt/answer-dom.ts`)
 * and the adapter's submit flow.
 *
 * The markup reproduces the structure of a live chatgpt.com conversation
 * holding a ChatGPT Pro ("deep think") answer, captured in October 2026: turn
 * containers keyed `data-turn-key`, the `data-chatgpt-search-unit-key` units,
 * the "Worked for …" reasoning block outside the answer unit, the hidden
 * "ChatGPT said:" heading, the `MarkdownRoot-*` answer root with
 * `data-markdown-text-style`, `data-markdown-copy` hints, file and web
 * citation chips, code blocks with their action bar, wrapped tables, and the
 * turn action bar with separate "Copy message" (user) and "Copy" (answer)
 * buttons. Class names keep the live page's shape; the content is invented.
 * KaTeX markup follows https://katex.org (MathML annotation + aria-hidden HTML).
 */

/** A file-citation chip as ChatGPT renders one for a pasted attachment. */
export function fileChip(ref: number, counter = 9): string {
  return (
    `<span class="contents" data-chatgpt-copy-reference="${ref}" data-markdown-copy="contents">` +
    `<span class="inline-flex items-center gap-1"><span data-state="closed" class="contents">` +
    `<span class="ms-1 inline-flex" data-search-result-target="">` +
    `<button class="group" aria-label="Open preview of Pasted text(${counter}).txt" data-testid="chatgpt-library-file-citation" type="button">` +
    `<span style="display:inline-block;width:16px"><svg aria-hidden="true" width="16" height="16"><path d="M0 0h16v16H0z"></path></svg></span>` +
    `<span class="max-w-full truncate">Pasted text</span><span>(${counter})</span>` +
    `</button></span></span></span></span>`
  );
}

/** A web-citation chip: a link labelled with the source's site name. */
export function webChip(ref: number, site: string, url: string): string {
  return (
    `<span class="contents" data-chatgpt-copy-reference="${ref}" data-markdown-copy="contents">` +
    `<span data-state="closed" class="contents"><span class="ms-1 inline-flex" data-search-result-target="">` +
    `<a data-testid="chatgpt-citation" aria-label="${site}, ${url}" href="${url}" rel="noopener noreferrer" target="_blank">` +
    `<span class="relative flex"><span class="flex min-w-0"><span class="icon"><img alt="" src="data:image/gif;base64,R0lGODlhAQABAAAAACw="></span>` +
    `<span class="max-w-[15ch] truncate">${site}</span></span></span></a></span></span></span>`
  );
}

const ACTION_BUTTON_CLASS = 'no-drag cursor-interaction items-center select-none';

function codeBlock(label: string, source: string): string {
  return (
    `<div><div data-code-block="true" data-markdown-copy="code-block" data-theme="light" class="relative Root-iW7ipz CodeBlock-zu1QM3">` +
    `<div data-markdown-copy="exclude" contenteditable="false" class="flex items-center ActionBar-KWWAct StickyActionBar-RZfVQh">` +
    `<svg aria-hidden="true" width="20" height="20"></svg><div class="min-w-0 flex-1 truncate">${label}</div>` +
    `<div class="ms-auto flex items-center"><div data-code-block-controls="true" role="presentation">` +
    `<span data-state="closed" class="contents"><button type="button" class="${ACTION_BUTTON_CLASS}" aria-label="Enable word wrap" aria-pressed="false"></button></span>` +
    `<span data-state="closed" class="contents"><button type="button" class="${ACTION_BUTTON_CLASS}" aria-label="Copy code"></button></span>` +
    `</div></div></div>` +
    `<div data-code-block-source="true" class="Source-kILllF whitespace-pre" dir="ltr"><code class="whitespace-pre! block CodeContent-ybJ8Tl"><span>${source}</span></code></div>` +
    `</div></div>`
  );
}

function table(head: string[], rows: string[][]): string {
  const th = head.map(h => `<th class="TableCell-x"><span>${h}</span></th>`).join('');
  const tr = rows
    .map(r => `<tr>${r.map(c => `<td class="TableCell-x">${c}</td>`).join('')}</tr>`)
    .join('');
  return (
    `<div class="TableContainer-UfIOz_" data-markdown-table="true" data-wide-block="" tabindex="-1">` +
    `<div class="TableScroller-ZhMTLB" data-horizontal-scroll="true"><div class="TableWrapper-i1mUIE">` +
    `<table class="Table-LqdUhs" dir="auto"><thead><tr>${th}</tr></thead><tbody class="TableBody-A5sMNL">${tr}</tbody></table>` +
    `</div></div>` +
    `<div class="data-[visible=true]:pointer-events-auto" data-block-actions="true" data-markdown-copy="exclude">` +
    `<span data-state="closed" class="contents"><button type="button" aria-label="Copy table"></button></span>` +
    `<span data-state="closed" class="contents"><button type="button" aria-label="Expand table" aria-expanded="false"></button></span>` +
    `</div></div>`
  );
}

function katexInline(tex: string, glyphs: string): string {
  return (
    `<span class="katex"><span class="katex-mathml"><math xmlns="http://www.w3.org/1998/Math/MathML"><semantics>` +
    `<mrow><mi>x</mi></mrow><annotation encoding="application/x-tex">${tex}</annotation></semantics></math></span>` +
    `<span class="katex-html" aria-hidden="true"><span class="base"><span class="mord mathnormal">${glyphs}</span></span></span></span>`
  );
}

function katexDisplay(tex: string, glyphs: string): string {
  return `<span class="katex-display">${katexInline(tex, glyphs)}</span>`;
}

/** The inner HTML of the deep-think answer's Markdown root. */
export const DEEP_ANSWER_HTML = [
  `<h1 class="Heading-Ro3lZr" dir="auto"><span>Overall assessment</span></h1>`,
  `<p class="Paragraph-kKnbIo" dir="auto"><strong><span>Yes. The design is sound, with two gaps.</span></strong></p>`,
  `<p class="Paragraph-kKnbIo" dir="auto"><span>The gate reports</span><strong><span> 25 passed steps</span></strong><span>, as the bundle states.</span>${fileChip(0)}<span></span>${fileChip(1)}</p>`,
  `<p class="Paragraph-kKnbIo" dir="auto"><span>Replication waits for </span><span data-markdown-copy="inline-code" class="InlineCode-Cddi3Y" dir="ltr">ANY 1</span><span> standby, not a named one.</span>${webChip(2, 'Example Docs', 'https://docs.example.org/replication')}</p>`,
  table(
    ['Question', 'Assessment'],
    [
      [
        '<span>Is the architecture appropriate?</span>',
        '<strong><span>Generally yes.</span></strong>',
      ],
      ['<span>Pipes | in cells</span>', '<span>escaped</span>'],
    ],
  ),
  `<h2 class="Heading-Ro3lZr" dir="auto"><span>1. Privacy contradiction</span></h2>`,
  `<p class="Paragraph-kKnbIo" dir="auto"><span>The planned columns include:</span></p>`,
  codeBlock('Plain text', 'payload_ciphertext\npayload_nonce'),
  codeBlock('SQL', 'SELECT 1\nFROM t;'),
  `<ul class="List-kOVW5V UnorderedList-nqKD7g" dir="auto"><li class="ListItem-ncLgmg"><span>what an earlier implementation did;</span></li><li class="ListItem-ncLgmg"><span>what current clients must do;</span><ul class="List-kOVW5V"><li class="ListItem-ncLgmg"><span>nested detail</span></li></ul></li></ul>`,
  `<ol class="List-kOVW5V OrderedList-XsMUSX" dir="auto" start="3"><li class="ListItem-ncLgmg"><span data-markdown-copy="inline-code" class="InlineCode-Cddi3Y" dir="ltr">standby_current</span><span> falls behind.</span></li><li class="ListItem-ncLgmg"><span>The primary fails.</span></li></ol>`,
  `<blockquote><p class="Paragraph-kKnbIo"><span>A quoted requirement.</span></p></blockquote>`,
  `<p class="Paragraph-kKnbIo" dir="auto"><span>The proration is </span>${katexInline('\\tfrac{1}{2}P', '21​P')}<span> per seat.</span></p>`,
  katexDisplay('P(150) = 1400', 'P(150)=1400'),
  `<hr>`,
  `<h2 class="Heading-Ro3lZr" dir="auto"><span>Bottom line</span></h2>`,
  // The answer ends with a file citation: the old extractor returned "(9)" here.
  `<p class="Paragraph-kKnbIo" dir="auto"><span>Fix the contradictions first.</span>${fileChip(3)}</p>`,
].join('');

/** The Markdown {@link DEEP_ANSWER_HTML} must convert to. */
export const DEEP_ANSWER_MARKDOWN = [
  '# Overall assessment',
  '',
  '**Yes. The design is sound, with two gaps.**',
  '',
  'The gate reports **25 passed steps**, as the bundle states.',
  '',
  'Replication waits for `ANY 1` standby, not a named one. [Example Docs](https://docs.example.org/replication)',
  '',
  '| Question | Assessment |',
  '|---|---|',
  '| Is the architecture appropriate? | **Generally yes.** |',
  '| Pipes \\| in cells | escaped |',
  '',
  '## 1. Privacy contradiction',
  '',
  'The planned columns include:',
  '',
  '```text',
  'payload_ciphertext',
  'payload_nonce',
  '```',
  '',
  '```sql',
  'SELECT 1',
  'FROM t;',
  '```',
  '',
  '- what an earlier implementation did;',
  '- what current clients must do;',
  '  - nested detail',
  '',
  '3. `standby_current` falls behind.',
  '4. The primary fails.',
  '',
  '> A quoted requirement.',
  '',
  'The proration is $\\tfrac{1}{2}P$ per seat.',
  '',
  '$$',
  'P(150) = 1400',
  '$$',
  '',
  '---',
  '',
  '## Bottom line',
  '',
  'Fix the contradictions first.',
].join('\n');

/** One conversation turn (user prompt + optional reasoning block + answer). */
export function conversationTurn(options: {
  index: number;
  prompt: string;
  answerHtml: string;
  worked?: string;
}): string {
  const { index, prompt, answerHtml, worked } = options;
  return (
    `<div class="" data-turn-wrapper="${index}"><div data-turn-key="turn-${index}">` +
    `<div data-content-search-turn-key="fallback-turn-${index}">` +
    `<div class="flex flex-col gap-1.5"><div class="group flex flex-col" data-talvt-turn-state="complete">` +
    `<div class="flex flex-col gap-3">` +
    `<div class="block-BQZwFn"><div data-content-search-unit-key="fallback-turn-${index}:0:user" data-chatgpt-search-unit-key="fallback-turn-${index}:0:user">` +
    `<h4 class="sr-only" data-conversation-role="user">You said:</h4><div class="whitespace-pre-wrap">${prompt}</div>` +
    `<div class="flex"><button type="button" aria-label="Copy message" data-role="copy-user"></button></div></div></div>` +
    (worked
      ? `<div class="block-BQZwFn"><button type="button" class="worked">${worked}</button></div>`
      : '') +
    `<div class="block-BQZwFn"><div data-content-search-unit-key="fallback-turn-${index}:2:assistant" data-chatgpt-search-unit-key="fallback-turn-${index}:2:assistant" data-chatgpt-search-message-ids="m-${index}">` +
    `<h4 class="sr-only" data-conversation-role="assistant" tabindex="-1">ChatGPT said:</h4>` +
    `<div><div data-chatgpt-selection-message-id="m-${index}">` +
    `<div dir="auto" data-markdown-text-style="assistant-message" class="MarkdownRoot-rZKhxa">${answerHtml}</div>` +
    `</div></div></div></div>` +
    `</div>` +
    `<div class="mt-1.5 flex turn-action-controls"><button type="button" aria-label="Copy" data-role="copy-answer" data-turn="${index}"></button>` +
    `<button type="button" aria-label="Read aloud"></button></div>` +
    `</div></div></div></div></div>`
  );
}

/**
 * A stand-in for ChatGPT's copy serializer: on a "Copy" click it writes the
 * answer's text to the clipboard, honouring `data-markdown-copy="exclude"`
 * like the real one, prefixed so tests can tell copy output from the DOM
 * conversion. `mode` selects how it writes: the async Clipboard API, a
 * `copy` event (the `execCommand` path), or nothing.
 */
export function fakeCopySerializerScript(mode: 'write' | 'writeText' | 'event' | 'none'): string {
  return `<script>
document.addEventListener('click', async (e) => {
  const button = e.target.closest('button[data-role="copy-answer"]');
  if (!button) return;
  const turn = button.closest('[data-turn-key]');
  const root = turn.querySelector('[data-markdown-text-style="assistant-message"]').cloneNode(true);
  root.querySelectorAll('[data-markdown-copy="exclude"]').forEach(n => n.remove());
  const text = 'COPIED(' + button.dataset.turn + '): ' + root.textContent.replace(/\\s+/g, ' ').trim();
  const mode = ${JSON.stringify(mode)};
  if (mode === 'write') {
    await navigator.clipboard.write([new ClipboardItem({ 'text/plain': new Blob([text], { type: 'text/plain' }), 'text/html': new Blob(['<p>x</p>'], { type: 'text/html' }) })]);
  } else if (mode === 'writeText') {
    await navigator.clipboard.writeText(text);
  } else if (mode === 'event') {
    const onCopy = (ev) => { ev.clipboardData.setData('text/plain', text); ev.preventDefault(); };
    document.addEventListener('copy', onCopy, { once: true });
    document.dispatchEvent(new ClipboardEvent('copy', { clipboardData: new DataTransfer(), bubbles: true }));
  }
});
</script>`;
}

/** A full conversation page with the given turns. */
export function conversationPage(turns: string[], extraHead = ''): string {
  return (
    `<!doctype html><html><head><meta charset="utf-8">${extraHead}</head><body><main>` +
    `<div id="thread">${turns.join('')}</div>` +
    `<div id="composer"><div contenteditable="true" role="textbox" aria-label="Ask ChatGPT" class="ProseMirror"></div></div>` +
    `</main></body></html>`
  );
}

/** Options for {@link interactiveChatPage}. */
export interface InteractiveChatPageOptions {
  /** Answer HTML the page renders for the next prompt. */
  answerHtml: string;
  /** Conversation turns already on the page (a continued conversation). */
  priorTurns?: string[];
  /** Insert the composer only after this many milliseconds. */
  composerDelayMs?: number;
  /** Busy-wait this long on every keydown in the composer (a loaded page). */
  slowKeydownMs?: number;
  /** Install the fake copy serializer in this mode (none when absent). */
  copyMode?: 'write' | 'writeText' | 'event' | 'none';
  /** How long the stop button stays visible after sending. */
  streamMs?: number;
  /**
   * Render the answer turn this long after sending (default: 200 ms, or half
   * of `streamMs` when shorter), and keep the stop button hidden meanwhile. A
   * long delay models a service that never answers.
   */
  answerDelayMs?: number;
  /** Ignore clicks on the send button for this long (an attachment uploading). */
  sendDisabledMs?: number;
  /**
   * Give the composer a hidden `<input type="file">` (the "Add photos & files"
   * control), taking several files or one per change event. Each file it
   * receives shows as an attachment chip with its name, and is recorded on
   * `window.__files` as `{ name, size, sha256 }` of the bytes received.
   */
  fileInput?: 'multiple' | 'single';
  /** Files the page accepts but never shows a chip for (a refused type). */
  hiddenFileNames?: string[];
}

/**
 * A conversation page that accepts one prompt like chatgpt.com does: a
 * contenteditable composer, a large paste turned into an attachment chip, a
 * send button, a stop button while "generating", then a new answer turn.
 * What was sent is recorded on `window.__sent` as `{ prompt, attached }`.
 */
export function interactiveChatPage(options: InteractiveChatPageOptions): string {
  const prior = options.priorTurns ?? [];
  const nextTurn = conversationTurn({
    index: prior.length,
    prompt: '__PROMPT__',
    answerHtml: options.answerHtml,
  });
  const script = `<script>
(() => {
  const NEXT_TURN = ${JSON.stringify(nextTurn)};
  const SLOW_KEYDOWN_MS = ${options.slowKeydownMs ?? 0};
  const STREAM_MS = ${options.streamMs ?? 600};
  const ANSWER_DELAY_MS = ${options.answerDelayMs ?? -1};
  const SEND_ENABLED_AT = Date.now() + ${options.sendDisabledMs ?? 0};
  window.__sendClicks = 0;
  window.__attached = 0;
  window.__files = [];
  const FILE_INPUT = ${JSON.stringify(options.fileInput ?? null)};
  const HIDDEN_FILES = ${JSON.stringify(options.hiddenFileNames ?? [])};
  const hex = buffer =>
    Array.from(new Uint8Array(buffer)).map(b => b.toString(16).padStart(2, '0')).join('');
  const install = () => {
    const slot = document.getElementById('composer');
    slot.innerHTML =
      (FILE_INPUT
        ? '<input type="file" id="upload-files" style="display:none"' +
          (FILE_INPUT === 'multiple' ? ' multiple' : '') +
          '>'
        : '') +
      '<div id="attachments"></div>' +
      '<div contenteditable="true" role="textbox" aria-label="Ask ChatGPT" class="ProseMirror" style="min-height:24px;border:1px solid #ccc"></div>' +
      '<button data-testid="send-button" aria-label="Send">Send</button>' +
      '<button data-testid="stop-button" aria-label="Stop" style="display:none">Stop</button>';
    const box = slot.querySelector('[role="textbox"]');
    const files = slot.querySelector('input[type="file"]');
    if (files) {
      files.addEventListener('change', async () => {
        for (const file of Array.from(files.files)) {
          const digest = await crypto.subtle.digest('SHA-256', await file.arrayBuffer());
          window.__files.push({ name: file.name, size: file.size, sha256: hex(digest) });
          if (HIDDEN_FILES.includes(file.name)) continue;
          const chip = document.createElement('div');
          chip.setAttribute('data-testid', 'composer-attachment');
          const label = document.createElement('span');
          label.textContent = file.name;
          chip.appendChild(label);
          document.getElementById('attachments').appendChild(chip);
        }
      });
    }
    box.addEventListener('keydown', () => {
      const until = Date.now() + SLOW_KEYDOWN_MS;
      while (Date.now() < until) { /* a page busy processing an attachment */ }
    });
    box.addEventListener('paste', (e) => {
      const text = e.clipboardData && e.clipboardData.getData('text/plain');
      if (text && text.length > 5000) {
        e.preventDefault();
        window.__attached = text.length;
        document.getElementById('attachments').innerHTML =
          '<div data-testid="composer-attachment">Pasted text<button aria-label="Remove pasted text attachment">x</button></div>';
      }
    });
    slot.querySelector('[data-testid="send-button"]').addEventListener('click', () => {
      window.__sendClicks += 1;
      if (Date.now() < SEND_ENABLED_AT) return;
      const prompt = (box.innerText || box.textContent || '').trim();
      if (!prompt) return;
      window.__sent = {
        prompt,
        attached: window.__attached,
        files: window.__files.map(f => f.name),
      };
      box.textContent = '';
      document.getElementById('attachments').innerHTML = '';
      const stop = slot.querySelector('[data-testid="stop-button"]');
      const appendTurn = () => {
        const holder = document.createElement('div');
        holder.innerHTML = NEXT_TURN;
        const turn = holder.firstElementChild;
        turn.querySelector('.whitespace-pre-wrap').textContent = prompt;
        document.getElementById('thread').appendChild(turn);
      };
      if (ANSWER_DELAY_MS >= 0) {
        setTimeout(appendTurn, ANSWER_DELAY_MS);
        return;
      }
      stop.style.display = 'block';
      setTimeout(appendTurn, Math.min(200, STREAM_MS / 2));
      setTimeout(() => { stop.style.display = 'none'; }, STREAM_MS);
    });
  };
  const delay = ${options.composerDelayMs ?? 0};
  if (delay > 0) setTimeout(install, delay); else install();
})();
</script>`;
  const copy = options.copyMode ? fakeCopySerializerScript(options.copyMode) : '';
  return (
    `<!doctype html><html><head><meta charset="utf-8">${copy}</head><body><main>` +
    `<div id="thread">${prior.join('')}</div><div id="composer"></div>` +
    `</main>${script}</body></html>`
  );
}
