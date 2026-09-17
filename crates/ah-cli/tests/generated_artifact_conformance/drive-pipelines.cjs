// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// Drive the real `ah research` / `ah spec` / `ah plan` generation loops against
// a SCRIPTED provider, in-process.
//
// This is the seam the campaign test policy (M14) names: the only thing mocked
// is the LLM provider. Everything below it is the shipped code — the real
// `executeLoop` from `ah-lib/dist`, the real templates, the real writers, the
// real conformance gates, and a `runAh` that spawns the real `ah` binary, so
// `ah plan`'s own `ah milestone check` gate really runs and really reports an
// exit status.
//
// Usage: node drive-pipelines.cjs <config.json>
//
// The config is `{ ahLib, steps: [{ loop, argv, answers: [{contains?, content}] }] }`.
// Each step's scripted provider answers a prompt with the first `answers` entry
// whose `contains` appears in it (an entry with no `contains` matches
// anything), which is the same role-matching the E2E scenario files use.
//
// Result is one JSON object on stdout:
// `{ steps: [{ loop, ok, error, prompts, stdout }] }`.

'use strict';

const fs = require('fs');
const path = require('path');

const config = JSON.parse(fs.readFileSync(process.argv[2], 'utf8'));
process.env.AH_LIB_DIR = config.ahLib;
delete process.env.AH_LIB_OVERLAY_DIR;
// The loops resolve every default output path against the working directory,
// which is exactly what the `<Project>` derivation test needs to observe.
if (config.workdir) process.chdir(config.workdir);

const ask = require(path.join(config.ahLib, 'dist/loops/ask.js'));

function scriptedAsk(answers, prompts) {
  return async prompt => {
    prompts.push(prompt);
    const match =
      answers.find(answer => answer.contains && prompt.includes(answer.contains)) ??
      answers.find(answer => !answer.contains);
    if (!match) {
      return [
        {
          provider: 'scripted',
          content: '',
          model: 'scripted-1',
          duration_ms: 1,
          error: 'no scripted answer matched this prompt',
        },
      ];
    }
    return [
      {
        provider: match.provider || 'scripted',
        content: match.echoOrgBlock ? orgBlockOf(prompt) : match.content,
        model: 'scripted-1',
        duration_ms: 1,
        error: null,
      },
    ];
  };
}

/**
 * The last ```org fenced block in the prompt.
 *
 * This is how a scripted provider answers with the generator's OWN contract
 * rather than with a fixture someone wrote to pass: the prompt is the rendered
 * template, so the block is the skeleton the template publishes, with the
 * template's own substitutions (`{{TODAY}}`) already applied. A test built on
 * it is asking whether the thing the pipeline ASKS FOR is the thing the
 * pipeline's own gate ACCEPTS — which is the question nothing had asked.
 */
function orgBlockOf(prompt) {
  const blocks = [...prompt.matchAll(/```org\r?\n([\s\S]*?)```/g)].map(match => match[1]);
  if (blocks.length === 0) {
    throw new Error(
      'the rendered prompt publishes no ```org skeleton, so there is nothing for a ' +
        'conforming provider to answer with',
    );
  }
  return blocks[blocks.length - 1];
}

const LOOPS = {
  research: 'dist/loops/rigid/research.js',
  spec: 'dist/loops/rigid/spec-new.js',
  plan: 'dist/loops/rigid/plan.js',
};

async function main() {
  const results = [];
  for (const step of config.steps) {
    const module = LOOPS[step.loop];
    if (!module) throw new Error(`unknown loop '${step.loop}'`);
    const { executeLoop } = require(path.join(config.ahLib, module));

    const prompts = [];
    const lines = [];
    const console_log = console.log;
    const console_warn = console.warn;
    const console_error = console.error;
    const capture = (...args) => lines.push(args.map(String).join(' '));
    console.log = capture;
    console.warn = capture;
    console.error = capture;

    let ok = true;
    let error = null;
    try {
      // `runAh` is the REAL one: it spawns `$AH_BIN`. That is deliberate — the
      // plan loop's own `ah milestone check` gate has to be the gate, not a
      // stand-in for it.
      await executeLoop(
        { ask: scriptedAsk(step.answers || [], prompts), runAh: ask.runAh },
        step.argv,
      );
    } catch (err) {
      ok = false;
      error = err && err.message ? err.message : String(err);
    } finally {
      console.log = console_log;
      console.warn = console_warn;
      console.error = console_error;
    }

    results.push({ loop: step.loop, ok, error, prompts, stdout: lines.join('\n') });
    if (!ok && step.stopOnError !== false) break;
  }
  process.stdout.write(JSON.stringify({ steps: results }));
}

main().catch(err => {
  process.stdout.write(JSON.stringify({ fatal: err && err.stack ? err.stack : String(err) }));
  process.exitCode = 1;
});
