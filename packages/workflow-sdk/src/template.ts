/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Extract the fenced prompt body under a heading of a workflow asset.
 *
 * This is the convention `ah-lib/workflows/*.md` uses for driver prompts and
 * mirrors the Rust `extract_workflow_prompt`: the first fenced block after the
 * `## Prompt` heading, ending at the closing fence or the next `## ` heading.
 */
export function extractFencedPrompt(markdown: string, heading = '## Prompt'): string | null {
  let inSection = false;
  let inFence = false;
  let prompt = '';

  for (const line of markdown.split('\n')) {
    if (line.startsWith(heading)) {
      inSection = true;
      continue;
    }
    if (inSection && !inFence && line.startsWith('## ')) {
      break;
    }
    if (!inSection) continue;

    if (line.startsWith('```')) {
      if (inFence) return prompt.replace(/\s+$/, '');
      inFence = true;
    } else if (inFence) {
      prompt += line + '\n';
    }
  }
  return null;
}

/**
 * Substitute template variables into a prompt body.
 *
 * Both spellings used across `ah-lib` are supported: the `{{UPPER_SNAKE}}` form
 * of the generation templates (`milestone-planning.md`, `spec-generation.md`, …)
 * and the `${lower_snake}` form of the agentic driver prompts
 * (`subagent-milestone-execution.md`, `subagent-spec-refinement.md`). Keys are
 * matched exactly in either spelling, so a caller may pass
 * `{ PROJECT_DESCRIPTION: '…', workspace: '…' }` for a template that mixes them.
 *
 * A placeholder with no matching key is left untouched — a missing variable is
 * a template bug worth seeing in the rendered prompt rather than an empty hole.
 */
export function renderTemplate(body: string, vars: Record<string, string>): string {
  return body
    .replace(/\{\{\s*([A-Za-z0-9_]+)\s*\}\}/g, (match, key: string) =>
      Object.hasOwn(vars, key) ? vars[key] : match,
    )
    .replace(/\$\{\s*([A-Za-z0-9_]+)\s*\}/g, (match, key: string) =>
      Object.hasOwn(vars, key) ? vars[key] : match,
    );
}

/** Names of every placeholder still unsubstituted in a rendered prompt. */
export function unresolvedPlaceholders(rendered: string): string[] {
  const found = new Set<string>();
  for (const match of rendered.matchAll(/\{\{\s*([A-Za-z0-9_]+)\s*\}\}/g)) {
    found.add(match[1]);
  }
  for (const match of rendered.matchAll(/\$\{\s*([A-Za-z0-9_]+)\s*\}/g)) {
    found.add(match[1]);
  }
  return [...found].sort();
}
