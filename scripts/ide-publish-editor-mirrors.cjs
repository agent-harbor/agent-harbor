#!/usr/bin/env node
// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Publish the Neovim and Emacs plugins to their own small repositories.
//
// The plugins live in this monorepo and are the single source of truth. Editor
// plugin managers, though, install from a git repository and clone all of it —
// and a MELPA build does the same, even for a recipe whose `:files` glob names
// only a subdirectory — so each plugin is published to a generated mirror
// holding only what the editor needs. See ide-plugins/mirrors/README.md for the
// shape of the whole arrangement.
//
// Nothing in a mirror is hand-written. This script copies the plugin files,
// renders README.md / CONTRIBUTING.md / the rockspec from the templates in
// ide-plugins/mirrors/, stamps the release version into the places each
// ecosystem reads it from, validates the result, and pushes.
//
//   just ide-publish-editor-mirrors --check            validate only (CI gate)
//   just ide-publish-editor-mirrors --dry-run          build and diff, no push
//   just ide-publish-editor-mirrors                    publish a release
//   just ide-publish-editor-mirrors --channel dev      publish the dev branch

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const repoRoot = path.resolve(__dirname, '..');
const templateDir = path.join(repoRoot, 'ide-plugins', 'mirrors');

// Placeholders the templates may use. Every one of these must be gone from the
// built tree; `validateNoPlaceholders` is what makes a typo in a template a
// failure here instead of a line of literal `@VERSION@` on a project's front
// page.
const PLACEHOLDERS = [
  '@VERSION@',
  '@TAG@',
  '@MIRROR@',
  '@SOURCE_DIR@',
  '@SOURCE_COMMIT@',
  '@SOURCE_COMMIT_SHORT@',
  '@AH_MIN@',
];

const TARGETS = {
  nvim: {
    name: 'nvim',
    sourceDir: 'ide-plugins/nvim',
    repoEnv: 'EDITOR_MIRROR_NVIM_REPO',
    defaultRepo: 'agent-harbor/agent-harbor.nvim',
    // Directories copied verbatim. `tests/` is deliberately absent: the tests
    // drive the monorepo's harness, and shipping them would make the mirror
    // look like somewhere you can run them.
    copyDirs: ['autoload', 'doc', 'ftdetect', 'ftplugin', 'lua', 'plugin'],
    templates: {
      'README.md': 'nvim/README.md.in',
      'CONTRIBUTING.md': 'CONTRIBUTING.md.in',
    },
    requiredFiles: [
      'README.md',
      'CONTRIBUTING.md',
      'LICENSE',
      'doc/agent-harbor.txt',
      'lua/agent-harbor/init.lua',
      'lua/agent-harbor/health.lua',
      'lua/agent-harbor/version.lua',
      'ftdetect/agent-harbor-task-prompt.vim',
      'plugin/agent_harbor.vim',
    ],
    versionString: (version, channel, shortSha) =>
      channel === 'release' ? version : `${version}-dev+g${shortSha}`,
    stamp: stampNvim,
    validate: validateNvim,
  },
  emacs: {
    name: 'emacs',
    sourceDir: 'ide-plugins/emacs',
    repoEnv: 'EDITOR_MIRROR_EMACS_REPO',
    defaultRepo: 'agent-harbor/agent-harbor.el',
    // `doom/` and `spacemacs/` are consumer integration code, useful to ship
    // and ignored by MELPA's default `:files` spec, which takes root *.el.
    copyDirs: ['doom', 'spacemacs'],
    copyGlobs: ['*.el'],
    templates: {
      'README.md': 'emacs/README.md.in',
      'CONTRIBUTING.md': 'CONTRIBUTING.md.in',
      // Declares `doom/` and `spacemacs/` as not package content, for the
      // builders that honour it: GNU and NonGNU ELPA. MELPA uses the recipe's
      // `:files` instead, whose default already takes root *.el only, and
      // `package-vc-install` honours neither -- it clones the repository in
      // place. What stops those files being byte-compiled on such an install
      // is the `no-byte-compile: t` cookie each one carries.
      '.elpaignore': 'emacs/elpaignore.in',
    },
    requiredFiles: [
      'README.md',
      'CONTRIBUTING.md',
      'LICENSE',
      '.elpaignore',
      'agent-harbor.el',
      'agent-harbor-version.el',
      'agent-harbor-task-prompt.el',
    ],
    // `version-to-list` rejects an unknown suffix such as `-dev`, and
    // package.el calls it on the `Version:` header, so a development build has
    // to use a suffix Emacs knows. `snapshot` sorts below every release.
    versionString: (version, channel) => (channel === 'release' ? version : `${version}snapshot`),
    stamp: stampEmacs,
    validate: validateEmacs,
  },
};

