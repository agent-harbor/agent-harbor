#!/usr/bin/env node
/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Checks the sandboxing pages of docs.agent-harbor.com against the code they
 * document, so a page cannot name a flag, configuration key or environment
 * variable that the `ah` binary on this tree does not have.
 *
 * What it reads from the code (never from a hand-kept list):
 *
 * - The clap definitions in `crates/ah-cli/src`: the `ah sandbox` argument
 *   struct (`SandboxRunArgs` and the groups it flattens), the direct-launcher
 *   struct (the `define_agent_launcher!` body and `CommonAgentFlags`), and the
 *   global `Cli` flags. A flag is `#[arg(long = "...")]`, a bare
 *   `#[arg(long)]` on a field (its kebab-cased name), or an `alias`.
 *   Hidden flags (`hide = true`) are internal and may not be documented,
 *   except the native sandbox-bypass flags the launchers accept on purpose.
 * - The `[sandbox]` and `[sandbox.limits]` keys: the serde (kebab-case)
 *   field names of `SandboxConfig` and `SandboxLimits`.
 * - The `[sandbox-profiles.<name>]` keys: the key arms of `parse_setting` in
 *   `crates/ah-config-types/src/sandbox_profiles.rs`.
 * - The `[network]` keys: the field names of `NetworkAccessConfig`.
 * - The `AH_SANDBOX_*` variables: every such string literal in `ah-cli`.
 *
 * What it checks in each page:
 *
 * 1. Every `ah sandbox`, `ah claude`, `ah codex` and `ah goose` command in a
 *    code block uses only flags that command defines (arguments after a lone
 *    `--` belong to the sandboxed command or the agent and are not checked).
 * 2. No code block uses a deprecated selection alias (`--sandbox-type`,
 *    `ah sandbox --type`): the docs show the current spelling.
 * 3. Every `--flag` named in inline code anywhere on the page exists on some
 *    `ah` command, or is one of the third-party agent flags listed in
 *    `THIRD_PARTY_AGENT_FLAGS`.
 * 4. Every key of a `[sandbox]`, `[sandbox.limits]`,
 *    `[sandbox-profiles.<name>]` or `[network]` table in a TOML block exists.
 *    A TOML block with any other table fails, so a new table is checked
 *    deliberately rather than skipped.
 * 5. Every `AH_SANDBOX_*` variable named on the page exists.
 * 6. No page links to or names internal material (`specs/`, `milestones/`,
 *    `.milestones.org`, the private pm repository), per the public-docs
 *    policy.
 *
 * Usage: node scripts/verify-docs-sandbox-reference.mjs [PAGE.mdx ...]
 * With no arguments it checks `DEFAULT_PAGES`. It exits 1 and lists every
 * finding when a page fails, 0 otherwise.
 */

import { readFile, readdir } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
export const repoRoot = path.resolve(scriptDir, '..');
const docsApp = path.join(repoRoot, 'apps/docs.agent-harbor.com/app');

/** The sandboxing pages this checker owns, relative to the docs `app/` dir. */
export const DEFAULT_PAGES = [
  'features/sandboxing/page.mdx',
  'features/sandboxing/threat-model/page.mdx',
  'cli/commands/sandbox/page.mdx',
  'guides/sandboxed-agents/page.mdx',
  'guides/sandboxed-agents/claude-code/page.mdx',
  'guides/sandboxed-agents/codex/page.mdx',
  'guides/sandboxed-agents/goose/page.mdx',
  'guides/troubleshooting/sandboxing/page.mdx',
  // The launcher pages document the same selection and override flags.
  'cli/commands/agent-start/page.mdx',
  'cli/commands/claude/page.mdx',
  'cli/commands/codex/page.mdx',
  // Overview pages that summarise the sandbox's guarantees.
  'features/page.mdx',
  'project/page.mdx',
];

/**
 * Flags of the third-party agents (not of `ah`) that the guides name in
 * prose, each with the agent whose own CLI defines it. Arguments after `--`
 * in a code block are never checked; this list covers inline mentions only.
 */
