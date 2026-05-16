#!/usr/bin/env node
// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const repoRoot = path.resolve(__dirname, '..');
const extensionDir = path.join(repoRoot, 'ide-plugins', 'vscode');
const manifestPath = path.join(extensionDir, 'package.json');
const vsixPath = path.join(extensionDir, 'dist', 'agent-harbor-vscode.vsix');
const args = new Set(process.argv.slice(2));
const dryRun = args.has('--dry-run');

const marketplaceCategoryValues = new Set([
  'Programming Languages',
  'Snippets',
  'Linters',
  'Themes',
  'Debuggers',
  'Formatters',
  'Keymaps',
  'SCM Providers',
  'Other',
  'Extension Packs',
  'Language Packs',
  'Data Science',
  'Machine Learning',
  'Visualization',
  'Notebooks',
  'Education',
  'Testing',
]);

main();

function main() {
  if (args.has('--help') || args.has('-h')) {
    console.log('Usage: just ide-publish-vscode [--dry-run]');
    console.log('');
    console.log('Builds, validates, packages, and publishes the VS Code extension.');
    console.log(
      'Dry-run mode packages the VSIX and validates publish commands without publishing.',
    );
    return;
  }

  const unknownArgs = [...args].filter(arg => arg !== '--dry-run');
  if (unknownArgs.length > 0) {
    fail(`unknown argument(s): ${unknownArgs.join(', ')}`);
  }

  const manifest = readManifest();
  const tagVersion = extensionVersionFromGitHubRef(process.env.GITHUB_REF_NAME);
  if (tagVersion && tagVersion !== manifest.version) {
    fail(
      `release tag version ${tagVersion} does not match ${path.relative(repoRoot, manifestPath)} version ${manifest.version}`,
    );
  }

  validateManifest(manifest);
  run('yarn', ['workspace', 'agent-harbor-vscode-extension', 'exec', 'vsce', 'publish', '--help'], {
    quiet: true,
  });
  run('yarn', ['workspace', 'agent-harbor-vscode-extension', 'exec', 'ovsx', 'publish', '--help'], {
    quiet: true,
  });
  run('yarn', ['workspace', 'agent-harbor-vscode-extension', 'run', 'vscode:package']);
  validateVsix(vsixPath);

  if (dryRun) {
    console.log('Dry run complete. No marketplace publish request was sent.');
    console.log(`Validated package: ${path.relative(repoRoot, vsixPath)}`);
    console.log(
      'VS Marketplace command: yarn workspace agent-harbor-vscode-extension exec vsce publish --packagePath dist/agent-harbor-vscode.vsix --allow-proposed-apis chatSessionsProvider --skip-duplicate',
    );
    console.log(
      'Open VSX command: yarn workspace agent-harbor-vscode-extension exec ovsx publish dist/agent-harbor-vscode.vsix --skip-duplicate',
    );
    console.log('Required CI secrets for live publish: VSCE_PAT and OVSX_PAT.');
    return;
  }

  requireSecret('VSCE_PAT');
  requireSecret('OVSX_PAT');
  run('yarn', [
    'workspace',
    'agent-harbor-vscode-extension',
    'exec',
    'vsce',
    'publish',
    '--packagePath',
    'dist/agent-harbor-vscode.vsix',
    '--allow-proposed-apis',
    'chatSessionsProvider',
    '--skip-duplicate',
  ]);
  run('yarn', [
    'workspace',
    'agent-harbor-vscode-extension',
    'exec',
    'ovsx',
    'publish',
    'dist/agent-harbor-vscode.vsix',
    '--skip-duplicate',
  ]);
}

function readManifest() {
  return JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
}

function extensionVersionFromGitHubRef(refName) {
  const match = /^vscode-extension-v(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?)$/.exec(refName || '');
  return match ? match[1] : null;
}