main();

function main() {
  const options = parseArgs(process.argv.slice(2));
  if (options.help) {
    usage();
    return;
  }

  const sourceCommit = capture('git', ['rev-parse', 'HEAD'], repoRoot);
  const shortSha = sourceCommit.slice(0, 12);
  const version = resolveVersion(options);
  const channel = options.channel;
  const tag = `v${version}`;

  console.log(`Agent Harbor editor mirrors`);
  console.log(`  version       ${version} (${channel})`);
  console.log(`  source commit ${sourceCommit}`);
  console.log(
    `  mode          ${options.check ? 'check' : options.dryRun ? 'dry-run' : 'publish'}`,
  );

  const workRoot = options.out
    ? path.resolve(options.out)
    : fs.mkdtempSync(path.join(os.tmpdir(), 'ah-editor-mirrors-'));
  fs.mkdirSync(workRoot, { recursive: true });

  const built = [];
  for (const name of options.targets) {
    const target = TARGETS[name];
    const mirror = process.env[target.repoEnv] || target.defaultRepo;
    const versionString = target.versionString(version, channel, shortSha);
    const treeDir = path.join(workRoot, name);

    console.log(`\n== ${name} -> ${mirror} (${versionString})`);
    buildTree({ target, treeDir, mirror, version: versionString, tag, sourceCommit, channel });
    validateTree({ target, treeDir, version: versionString, semver: version, channel });
    built.push({ target, treeDir, mirror, versionString });
    console.log(`   built ${countFiles(treeDir)} files in ${treeDir}`);
  }

  if (options.check) {
    const names = built.map(entry => entry.target.name).join(' and ');
    const verb = built.length === 1 ? 'tree builds and validates' : 'trees build and validate';
    console.log(`\nCheck complete. The ${names} mirror ${verb}.`);
    return;
  }

  for (const entry of built) {
    publish({
      ...entry,
      tag,
      channel,
      sourceCommit,
      dryRun: options.dryRun,
      noTag: options.noTag,
      workRoot,
    });
  }

  if (options.dryRun) {
    console.log('\nDry run complete. Nothing was pushed.');
  } else {
    console.log('\nPublished.');
  }
}

function usage() {
  console.log('Usage: just ide-publish-editor-mirrors [options]');
  console.log('');
  console.log('  --check             build and validate both trees; do not clone or push');
  console.log('  --dry-run          build, clone, and print the diff; do not push');
  console.log('  --no-tag           push the branch without a release tag (seeding a mirror)');
  console.log('  --target <t>       nvim | emacs (repeatable; default both)');
  console.log('  --channel <c>      release (default) | dev');
  console.log('  --version <v>      override the version; default from the tag or Cargo.toml');
  console.log('  --out <dir>        keep the built trees here instead of a temp directory');
  console.log('');
  console.log('Publishing needs a token with contents:write on the mirrors, in');
  console.log('MIRROR_PUSH_TOKEN or GH_TOKEN, or an authenticated `gh`.');
}

function parseArgs(argv) {
  const options = {
    check: false,
    dryRun: false,
    noTag: false,
    help: false,
    targets: [],
    channel: 'release',
    version: null,
    out: null,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    const next = () => {
      const value = argv[index + 1];
      if (value === undefined) fail(`${arg} needs a value`);
      index += 1;
      return value;
    };
    switch (arg) {
      case '--help':
      case '-h':
        options.help = true;
        break;
      case '--check':
        options.check = true;
        break;
      case '--dry-run':
        options.dryRun = true;
        break;
      case '--no-tag':
        options.noTag = true;
        break;
      case '--target': {
        const value = next();
        if (!TARGETS[value]) fail(`unknown target ${value}; expected nvim or emacs`);
        options.targets.push(value);
        break;
      }
      case '--channel': {
        const value = next();
        if (value !== 'release' && value !== 'dev') {
          fail(`unknown channel ${value}; expected release or dev`);
        }
        options.channel = value;
        break;
      }
      case '--version':
        options.version = next();
        break;
      case '--out':
        options.out = next();
        break;
      default:
        fail(`unknown argument ${arg}`);
    }
  }
  if (options.targets.length === 0) options.targets = Object.keys(TARGETS);
  if (options.check && options.dryRun) fail('--check and --dry-run are mutually exclusive');
  return options;
}

