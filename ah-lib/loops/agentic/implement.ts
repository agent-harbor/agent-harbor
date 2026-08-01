/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import * as fs from 'fs';
import * as path from 'path';

function parseArgs(argv: string[]) {
  const args: any = {};
  for (let i = 2; i < argv.length; i++) {
    const arg = argv[i];
    if (arg.startsWith('--')) {
      const parts = arg.slice(2).split('=');
      const key = parts[0];
      const value = parts.length > 1 ? parts.slice(1).join('=') : true;
      args[key] = value;
    }
  }
  return args;
}

function extractFencedPrompt(markdown: string): string | null {
  let inPromptSection = false;
  let inFence = false;
  let prompt = '';

  for (const line of markdown.split('\n')) {
    if (line.startsWith('## Prompt')) {
      inPromptSection = true;
      continue;
    } else if (inPromptSection && line.startsWith('## ')) {
      break;
    }

    if (inPromptSection) {
      if (line.startsWith('```')) {
        if (inFence) {
          return prompt.trim();
        } else {
          inFence = true;
        }
      } else if (inFence) {
        prompt += line + '\n';
      }
    }
  }
  return null;
}

const args = parseArgs(process.argv);

const isDryRun = args['dry-run'];
const repoRoot = process.cwd(); // Assume we are running at repo root or can infer
const milestoneFile = args['file'] || 'plan.milestones.org';
const rawAgent = typeof args['agent'] === 'string' ? args['agent'] : 'gemini-1.5-pro-preview-0409';

// Map agent to default model
let agent = rawAgent;
if (agent === 'gemini' || agent === 'gemini-pro' || agent === 'pro')
  agent = 'gemini-1.5-pro-preview-0409';
else if (agent === 'gemini-flash' || agent === 'flash') agent = 'gemini-1.5-flash-preview-0514';
else if (agent === 'claude' || agent === 'sonnet') agent = 'claude-3-5-sonnet-20240620';
else if (agent === 'opus') agent = 'claude-3-opus-20240229';
else if (agent === 'haiku') agent = 'claude-3-haiku-20240307';

const pinAgent = args['pin-agent'];
const agentPolicy = pinAgent
  ? `It is **pinned** (\`--pin-agent\`): use \`${agent}\` for every role — any \`--agent\` override is ignored (\`AH_FORCE_AGENT\` enforces this).`
  : "Only pass `--agent <name>` for a different agent, and only if the user's instructions explicitly ask for one in a given role.";

const workspace = repoRoot;

if (isDryRun) {
  const workflowPath = path.join(repoRoot, 'ah-lib/workflows/subagent-milestone-execution.md');
  if (!fs.existsSync(workflowPath)) {
    console.error(`Workflow file not found: ${workflowPath}`);
    process.exit(1);
  }

  const raw = fs.readFileSync(workflowPath, 'utf8');
  const body = extractFencedPrompt(raw);

  if (!body) {
    console.error(`No fenced prompt block found under ## Prompt in ${workflowPath}`);
    process.exit(1);
  }

  const substituted = body
    .replaceAll('${milestone_file_path}', path.resolve(milestoneFile))
    .replaceAll('${workspace}', workspace)
    .replaceAll('${agent}', agent)
    .replaceAll('${agent_policy}', agentPolicy);

  console.log('Outer loop mode: agentic');
  console.log(`Driver execution location: ${workspace}`);
  console.log('@dry-run-prompt');
  console.log(substituted);
  console.log('@end-dry-run-prompt');
  process.exit(0);
}

// TODO: Handle active execution here
console.log('Executing agentic loop... (placeholder)');