function validateManifest(manifest) {
  const errors = [];
  requireString(manifest.name, 'name', errors);
  if (manifest.name && !/^[a-z0-9][a-z0-9-]*$/.test(manifest.name)) {
    errors.push('name must be lowercase, start with a letter or number, and contain no spaces');
  }
  requireString(manifest.displayName, 'displayName', errors);
  requireString(manifest.description, 'description', errors);
  requireString(manifest.version, 'version', errors);
  if (
    manifest.version &&
    !/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/.test(manifest.version)
  ) {
    errors.push('version must be SemVer-compatible');
  }
  requireString(manifest.publisher, 'publisher', errors);
  if (manifest.private === true) {
    errors.push('private must not be true for marketplace publishing');
  }
  requireString(manifest.license, 'license', errors);
  requireString(manifest.repository && manifest.repository.url, 'repository.url', errors);
  requireString(manifest.homepage, 'homepage', errors);
  requireString(manifest.engines && manifest.engines.vscode, 'engines.vscode', errors);
  if (manifest.engines && manifest.engines.vscode === '*') {
    errors.push('engines.vscode cannot be "*"');
  }
  if (!Array.isArray(manifest.categories) || manifest.categories.length === 0) {
    errors.push('categories must contain at least one marketplace category');
  } else {
    for (const category of manifest.categories) {
      if (!marketplaceCategoryValues.has(category)) {
        errors.push(`unsupported marketplace category: ${category}`);
      }
    }
  }
  validateIcon(manifest.icon, errors);
  validateRequiredFile('README.md', errors);
  validateRequiredFile('LICENSE', errors);

  if (errors.length > 0) {
    fail(
      `VS Code extension manifest is not publishable:\n${errors.map(error => `  - ${error}`).join('\n')}`,
    );
  }
}

function requireString(value, field, errors) {
  if (typeof value !== 'string' || value.trim() === '') {
    errors.push(`${field} is required`);
  }
}

function validateIcon(icon, errors) {
  requireString(icon, 'icon', errors);
  if (typeof icon !== 'string') {
    return;
  }
  if (path.extname(icon).toLowerCase() !== '.png') {
    errors.push('icon must point to a PNG file; VS Marketplace rejects SVG icons');
    return;
  }
  const iconPath = path.join(extensionDir, icon);
  if (!fs.existsSync(iconPath)) {
    errors.push(`icon file is missing: ${icon}`);
    return;
  }
  const dimensions = readPngDimensions(iconPath);
  if (!dimensions) {
    errors.push(`icon is not a readable PNG: ${icon}`);
  } else if (dimensions.width < 128 || dimensions.height < 128) {
    errors.push(
      `icon must be at least 128x128 pixels; got ${dimensions.width}x${dimensions.height}`,
    );
  }
}

function validateRequiredFile(fileName, errors) {
  const filePath = path.join(extensionDir, fileName);
  if (!fs.existsSync(filePath) || !fs.statSync(filePath).isFile()) {
    errors.push(`${fileName} is required in the extension root`);
  }
}

function readPngDimensions(filePath) {
  const buffer = fs.readFileSync(filePath);
  const pngSignature = '89504e470d0a1a0a';
  if (buffer.length < 24 || buffer.subarray(0, 8).toString('hex') !== pngSignature) {
    return null;
  }
  return {
    width: buffer.readUInt32BE(16),
    height: buffer.readUInt32BE(20),
  };
}

function validateVsix(filePath) {
  const stats = fs.statSync(filePath, { throwIfNoEntry: false });
  if (!stats || !stats.isFile() || stats.size === 0) {
    fail(`VSIX was not produced at ${path.relative(repoRoot, filePath)}`);
  }
  console.log(`Produced ${path.relative(repoRoot, filePath)} (${stats.size} bytes).`);
}

function requireSecret(name) {
  if (!process.env[name]) {
    fail(`${name} is required for live publishing`);
  }
}

function run(command, commandArgs, options = {}) {
  if (!options.quiet) {
    console.log(`$ ${[command, ...commandArgs].join(' ')}`);
  }
  const result = spawnSync(command, commandArgs, {
    cwd: repoRoot,
    stdio: options.quiet ? 'pipe' : 'inherit',
    env: process.env,
  });
  if (result.status !== 0) {
    if (options.quiet) {
      process.stderr.write(result.stdout || '');
      process.stderr.write(result.stderr || '');
    }
    fail(`command failed: ${command} ${commandArgs.join(' ')}`);
  }
}

function fail(message) {
  console.error(message);
  process.exit(1);
}