// Where a version number comes from, most specific first:
//   --version, the v* tag CI is building, then the workspace version.
// The workspace version is the right fallback precisely because it is what the
// next release will carry, so a dev-channel build names the release it leads to.
function resolveVersion(options) {
  if (options.version) return requireSemver(options.version, '--version');
  const ref = process.env.GITHUB_REF_NAME;
  if (ref && /^v\d/.test(ref)) return requireSemver(ref.slice(1), `tag ${ref}`);
  const manifest = fs.readFileSync(path.join(repoRoot, 'Cargo.toml'), 'utf8');
  const match = manifest.match(/^\s*version\s*=\s*"([^"]+)"/m);
  if (!match) fail('no workspace version in Cargo.toml');
  return requireSemver(match[1], 'Cargo.toml');
}

function semverTriple(value) {
  const match = value.match(/^(\d+)\.(\d+)\.(\d+)$/);
  return match ? [Number(match[1]), Number(match[2]), Number(match[3])] : null;
}

function requireSemver(value, origin) {
  if (!/^\d+\.\d+\.\d+$/.test(value)) {
    fail(`${origin} gives ${value}, which is not a bare major.minor.patch version`);
  }
  return value;
}

// ---------------------------------------------------------------- build

function buildTree({ target, treeDir, mirror, version, tag, sourceCommit, channel }) {
  fs.rmSync(treeDir, { recursive: true, force: true });
  fs.mkdirSync(treeDir, { recursive: true });

  const sourceRoot = path.join(repoRoot, target.sourceDir);
  for (const dir of target.copyDirs) {
    const from = path.join(sourceRoot, dir);
    if (!fs.existsSync(from)) continue;
    fs.cpSync(from, path.join(treeDir, dir), { recursive: true });
  }
  for (const glob of target.copyGlobs || []) {
    const suffix = glob.replace(/^\*/, '');
    for (const entry of fs.readdirSync(sourceRoot, { withFileTypes: true })) {
      if (entry.isFile() && entry.name.endsWith(suffix)) {
        fs.copyFileSync(path.join(sourceRoot, entry.name), path.join(treeDir, entry.name));
      }
    }
  }

  // A plugin manager regenerates help tags on install, so a copied one is
  // stale by definition.
  fs.rmSync(path.join(treeDir, 'doc', 'tags'), { force: true });

  fs.copyFileSync(path.join(repoRoot, 'LICENSE'), path.join(treeDir, 'LICENSE'));

  const ahMin = readAhMin(target);
  const substitutions = {
    '@VERSION@': version,
    '@TAG@': tag,
    '@MIRROR@': mirror,
    '@SOURCE_DIR@': target.sourceDir,
    '@SOURCE_COMMIT@': sourceCommit,
    '@SOURCE_COMMIT_SHORT@': sourceCommit.slice(0, 12),
    '@AH_MIN@': ahMin,
  };

  for (const [destination, templateName] of Object.entries(target.templates)) {
    const rendered = render(path.join(templateDir, templateName), substitutions);
    fs.writeFileSync(path.join(treeDir, destination), rendered);
  }
  // Release only. A luarocks version is `X.Y.Z-<revision>` and may not itself
  // contain a dash, so there is no spelling of `0.6.8-dev+gabc123` that
  // luarocks would accept — and rocks.nvim installs from a tag anyway, which a
  // dev-channel publish does not create.
  if (target.name === 'nvim' && channel === 'release') {
    const rendered = render(path.join(templateDir, 'nvim', 'rockspec.in'), substitutions);
    fs.writeFileSync(path.join(treeDir, `agent-harbor.nvim-${version}-1.rockspec`), rendered);
  }

  target.stamp({ treeDir, version });
}

function render(templatePath, substitutions) {
  let text = fs.readFileSync(templatePath, 'utf8');
  for (const [placeholder, value] of Object.entries(substitutions)) {
    text = text.split(placeholder).join(value);
  }
  return text;
}