export const THIRD_PARTY_AGENT_FLAGS = new Map([
  // Codex CLI: run without approval prompts inside Codex's own sandbox.
  ['--full-auto', 'codex'],
  // Claude Code: its permission mode (`bypassPermissions` turns prompts off).
  ['--permission-mode', 'claude'],
]);

/**
 * Programs other than `ah` that the pages show command lines of: the agents,
 * and the container, VM and systemd tools the troubleshooting recipes use. An
 * inline span that starts with one of these (`claude --version`) is that
 * program's command line, so its flags are not checked against `ah`.
 */
export const THIRD_PARTY_PROGRAMS = new Set([
  'claude',
  'codex',
  'goose',
  'podman',
  'docker',
  'qemu-system-x86_64',
  'systemd-run',
]);

/** Deprecated selection spellings the pages must not teach. */
const DEPRECATED_IN_EXAMPLES = [
  { pattern: /--sandbox-type\b/, replacement: '--sandbox-profile <NAME>' },
  { pattern: /\bah sandbox\b[^\n]*\s--type\b/, replacement: '--sandbox-profile <NAME>' },
];

/** Internal material a public page must never reference. */
const FORBIDDEN_REFERENCES = [
  /\bspecs\//,
  /\bmilestones\//,
  /\.milestones\.org\b/,
  /agent-harbor-pm\b/,
];

/**
 * Security claims the code does not back, each with the reason. A public page
 * that makes one of them promises more isolation than the sandbox gives, so
 * the check refuses it. Each pattern matches the wording the pages once used
 * (across a line break, where prose wraps); the tests hold one negative
 * control per entry. Re-check an entry against the code before relaxing it.
 */
export const FORBIDDEN_CLAIMS = [
  {
    pattern: /(?<!--)\bseccomp\b/i,
    why: 'no launch path installs a seccomp filter; only the --seccomp compatibility flag may be named',
  },
  {
    pattern: /\bAppContainer\b/,
    why: 'the Windows sandbox is Detours hooks plus a session Job Object; no AppContainer mode can be selected',
  },
  {
    pattern: /\bBoth\s+hide\s+the\s+credential/i,
    why: 'macOS agent launches and every Windows launch hide no credential directory',
  },
  {
    pattern: /\bapply\s+the\s+filesystem\s+modes\b/i,
    why: 'the static and dynamic modes take effect on Linux only',
  },
  {
    pattern:
      /\|\s*(?:Hidden credential paths|`static` and `dynamic` modes)\s*\|\s*Yes\s*\|\s*Yes\b/,
    why: 'macOS and Windows do not hide credential paths or apply the modes as Linux does',
  },
  {
    pattern: /\btheir\s+own\s+loopback\s+only\b/i,
    why: 'on Windows the sandbox reaches every port of the host loopback, and DNS',
  },
  {
    pattern: /\bcannot\s+enforce\s+is\s+refused\b|\bnever\s+ignored\b/i,
    why: 'off Linux only five settings are refused; the others are accepted without effect',
  },
  {
    pattern: /(?<!`static`\s+mode\s+)\b(?:the|its)\s+cgroup\s+filesystem\s+is\s+read-only/i,
    why: "only static mode seals the cgroup filesystem; in dynamic mode it keeps the user's permissions",
  },
  {
    pattern: /`ah sandbox`\s+keeps\s+the\s+host's\s+`\/dev`/,
    why: 'agent launches keep the host /dev too, so /dev/kvm is reachable on both paths',
  },
  {
    pattern: /\bRootless\s+Podman\s+inside\s+the\s+sandbox\b/i,
    why: 'agent launches hide /dev/fuse; rootless Podman works under ah sandbox only',
  },
  {
    pattern: /\bshared\s+by\s+weight\b|\bdefault\s+weight\b/i,
    why: 'the sandbox never writes cpu.weight',
  },
  {
    pattern: /\bAgent\s+Harbor's\s+configuration\s+is\s+read-only\b/i,
    why: 'only the user configuration is read-only; the repository configuration stays writable',
  },
  {
    pattern: /\broot-run\s+(?:Podman|container)\b/i,
    why: 'the sandbox hides the Docker sockets only, not other daemons',
  },
  {
    pattern: /\bdynamic\s+mode\b[^|\n]*\bsets\s+it\b/i,
    why: 'no mode installs a seccomp filter',
  },
  {
    pattern: /\bacross\s+Linux,\s+macOS,?\s+and\s+Windows\s+where\s+they\s+cannot\b/i,
    why: 'the macOS and Windows sandboxes hide less than Linux; a guarantee must name its platform',
  },
  {
    pattern: /\bHost\s+filesystem\s+is\s+protected\b/i,
    why: 'the default dynamic mode leaves the host tree to your file permissions',
  },
];

