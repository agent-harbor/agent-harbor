// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The source revision every packaged app carries (specs/Packaging.md § "Version and
// revision stamp"): the 12-character commit the build was made from, written into the
// packaged app's package.json as `agentHarbor.revision`. The main process reads it
// back (src/main/app-version.ts).
//
// It is stamped through electron-builder's `extraMetadata`, which is merged into the
// app's package.json as electron-builder copies it into the package
// (https://www.electron.build/configuration#extraMetadata). beforePack.cjs sets it on
// the effective configuration, which every electron-builder recipe passes through, so
// no recipe has to remember it and no tracked file is edited. It is not passed on the
// command line (`-c.extraMetadata.agentHarbor.revision=<rev>`): electron-builder's
// argument parser turns an all-digit revision into a number and drops its leading
// zeros.

const { execFileSync } = module.require('node:child_process');
const path = module.require('node:path');

const FULL_OR_SHORT = /^[0-9a-f]{12,40}$/;

/**
 * The 12-character source revision: AH_SOURCE_REVISION when set (a 12- to 40-character
 * commit), otherwise git's HEAD in AH_SOURCE_REVISION_DIR or the repository above
 * electron-app/. Throws when neither yields a commit: a packaged app must name the
 * revision it was built from.
 */
function sourceRevision({ env = process.env, repoDir = path.resolve(__dirname, '../..') } = {}) {
  let revision = env.AH_SOURCE_REVISION;
  let origin = 'AH_SOURCE_REVISION';
  if (revision === undefined || revision === '') {
    const dir = env.AH_SOURCE_REVISION_DIR || repoDir;
    origin = `git rev-parse HEAD in ${dir}`;
    try {
      revision = execFileSync('git', ['rev-parse', 'HEAD'], {
        cwd: dir,
        env,
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'pipe'],
      }).trim();
    } catch (error) {
      throw new Error(
        `cannot determine the source revision to stamp (${origin} failed: ${String(error.stderr || error.message).trim()}); ` +
          'set AH_SOURCE_REVISION to the commit being packaged',
      );
    }
  }
  const normalized = revision.trim().toLowerCase();
  if (!FULL_OR_SHORT.test(normalized)) {
    throw new Error(
      `the source revision from ${origin} is not a commit: ${JSON.stringify(revision)} ` +
        '(expected 12 to 40 hexadecimal characters)',
    );
  }
  return normalized.slice(0, 12);
}

/**
 * Add `agentHarbor.revision` to `config.extraMetadata`, keeping what is already there
 * (the macOS recipe passes its version the same way). Returns the revision.
 */
function stampSourceRevision(config, options) {
  const revision = sourceRevision(options);
  const extra = config.extraMetadata ?? {};
  config.extraMetadata = { ...extra, agentHarbor: { ...(extra.agentHarbor ?? {}), revision } };
  return revision;
}

module.exports = { sourceRevision, stampSourceRevision };