// The `ah` floor each plugin declares, read back out of the plugin source so
// that this script cannot disagree with what the plugin will tell a user.
function readAhMin(target) {
  if (target.name === 'nvim') {
    const file = path.join(repoRoot, target.sourceDir, 'lua/agent-harbor/version.lua');
    const match = fs.readFileSync(file, 'utf8').match(/M\.ah_min\s*=\s*"([^"]+)"/);
    if (!match) fail(`no M.ah_min in ${path.relative(repoRoot, file)}`);
    return match[1];
  }
  const file = path.join(repoRoot, target.sourceDir, 'agent-harbor-version.el');
  const match = fs
    .readFileSync(file, 'utf8')
    .match(/\(defconst agent-harbor-ah-minimum-version\s+"([^"]+)"/);
  if (!match) fail(`no agent-harbor-ah-minimum-version in ${path.relative(repoRoot, file)}`);
  return match[1];
}

// The version a mirror checkout currently carries, read back out of the file
// the publisher stamps. Returns nil for a mirror that has never been published
// or whose stamp cannot be parsed, both of which mean "nothing to protect".
function publishedVersion(target, checkout) {
  const file =
    target.name === 'nvim'
      ? path.join(checkout, 'lua', 'agent-harbor', 'version.lua')
      : path.join(checkout, 'agent-harbor-version.el');
  if (!fs.existsSync(file)) return null;
  const text = fs.readFileSync(file, 'utf8');
  const match =
    target.name === 'nvim'
      ? text.match(/M\.version = "([^"]+)"/)
      : text.match(/\(defconst agent-harbor-version "([^"]+)"/);
  if (!match) return null;
  const triple = match[1].match(/^(\d+)\.(\d+)\.(\d+)$/);
  // Only a bare release version counts. A `-dev`/`snapshot` stamp is not a
  // release and must never block one.
  return triple ? [Number(triple[1]), Number(triple[2]), Number(triple[3])] : null;
}

function compareTriples(a, b) {
  for (let index = 0; index < 3; index += 1) {
    if (a[index] !== b[index]) return a[index] < b[index] ? -1 : 1;
  }
  return 0;
}

function stampNvim({ treeDir, version }) {
  const file = path.join(treeDir, 'lua', 'agent-harbor', 'version.lua');
  replaceOnce(file, /M\.version = "[^"]*"/, `M.version = "${version}"`);
}

function stampEmacs({ treeDir, version }) {
  replaceOnce(
    path.join(treeDir, 'agent-harbor-version.el'),
    /\(defconst agent-harbor-version "[^"]*"/,
    `(defconst agent-harbor-version "${version}"`,
  );
  // package.el reads the version from the main file's header, and MELPA checks
  // that the header exists; the defconst above is what the package itself
  // reports. Both are stamped, and `validateEmacs` asserts they agree.
  replaceOnce(path.join(treeDir, 'agent-harbor.el'), /^;; Version: .*$/m, `;; Version: ${version}`);
}

function replaceOnce(file, pattern, replacement) {
  const before = fs.readFileSync(file, 'utf8');
  const matches = before.match(new RegExp(pattern.source, pattern.flags.replace('g', '') + 'g'));
  if (!matches || matches.length !== 1) {
    fail(`expected exactly one ${pattern} in ${file}, found ${matches ? matches.length : 0}`);
  }
  fs.writeFileSync(file, before.replace(pattern, replacement));
}

// ------------------------------------------------------------- validate

function validateTree({ target, treeDir, version, semver, channel }) {
  for (const relative of target.requiredFiles) {
    const file = path.join(treeDir, relative);
    if (!fs.existsSync(file)) fail(`${target.name}: ${relative} is missing from the mirror tree`);
    if (fs.statSync(file).size === 0) fail(`${target.name}: ${relative} is empty`);
  }
  validateNoPlaceholders(target, treeDir);
  validateAhFloor(target, semver, channel);
  target.validate({ treeDir, version, channel });
}

function validateNoPlaceholders(target, treeDir) {
  for (const file of walk(treeDir)) {
    if (isBinary(file)) continue;
    const text = fs.readFileSync(file, 'utf8');
    for (const placeholder of PLACEHOLDERS) {
      if (text.includes(placeholder)) {
        fail(`${target.name}: ${path.relative(treeDir, file)} still contains ${placeholder}`);
      }
    }
  }
}