/** Other crates whose clap groups `ah` flattens into its commands. */
const FLATTENED_CRATE_SOURCES = ['crates/ah-logging/src'];

/** Hidden flags that are part of the documented interface. */
const DOCUMENTED_HIDDEN_STRUCTS = new Set(['NativeSandboxBypassFlags']);

// ---------------------------------------------------------------------------
// Rust source scanning
// ---------------------------------------------------------------------------

async function listRustFiles(dir) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...(await listRustFiles(full)));
    } else if (entry.name.endsWith('.rs')) {
      out.push(full);
    }
  }
  return out;
}

/** Remove `//` line comments (keeping string literals intact enough). */
function stripLineComments(source) {
  return source
    .split('\n')
    .map(line => {
      // A `//` inside a string literal is rare in clap attributes; this
      // scanner only needs attributes and field declarations.
      const idx = line.indexOf('//');
      if (idx === -1) return line;
      const before = line.slice(0, idx);
      const quotes = (before.match(/"/g) || []).length;
      return quotes % 2 === 0 ? before : line;
    })
    .join('\n');
}

/** The text between the `{` that follows `start` and its matching `}`. */
function bracedBody(source, start) {
  const open = source.indexOf('{', start);
  if (open === -1) return null;
  let depth = 0;
  for (let i = open; i < source.length; i += 1) {
    const ch = source[i];
    if (ch === '{') depth += 1;
    else if (ch === '}') {
      depth -= 1;
      if (depth === 0) return source.slice(open + 1, i);
    }
  }
  return null;
}

const kebab = name => name.replace(/^r#/, '').replace(/_/g, '-');

/**
 * Parse the fields of a struct body: each field's attributes and its name and
 * type. Attributes may span several lines.
 */
export function parseStructFields(body) {
  const fields = [];
  let attrs = [];
  let i = 0;
  while (i < body.length) {
    const rest = body.slice(i);
    const ws = rest.match(/^\s+/);
    if (ws) {
      i += ws[0].length;
      continue;
    }
    if (rest.startsWith('#[')) {
      // Attribute: balance the brackets.
      let depth = 0;
      let j = i;
      for (; j < body.length; j += 1) {
        if (body[j] === '[') depth += 1;
        else if (body[j] === ']') {
          depth -= 1;
          if (depth === 0) break;
        }
      }
      attrs.push(body.slice(i, j + 1));
      i = j + 1;
      continue;
    }
    const field = rest.match(/^(?:pub(?:\([^)]*\))?\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:\s*/);
    if (field) {
      // The type runs to the next top-level comma.
      let j = i + field[0].length;
      let depth = 0;
      for (; j < body.length; j += 1) {
        const ch = body[j];
        if (ch === '<' || ch === '(' || ch === '[') depth += 1;
        else if (ch === '>' || ch === ')' || ch === ']') depth -= 1;
        else if (ch === ',' && depth === 0) break;
      }
      fields.push({ name: field[1], type: body.slice(i + field[0].length, j).trim(), attrs });
      attrs = [];
      i = j + 1;
      continue;
    }
    // Anything else (doc comments were stripped as `///`? no: `///` lines are
    // comments) — skip to the next line.
    const nl = body.indexOf('\n', i);
    i = nl === -1 ? body.length : nl + 1;
  }
  return fields;
}

/** The long flags (and aliases) one clap field defines. */
export function flagsOfField(field) {
  const argAttrs = field.attrs.filter(a => /^#\[arg\(/.test(a));
  if (argAttrs.length === 0) return { flags: [], hidden: false };
  const text = argAttrs.join(' ');
  if (/\bskip\b/.test(text) && !/\blong\b/.test(text)) return { flags: [], hidden: false };
  const flags = [];
  const longNamed = text.match(/\blong\s*=\s*"([^"]+)"/);
  if (longNamed) flags.push(longNamed[1]);
  else if (/\blong\b/.test(text)) flags.push(kebab(field.name));
  for (const m of text.matchAll(/\b(?:visible_)?alias\s*=\s*"([^"]+)"/g)) flags.push(m[1]);
  for (const m of text.matchAll(/\b(?:visible_)?aliases\s*=\s*\[([^\]]*)\]/g)) {
    for (const a of m[1].matchAll(/"([^"]+)"/g)) flags.push(a[1]);
  }
  const hidden = /\bhide\s*=\s*true\b/.test(text);
  return { flags, hidden };
}

/** Index every struct in the given Rust sources: name -> body text. */
export function indexStructs(sources) {
  const structs = new Map();
  for (const source of sources) {
    const clean = stripLineComments(source);
    for (const m of clean.matchAll(
      /\bpub\s+struct\s+([A-Za-z_][A-Za-z0-9_]*)\b(?:<[^>]*>)?\s*\{/g,
    )) {
      const body = bracedBody(clean, m.index);
      if (body !== null && !structs.has(m[1])) structs.set(m[1], body);
    }
    // The direct launchers are generated by `define_agent_launcher!`, whose
    // struct is `pub struct $struct_name { ... }`.
    const macro = clean.match(/macro_rules!\s+define_agent_launcher\s*\{/);
    if (macro) {
      const decl = clean.indexOf('pub struct $struct_name', macro.index);
      if (decl !== -1) structs.set('$AgentLauncher', bracedBody(clean, decl));
    }
  }
  return structs;
}

/**
 * The visible long flags of a clap struct and of every struct it flattens.
 * Returns `{visible, hidden}` sets.
 */
export function collectFlags(structs, name, seen = new Set()) {
  const visible = new Set();
  const hidden = new Set();
  if (seen.has(name)) return { visible, hidden };
  seen.add(name);
  const body = structs.get(name);
  if (body == null) throw new Error(`clap struct ${name} not found in the scanned sources`);
  for (const field of parseStructFields(body)) {
    if (
      field.attrs.some(a => /^#\[command\(\s*flatten/.test(a) || /^#\[clap\(\s*flatten/.test(a))
    ) {
      const typeName = field.type.replace(/<.*$/, '').split('::').pop().trim();
      const inner = collectFlags(structs, typeName, seen);
      const documentedHidden = DOCUMENTED_HIDDEN_STRUCTS.has(typeName);
      for (const f of inner.visible) visible.add(f);
      for (const f of inner.hidden) (documentedHidden ? visible : hidden).add(f);
      continue;
    }
    const { flags, hidden: isHidden } = flagsOfField(field);
    const documentedHidden = DOCUMENTED_HIDDEN_STRUCTS.has(name);
    for (const f of flags) (isHidden && !documentedHidden ? hidden : visible).add(f);
  }
  return { visible, hidden };
}

/** The serde (kebab-case) keys of a config struct. */
export function serdeKeys(structs, name) {
  const body = structs.get(name);
  if (body == null) throw new Error(`config struct ${name} not found`);
  const keys = new Set();
  for (const field of parseStructFields(body)) {
    const attrs = field.attrs.join(' ');
    if (/serde\([^)]*\bskip\b/.test(attrs) && !/skip_serializing_if/.test(attrs)) continue;
    const renamed = attrs.match(/serde\([^)]*\brename\s*=\s*"([^"]+)"/);
    keys.add(renamed ? renamed[1] : kebab(field.name));
  }
  return keys;
}

/** The dotted keys `parse_setting` accepts inside a profile. */
export function profileKeys(source) {
  const clean = stripLineComments(source);
  const start = clean.search(/fn\s+parse_setting\s*\(/);
  if (start === -1) throw new Error('parse_setting not found in sandbox_profiles.rs');
  const body = bracedBody(clean, start);
  const keys = new Set();
  // Only the outer arms: a key literal followed (through `|` alternatives)
  // by `=>`, at the start of a line.
  for (const m of body.matchAll(/^\s*((?:"[a-z0-9.-]+"\s*\|\s*)*"[a-z0-9.-]+")\s*=>/gm)) {
    for (const k of m[1].matchAll(/"([a-z0-9.-]+)"/g)) keys.add(k[1]);
  }
  // Values of `overrides` (`any`, `tighten-only`) are arms of an inner match;
  // they are not keys.
  keys.delete('any');
  keys.delete('tighten-only');
  return keys;
}

/** Everything the checker needs from the code, read once. */
export async function loadReference(root = repoRoot) {
  const cliFiles = await listRustFiles(path.join(root, 'crates/ah-cli/src'));
  const cliSources = await Promise.all(cliFiles.map(f => readFile(f, 'utf8')));
  // Crates outside ah-cli whose clap groups the CLI flattens.
  const flattenedFiles = [];
  for (const dir of FLATTENED_CRATE_SOURCES) {
    flattenedFiles.push(...(await listRustFiles(path.join(root, dir))));
  }
  const flattenedSources = await Promise.all(flattenedFiles.map(f => readFile(f, 'utf8')));
  const configSources = await Promise.all(
    ['sandbox.rs', 'network.rs'].map(f =>
      readFile(path.join(root, 'crates/ah-config-types/src', f), 'utf8'),
    ),
  );
  const profilesSource = await readFile(
    path.join(root, 'crates/ah-config-types/src/sandbox_profiles.rs'),
    'utf8',
  );
  const cliStructs = indexStructs([...cliSources, ...flattenedSources]);
  const configStructs = indexStructs(configSources);

  const global = collectFlags(cliStructs, 'Cli');
  const sandbox = collectFlags(cliStructs, 'SandboxRunArgs');
  const launcher = collectFlags(cliStructs, '$AgentLauncher');
  const withGlobal = set => new Set([...set, ...global.visible]);

  // Every flag any `ah` command defines, visible or hidden, for the inline
  // check: inline prose may name a flag of a command this checker does not
  // model per command (`ah agent request-domain --host`).
  const anyFlag = new Set();
  for (const body of cliStructs.values()) {
    for (const field of parseStructFields(body)) {
      for (const f of flagsOfField(field).flags) anyFlag.add(f);
    }
  }

  const sandboxEnv = new Set();
  for (const source of cliSources) {
    for (const m of source.matchAll(/"(AH_SANDBOX_[A-Z0-9_]+)"/g)) sandboxEnv.add(m[1]);
  }

  const sandboxSection = serdeKeys(configStructs, 'SandboxConfig');
  const limits = serdeKeys(configStructs, 'SandboxLimits');
  return {
    commands: {
      'ah sandbox': withGlobal(sandbox.visible),
      'ah claude': withGlobal(launcher.visible),
      'ah codex': withGlobal(launcher.visible),
      'ah goose': withGlobal(launcher.visible),
    },
    hidden: {
      'ah sandbox': sandbox.hidden,
      'ah claude': launcher.hidden,
      'ah codex': launcher.hidden,
      'ah goose': launcher.hidden,
    },
    anyFlag,
    sandboxEnv,
    tomlTables: {
      sandbox: sandboxSection,
      'sandbox.limits': limits,
      'sandbox-profiles.*': profileKeys(profilesSource),
      network: serdeKeys(configStructs, 'NetworkAccessConfig'),
    },
  };
}

// ---------------------------------------------------------------------------
// MDX scanning
// ---------------------------------------------------------------------------

/** Fenced code blocks of an MDX page: `{lang, text, line}`. */
export function codeBlocks(mdx) {
  const blocks = [];
  const lines = mdx.split('\n');
  let current = null;
  lines.forEach((line, index) => {
    const fence = line.match(/^\s*(```+|~~~+)\s*([A-Za-z0-9_-]*)/);
    if (current) {
      if (fence && line.trim().startsWith(current.fence)) {
        blocks.push({ lang: current.lang, text: current.lines.join('\n'), line: current.line });
        current = null;
      } else {
        current.lines.push(line);
      }
    } else if (fence) {
      current = { fence: fence[1], lang: fence[2].toLowerCase(), lines: [], line: index + 2 };
    }
  });
  return blocks;
}

/** The page without its fenced code blocks (for inline checks). */
function prose(mdx) {
  return mdx.replace(/^\s*(```+|~~~+)[^\n]*\n[\s\S]*?^\s*\1\s*$/gm, '');
}

/** Shell commands of a code block, with `\` continuations joined. */
function shellCommands(text) {
  const joined = text.replace(/\\\n/g, ' ');
  return joined
    .split('\n')
    .map(line => line.replace(/^\s*\$\s+/, '').trim())
    .filter(line => line && !line.startsWith('#'));
}

/** Split a command line into words, honouring simple quotes. */
function words(line) {
  const out = [];
  for (const m of line.matchAll(/"[^"]*"|'[^']*'|\S+/g)) out.push(m[0]);
  return out;
}

/** The flags one `ah <cmd>` invocation uses, before a lone `--`. */
function invocationFlags(argv) {
  const flags = [];
  for (const word of argv) {
    if (word === '--') break;
    if (/^--[a-z0-9]/.test(word)) flags.push(word.slice(2).split('=')[0]);
  }
  return flags;
}

/** Minimal TOML reader: `{table, key, line}` for every key assignment. */
export function tomlKeys(text) {
  const out = [];
  let table = '';
  text.split('\n').forEach((raw, index) => {
    const line = raw.replace(/\s+#.*$/, '').trim();
    if (!line || line.startsWith('#')) return;
    const header = line.match(/^\[\[?\s*([^\]]+?)\s*\]\]?$/);
    if (header) {
      table = header[1].replace(/"/g, '');
      return;
    }
    const assign = line.match(/^([A-Za-z0-9_."-]+)\s*=\s*(.*)$/);
    if (!assign) return;
    const key = assign[1].replace(/"/g, '');
    const inline = assign[2].match(/^\{(.*)\}$/);
    if (inline) {
      for (const m of inline[1].matchAll(/([A-Za-z0-9_-]+)\s*=/g)) {
        out.push({ table, key: `${key}.${m[1]}`, line: index + 1 });
      }
    } else {
      out.push({ table, key, line: index + 1 });
    }
  });
  return out;
}

/** Map a TOML table and key to the reference table that owns the key. */
function resolveTomlKey(table, key) {
  if (table === '' && key.includes('.')) {
    const parts = key.split('.');
    return resolveTomlKey(parts.slice(0, -1).join('.'), parts[parts.length - 1]);
  }
  if (table === 'sandbox' && key.startsWith('limits.')) {
    return { owner: 'sandbox.limits', key: key.slice('limits.'.length) };
  }
  if (table === 'sandbox' || table === 'sandbox.limits' || table === 'network') {
    return { owner: table, key };
  }
  if (/^sandbox-profiles\.[^.]+$/.test(table)) return { owner: 'sandbox-profiles.*', key };
  if (/^sandbox-profiles\.[^.]+\.limits$/.test(table)) {
    return { owner: 'sandbox-profiles.*', key: `limits.${key}` };
  }
  return { owner: null, key };
}

/** Check one page's text. Returns a list of findings (strings). */
export function checkPage(mdx, ref, label = 'page') {
  const findings = [];
  const add = (line, message) => findings.push(`${label}:${line}: ${message}`);

  for (const block of codeBlocks(mdx)) {
    if (['bash', 'sh', 'shell', 'console', 'text', ''].includes(block.lang)) {
      for (const deprecated of DEPRECATED_IN_EXAMPLES) {
        if (deprecated.pattern.test(block.text)) {
          add(block.line, `deprecated spelling in an example; use ${deprecated.replacement}`);
        }
      }
      for (const command of shellCommands(block.text)) {
        // A pipeline or `&&` chain may hold several commands.
        for (const segment of command.split(/\s(?:&&|\|\||\||;)\s/)) {
          const argv = words(segment.trim());
          if (argv[0] !== 'ah' || argv.length < 2) continue;
          const name = `ah ${argv[1]}`;
          const known = ref.commands[name];
          if (!known) continue;
          for (const flag of invocationFlags(argv.slice(2))) {
            if (known.has(flag)) continue;
            const why = ref.hidden[name]?.has(flag)
              ? 'is an internal (hidden) flag'
              : 'is not a flag of this command';
            add(block.line, `${name}: --${flag} ${why}`);
          }
        }
      }
    }
    if (block.lang === 'toml') {
      for (const { table, key, line } of tomlKeys(block.text)) {
        const { owner, key: leaf } = resolveTomlKey(table, key);
        if (!owner) {
          add(block.line + line - 1, `TOML table [${table}] is not one this checker verifies`);
          continue;
        }
        if (!ref.tomlTables[owner].has(leaf)) {
          add(block.line + line - 1, `TOML key ${leaf} is not a key of [${owner}]`);
        }
      }
    }
  }

  const text = prose(mdx);
  const lineOf = needle => mdx.slice(0, Math.max(0, mdx.indexOf(needle))).split('\n').length;
  for (const m of text.matchAll(/`([^`\n]+)`/g)) {
    if (THIRD_PARTY_PROGRAMS.has(m[1].trim().split(/\s+/)[0])) continue;
    for (const flag of m[1].matchAll(/(?:^|\s)--([a-z0-9][a-z0-9-]*)/g)) {
      const name = flag[1];
      if (ref.anyFlag.has(name) || THIRD_PARTY_AGENT_FLAGS.has(`--${name}`)) continue;
      add(lineOf(m[0]), `--${name} is not a flag of any ah command`);
    }
  }
  for (const m of mdx.matchAll(/\bAH_SANDBOX_[A-Z0-9_]+\b/g)) {
    if (!ref.sandboxEnv.has(m[0])) add(lineOf(m[0]), `${m[0]} is not a variable ah reads`);
  }
  for (const pattern of FORBIDDEN_REFERENCES) {
    const m = mdx.match(pattern);
    if (m) add(lineOf(m[0]), `public page references internal material (${m[0]})`);
  }
  for (const { pattern, why } of FORBIDDEN_CLAIMS) {
    const m = mdx.match(pattern);
    if (m) add(lineOf(m[0]), `unsupported sandbox claim (${m[0].replace(/\s+/g, ' ')}): ${why}`);
  }
  return findings;
}

async function main(argv) {
  const pages = argv.length > 0 ? argv : DEFAULT_PAGES.map(p => path.join(docsApp, p));
  const ref = await loadReference();
  const findings = [];
  for (const page of pages) {
    let mdx;
    try {
      mdx = await readFile(page, 'utf8');
    } catch (error) {
      findings.push(
        `${path.relative(repoRoot, page)}: cannot read (${error.code ?? error.message})`,
      );
      continue;
    }
    findings.push(...checkPage(mdx, ref, path.relative(repoRoot, page)));
  }
  if (findings.length > 0) {
    for (const finding of findings) console.error(finding);
    console.error(`${findings.length} finding(s) in the sandboxing docs.`);
    process.exit(1);
  }
  console.log(`Sandboxing docs match the CLI and configuration code (${pages.length} pages).`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch(error => {
    console.error(error);
    process.exit(1);
  });
}
