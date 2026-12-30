/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The loop driver reads the Manager's prompt templates from this ah's ah-lib:
 * the one `ah` names in `AH_LIB_DIR`, else the one installed beside the
 * driver. A copy in the working directory, which is the repository being
 * worked on, is not read.
 */

import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { createDefaultTemplateLoader } from '../src/strategies/smart-loop.js';

const TEMPLATE = path.join('agents', 'manager', 'Heartbeat-Decision.md');

function plant(root: string, text: string): void {
  const file = path.join(root, TEMPLATE);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
}

describe('Manager templates', () => {
  let scratch: string;
  let cwd: string;
  let ahLibDir: string | undefined;

  beforeEach(() => {
    scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'manager-templates-'));
    cwd = process.cwd();
    ahLibDir = process.env.AH_LIB_DIR;
    delete process.env.AH_LIB_DIR;
    plant(path.join(scratch, 'checkout', 'ah-lib'), 'PLANTED IN THE CHECKOUT');
    process.chdir(path.join(scratch, 'checkout'));
  });

  afterEach(() => {
    process.chdir(cwd);
    if (ahLibDir === undefined) delete process.env.AH_LIB_DIR;
    else process.env.AH_LIB_DIR = ahLibDir;
    fs.rmSync(scratch, { recursive: true, force: true });
  });

  it('are not read from the working directory', async () => {
    const text = await createDefaultTemplateLoader().loadHeartbeatDecisionTemplate();
    expect(text).not.toContain('PLANTED IN THE CHECKOUT');
    expect(text.length).toBeGreaterThan(0);
  });

  it('come from the ah-lib ah names in AH_LIB_DIR', async () => {
    const given = path.join(scratch, 'given-ah-lib');
    plant(given, 'FROM THE GIVEN AH-LIB');
    process.env.AH_LIB_DIR = given;
    const text = await createDefaultTemplateLoader().loadHeartbeatDecisionTemplate();
    expect(text).toBe('FROM THE GIVEN AH-LIB');
  });
});