// A release may not claim a version older than the floor the plugin itself
// declares: that combination can never be satisfied, because the matching `ah`
// does not exist. It catches the case where a plugin starts calling a new `ah`
// surface, raises its floor, and the release it is published from is older.
function validateAhFloor(target, semver, channel) {
  if (channel !== 'release') return;
  const floor = readAhMin(target).split('.').map(Number);
  const got = semver.split('.').map(Number);
  for (let index = 0; index < 3; index += 1) {
    if (got[index] !== floor[index]) {
      if (got[index] < floor[index]) {
        fail(
          `${target.name}: publishing ${semver}, but the plugin requires ah >= ${floor.join('.')}; ` +
            'no release satisfies that. Lower the declared floor or publish from a later tag.',
        );
      }
      return;
    }
  }
}

function validateNvim({ treeDir, version, channel }) {
  requireTool('nvim', 'Neovim is needed to validate the Lua tree');

  // Loading every module in a clean Neovim is the check that catches a syntax
  // error or a stale `require` path, which no amount of file-presence
  // assertion would.
  const modules = walk(path.join(treeDir, 'lua'))
    .filter(file => file.endsWith('.lua'))
    .map(file =>
      path
        .relative(path.join(treeDir, 'lua'), file)
        .replace(/\.lua$/, '')
        .replace(/[/\\]init$/, '')
        .split(path.sep)
        .join('.'),
    );
  const lua = modules.map(module => `require("${module}")`).join(' ');
  run(
    'nvim',
    [
      '--headless',
      '--clean',
      '--cmd',
      `set rtp+=${treeDir}`,
      '-c',
      `lua ${lua}`,
      '-c',
      `helptags ${path.join(treeDir, 'doc')}`,
      '-c',
      'qa!',
    ],
    { cwd: treeDir, label: `loading ${modules.length} Lua modules and generating help tags` },
  );
  // `helptags` writes into the tree it validates; the mirror must not carry it.
  fs.rmSync(path.join(treeDir, 'doc', 'tags'), { force: true });

  const stamped = fs.readFileSync(path.join(treeDir, 'lua/agent-harbor/version.lua'), 'utf8');
  if (!stamped.includes(`M.version = "${version}"`)) {
    fail(`nvim: version.lua was not stamped with ${version}`);
  }
  if (/M\.version = "0\.0\.0-dev"/.test(stamped)) {
    fail('nvim: version.lua still assigns the development placeholder');
  }

  const rockspecs = fs.readdirSync(treeDir).filter(name => name.endsWith('.rockspec'));
  const wantRockspec = channel === 'release' ? 1 : 0;
  if (rockspecs.length !== wantRockspec) {
    fail(
      `nvim: expected ${wantRockspec} rockspec on the ${channel} channel, found ${rockspecs.length}`,
    );
  }
  if (rockspecs.length === 0) return;
  // A rockspec is Lua; `luafile` is the cheapest way to know it parses.
  run(
    'nvim',
    ['--headless', '--clean', '-c', `luafile ${path.join(treeDir, rockspecs[0])}`, '-c', 'qa!'],
    { cwd: treeDir, label: `parsing ${rockspecs[0]}` },
  );
}

function validateEmacs({ treeDir, version }) {
  requireTool('emacs', 'Emacs is needed to validate the Elisp tree');

  const files = fs
    .readdirSync(treeDir)
    .filter(name => name.endsWith('.el'))
    .sort();
  if (files.length < 2) fail(`emacs: only ${files.length} .el files in the mirror tree`);

  // The header and footer conventions MELPA enforces, checked here so that a
  // new file cannot reach a MELPA build without them. `package-lint` is not in
  // the dev shell; these are the rules of it that apply to our own tree.
  // Collected rather than failed on individually: a tree that is new to these
  // conventions has many of them at once, and reporting one per run turns a
  // single mechanical fix into as many round trips as there are files.
  const problems = [];
  for (const name of files) {
    const text = fs.readFileSync(path.join(treeDir, name), 'utf8');
    const feature = name.replace(/\.el$/, '');
    if (!text.startsWith(`;;; ${name} --- `)) {
      problems.push(`${name}: does not start with ";;; ${name} --- <summary>"`);
    }
    if (!text.includes('lexical-binding: t')) problems.push(`${name}: not lexical-binding`);
    if (!text.includes('SPDX-License-Identifier: AGPL-3.0-only')) {
      problems.push(`${name}: no SPDX license identifier`);
    }
    if (!text.includes(';;; Commentary:')) problems.push(`${name}: no ";;; Commentary:" section`);
    if (!text.includes(';;; Code:')) problems.push(`${name}: no ";;; Code:" section`);
    if (!text.includes(`(provide '${feature})`)) {
      problems.push(`${name}: does not (provide '${feature})`);
    }
    if (!text.trimEnd().endsWith(`;;; ${name} ends here`)) {
      problems.push(`${name}: does not end with ";;; ${name} ends here"`);
    }
  }
  if (problems.length > 0) {
    fail(`emacs: ${problems.length} MELPA header/footer problem(s):\n  ` + problems.join('\n  '));
  }

  const main = fs.readFileSync(path.join(treeDir, 'agent-harbor.el'), 'utf8');
  for (const header of ['Version:', 'Package-Requires:', 'URL:', 'Keywords:']) {
    if (!new RegExp(`^;; ${header} `, 'm').test(main)) {
      fail(`emacs: agent-harbor.el has no "${header}" header; MELPA requires it`);
    }
  }
  const headerVersion = main.match(/^;; Version: (.+)$/m)[1].trim();
  if (headerVersion !== version) {
    fail(`emacs: the Version header says ${headerVersion}, expected ${version}`);
  }
  const constVersion = fs
    .readFileSync(path.join(treeDir, 'agent-harbor-version.el'), 'utf8')
    .match(/\(defconst agent-harbor-version "([^"]+)"/)[1];
  if (constVersion !== headerVersion) {
    fail(
      `emacs: agent-harbor-version is ${constVersion} but the Version header is ${headerVersion}`,
    );
  }

  // Emacs is the only thing that can tell us the tree compiles, and that
  // `version-to-list` accepts the version we just stamped — which is why a
  // development build uses `snapshot` rather than a `-dev` suffix.
  run(
    'emacs',
    [
      '-Q',
      '--batch',
      '--eval',
      // `byte-compile-error-on-warn` is set rather than let-bound: it is a
      // bytecomp defvar, and a `let` in a `--eval` form binds it lexically
      // before bytecomp is loaded, which has no effect on the compiler.
      //
      // Warnings are failures because the tree compiles clean today, and the
      // install a user actually runs (`package-vc-install`) prints every one
      // of them — so a warning that reaches the mirror is a warning printed on
      // somebody's first use of the package. If a future Emacs introduces a
      // warning class that cannot be satisfied, this is the setting to relax,
      // deliberately rather than by accident.
      `(let ((default-directory ${elispString(treeDir)}))
         (require 'bytecomp)
         (setq byte-compile-error-on-warn t)
         (add-to-list 'load-path default-directory)
         (version-to-list ${elispString(version)})
         (dolist (file (directory-files default-directory t "\\\\.el\\\\'"))
           (unless (byte-compile-file file)
             (error "byte-compiling %s failed" file))))`,
    ],
    { cwd: treeDir, label: `byte-compiling ${files.length} Elisp files, warnings as errors` },
  );
  for (const file of walk(treeDir)) {
    if (file.endsWith('.elc')) fs.rmSync(file);
  }

  // Generate the autoloads file and load it in a fresh Emacs that has not
  // loaded the package. This is the only check that catches an `;;;###autoload`
  // cookie on a form referencing something defined in the file it came from:
  // the form is copied verbatim and evaluated before that file is loaded, so it
  // fails with a void-variable or void-function at every session start. Nothing
  // about byte-compiling the package reveals it, and the real
  // `package-vc-install` that did reveal it is not something a CI gate can run.
  const loaddefs = path.join(treeDir, 'agent-harbor-publish-autoloads.el');
  run(
    'emacs',
    [
      '-Q',
      '--batch',
      '--eval',
      `(progn
         (require 'loaddefs-gen)
         (loaddefs-generate ${elispString(treeDir)} ${elispString(loaddefs)}))`,
    ],
    { cwd: treeDir, label: 'generating the autoloads file' },
  );
  run('emacs', ['-Q', '--batch', '--eval', `(load ${elispString(loaddefs)} nil t)`], {
    cwd: treeDir,
    label: 'loading the autoloads file without the package',
  });
  fs.rmSync(loaddefs, { force: true });
}

// --------------------------------------------------------------- publish

function publish({
  target,
  treeDir,
  mirror,
  versionString,
  tag,
  channel,
  sourceCommit,
  dryRun,
  noTag,
  workRoot,
}) {
  const branch = channel === 'release' ? null : 'dev';
  const checkout = path.join(workRoot, `${target.name}-checkout`);
  fs.rmSync(checkout, { recursive: true, force: true });

  const token = pushToken();
  const url = token
    ? `https://x-access-token:${token}@github.com/${mirror}.git`
    : `https://github.com/${mirror}.git`;

  console.log(`\n== ${mirror}: cloning`);
  const cloneArgs = ['clone', '--quiet', url, checkout];
  if (branch) cloneArgs.splice(2, 0, '--branch', branch, '--single-branch');
  const clone = spawnSync('git', cloneArgs, { encoding: 'utf8' });
  if (clone.status !== 0) {
    if (branch && /Remote branch .* not found/.test(clone.stderr || '')) {
      // First dev-channel publish: branch off the default branch instead.
      run('git', ['clone', '--quiet', url, checkout], { label: `cloning ${mirror}` });
      run('git', ['checkout', '-B', branch], { cwd: checkout, label: `creating ${branch}` });
    } else if (/not found|does not exist|Repository not found/i.test(clone.stderr || '')) {
      fail(
        `${mirror} is not reachable: ${(clone.stderr || '').trim()}\n` +
          'Create the repository (public, empty) and give the push token contents:write on it.',
      );
    } else {
      fail(`cloning ${mirror} failed: ${(clone.stderr || '').trim()}`);
    }
  }

  // An empty repository clones with no commits and no branch; name the branch
  // before the first commit rather than inheriting whatever git defaults to.
  const headless =
    spawnSync('git', ['rev-parse', '--verify', 'HEAD'], {
      cwd: checkout,
      encoding: 'utf8',
    }).status !== 0;
  if (headless) {
    run('git', ['checkout', '-B', branch || 'main'], { cwd: checkout, label: 'naming the branch' });
  }

  // Publishing an older release than the mirror already carries must not move
  // the branch: re-running a failed older release job, or tagging out of
  // order, would otherwise rewind every user tracking the default branch from
  // the newest plugin to an older one. The tag is still worth creating -- that
  // is the whole point of such a re-run -- so the content is committed on a
  // detached HEAD and only the tag is pushed.
  let tagOnly = false;
  if (channel === 'release' && !noTag) {
    const already = publishedVersion(target, checkout);
    const publishing = semverTriple(versionString);
    if (already && publishing && compareTriples(publishing, already) < 0) {
      tagOnly = true;
      console.log(
        `   ${mirror} already carries ${already.join('.')}, newer than ${versionString}: ` +
          'tagging without moving the branch',
      );
      run('git', ['checkout', '--quiet', '--detach'], {
        cwd: checkout,
        label: 'detaching HEAD',
      });
    }
  }

  syncInto(treeDir, checkout);

  run('git', ['add', '-A'], { cwd: checkout });
  const dirty = spawnSync('git', ['diff', '--cached', '--stat'], {
    cwd: checkout,
    encoding: 'utf8',
  }).stdout;
  if (!dirty.trim()) {
    console.log(`   no change; ${mirror} already matches ${sourceCommit.slice(0, 12)}`);
    if (channel === 'release') maybeTag({ checkout, tag, dryRun, noTag, mirror });
    return;
  }
  console.log(dirty.trimEnd());

  if (dryRun) {
    console.log(
      tagOnly
        ? `   dry run: would commit the above on a detached HEAD and push only ${tag}`
        : `   dry run: would commit and push the above to ${mirror}`,
    );
    return;
  }

  run('git', ['config', 'user.name', 'agent-harbor-bot'], { cwd: checkout });
  run('git', ['config', 'user.email', 'bot@agent-harbor.com'], { cwd: checkout });
  const subject =
    channel !== 'release'
      ? `dev: sync from ${sourceCommit.slice(0, 12)}`
      : noTag
        ? `publish: ${versionString} (untagged)`
        : `release: ${versionString}`;
  run(
    'git',
    [
      'commit',
      '--quiet',
      '-m',
      `${subject}\n\nGenerated from ${target.sourceDir} in agent-harbor/agent-harbor.\nSource commit: ${sourceCommit}\n\nDo not commit here; this repository is rewritten on every release.`,
    ],
    { cwd: checkout, label: 'committing' },
  );
  if (tagOnly) {
    maybeTag({ checkout, tag, dryRun, noTag, mirror });
    return;
  }
  const head = capture('git', ['rev-parse', '--abbrev-ref', 'HEAD'], checkout);
  run('git', ['push', 'origin', `HEAD:refs/heads/${head}`], {
    cwd: checkout,
    label: `pushing ${head} to ${mirror}`,
  });
  if (channel === 'release') maybeTag({ checkout, tag, dryRun, noTag, mirror });
}

// A release tag is what `lazy.nvim`'s `version = "*"` and MELPA Stable both
// resolve against, so it is the actual deliverable of a release publish.
function maybeTag({ checkout, tag, dryRun, noTag, mirror }) {
  // Seeding a mirror publishes the content of an unreleased tree. Tagging it
  // would announce a release that does not exist, and would pin the tag to a
  // seed commit that the real release then supersedes without being able to
  // move the tag. So the tag is the release workflow's to create, from the
  // monorepo tag that caused it.
  if (noTag) {
    console.log(`   --no-tag: leaving ${tag} for the release workflow to create`);
    return;
  }
  const exists =
    spawnSync('git', ['rev-parse', '--verify', `refs/tags/${tag}`], {
      cwd: checkout,
      encoding: 'utf8',
    }).status === 0;
  if (exists) {
    console.log(`   ${tag} already exists in ${mirror}; leaving it alone`);
    return;
  }
  if (dryRun) {
    console.log(`   dry run: would tag ${tag}`);
    return;
  }
  run('git', ['tag', '-a', tag, '-m', `Agent Harbor ${tag}`], {
    cwd: checkout,
    label: `tagging ${tag}`,
  });
  run('git', ['push', 'origin', `refs/tags/${tag}`], { cwd: checkout, label: `pushing ${tag}` });
}

// Replace the tracked content wholesale while keeping `.git`. rsync is the
// obvious tool and is in the dev shell; the fallback keeps the script usable
// without it, because a publish failing for want of rsync would be absurd.
function syncInto(treeDir, checkout) {
  if (hasTool('rsync')) {
    run('rsync', ['-a', '--delete', '--exclude=.git', `${treeDir}/`, `${checkout}/`], {
      label: 'syncing the built tree',
    });
    return;
  }
  for (const entry of fs.readdirSync(checkout)) {
    if (entry === '.git') continue;
    fs.rmSync(path.join(checkout, entry), { recursive: true, force: true });
  }
  for (const entry of fs.readdirSync(treeDir)) {
    fs.cpSync(path.join(treeDir, entry), path.join(checkout, entry), { recursive: true });
  }
}

function pushToken() {
  for (const name of ['MIRROR_PUSH_TOKEN', 'GH_TOKEN', 'GITHUB_TOKEN']) {
    if (process.env[name]) return process.env[name];
  }
  if (hasTool('gh')) {
    const result = spawnSync('gh', ['auth', 'token'], { encoding: 'utf8' });
    if (result.status === 0 && result.stdout.trim()) return result.stdout.trim();
  }
  return null;
}

// ----------------------------------------------------------------- util

function walk(dir) {
  if (!fs.existsSync(dir)) return [];
  const out = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === '.git') continue;
      out.push(...walk(full));
    } else if (entry.isFile()) {
      out.push(full);
    }
  }
  return out;
}

function countFiles(dir) {
  return walk(dir).length;
}

function isBinary(file) {
  return /\.(png|jpe?g|gif|ico|woff2?|ttf|otf|zip|gz|elc)$/i.test(file);
}

function elispString(value) {
  return `"${value.split('\\').join('\\\\').split('"').join('\\"')}"`;
}

function hasTool(name) {
  return spawnSync('sh', ['-c', `command -v ${name}`], { encoding: 'utf8' }).status === 0;
}

function requireTool(name, why) {
  if (!hasTool(name)) fail(`${name} is not on PATH. ${why}; run inside \`nix develop\`.`);
}

function run(command, args, { cwd = repoRoot, label } = {}) {
  const result = spawnSync(command, args, { cwd, stdio: 'pipe', encoding: 'utf8' });
  if (result.status !== 0) {
    const detail = [result.stdout, result.stderr].filter(Boolean).join('\n').trim();
    fail(`${label || `${command} ${args.join(' ')}`} failed:\n${detail}`);
  }
  if (label) console.log(`   ${label}: ok`);
  return result.stdout;
}

function capture(command, args, cwd) {
  const result = spawnSync(command, args, { cwd, encoding: 'utf8' });
  if (result.status !== 0) fail(`${command} ${args.join(' ')} failed: ${result.stderr}`);
  return result.stdout.trim();
}

function fail(message) {
  console.error(`error: ${message}`);
  process.exit(1);
}
