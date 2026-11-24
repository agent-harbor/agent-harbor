/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for OutputInspectionModal.
 *
 * These stories render OutputInspectionModal directly with hardcoded props,
 * demonstrating various output inspection scenarios.
 *
 * States covered:
 * - Simple stdout output
 * - Mixed stdout/stderr output
 * - Stderr only output
 * - Long output with scrolling
 * - Binary/hex content
 * - Success exit code
 * - Failure exit code
 * - Empty output
 * - Large output
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { OutputInspectionModal, type OutputLine } from './OutputInspectionModal';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/OutputInspectionModal',
  component: OutputInspectionModal,

  parameters: {
    layout: 'fullscreen',
  },

  // The page canvas of the selected theme under the backdrop, so a light
  // dialog is seen over a light page (POP-20), as in the app.
  decorators: [
    (Story: () => any) => (
      <div class="relative h-screen w-full bg-surface-page">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof OutputInspectionModal>;

type Story = StoryObj<typeof OutputInspectionModal>;

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Creates an array of OutputLine objects from a simple string.
 */
function createLines(content: string, isStderr = false): OutputLine[] {
  return content.split('\n').map(line => ({ content: line, isStderr }));
}

/**
 * Creates mixed stdout/stderr output.
 */
function createMixedOutput(lines: Array<{ content: string; isStderr?: boolean }>): OutputLine[] {
  return lines.map(line => ({
    content: line.content,
    isStderr: line.isStderr ?? false,
  }));
}

// =============================================================================
// Stories
// =============================================================================

/**
 * Simple stdout output.
 * Basic command output with no errors.
 */
export const SimpleStdout: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'echo "Hello, World!"',
    lines: createLines('Hello, World!'),
    totalBytes: 14,
    exitCode: 0,
  },
};

/**
 * Multiple lines of stdout.
 * Command output with several lines.
 */
export const MultiLineStdout: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'ls -la',
    lines: createLines(`total 48
drwxr-xr-x  12 user  staff   384 Jan 15 10:30 .
drwxr-xr-x   8 user  staff   256 Jan 15 10:30 ..
-rw-r--r--   1 user  staff    45 Jan 15 10:30 .gitignore
-rw-r--r--   1 user  staff  1234 Jan 15 10:30 package.json
-rw-r--r--   1 user  staff   892 Jan 15 10:30 tsconfig.json
drwxr-xr-x   5 user  staff   160 Jan 15 10:30 src
drwxr-xr-x   3 user  staff    96 Jan 15 10:30 node_modules`),
    totalBytes: 423,
    exitCode: 0,
  },
};

/**
 * Mixed stdout and stderr output.
 * Shows stderr gutter indicator for error lines.
 */
export const MixedStdoutStderr: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'npm install',
    lines: createMixedOutput([
      { content: 'npm WARN deprecated package@1.0.0: This package is deprecated', isStderr: true },
      { content: 'npm WARN deprecated another@2.0.0: Please upgrade', isStderr: true },
      { content: '' },
      { content: 'added 145 packages in 3.2s' },
      { content: '' },
      { content: '12 packages are looking for funding' },
      { content: '  run `npm fund` for details' },
    ]),
    totalBytes: 256,
    exitCode: 0,
  },
};

/**
 * Stderr only output.
 * All output is from stderr (error).
 */
export const StderrOnly: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'cat nonexistent.txt',
    lines: createLines('cat: nonexistent.txt: No such file or directory', true),
    totalBytes: 48,
    exitCode: 1,
  },
};

/**
 * Build failure output.
 * Compilation errors with stderr highlighting.
 */
export const BuildFailure: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'cargo build',
    lines: createMixedOutput([
      { content: '   Compiling my-project v0.1.0 (/home/user/project)' },
      { content: 'error[E0308]: mismatched types', isStderr: true },
      { content: '  --> src/main.rs:10:5', isStderr: true },
      { content: '   |', isStderr: true },
      { content: '10 |     let x: i32 = "hello";', isStderr: true },
      { content: '   |         ---   ^^^^^^^ expected `i32`, found `&str`', isStderr: true },
      { content: '   |         |', isStderr: true },
      { content: '   |         expected due to this', isStderr: true },
      { content: '', isStderr: true },
      { content: 'error: aborting due to previous error', isStderr: true },
      { content: '', isStderr: true },
      {
        content: 'For more information about this error, try `rustc --explain E0308`.',
        isStderr: true,
      },
      { content: 'error: could not compile `my-project`', isStderr: true },
    ]),
    totalBytes: 512,
    exitCode: 101,
  },
};

/**
 * Test output with mixed results.
 * Shows test run with some failures.
 */
export const TestOutput: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'npm test',
    lines: createMixedOutput([
      { content: '> my-project@1.0.0 test' },
      { content: '> jest' },
      { content: '' },
      { content: ' PASS  src/utils.test.ts' },
      { content: ' PASS  src/helpers.test.ts' },
      { content: ' FAIL  src/api.test.ts', isStderr: true },
      { content: '  ● API › should handle errors', isStderr: true },
      { content: '', isStderr: true },
      { content: '    expect(received).toBe(expected) // Object.is equality', isStderr: true },
      { content: '', isStderr: true },
      { content: '    Expected: 200', isStderr: true },
      { content: '    Received: 500', isStderr: true },
      { content: '', isStderr: true },
      { content: '      12 |   const response = await api.get("/data");', isStderr: true },
      { content: '    > 13 |   expect(response.status).toBe(200);', isStderr: true },
      { content: '         |                           ^', isStderr: true },
      { content: '' },
      { content: 'Test Suites: 1 failed, 2 passed, 3 total' },
      { content: 'Tests:       1 failed, 15 passed, 16 total' },
      { content: 'Time:        2.345s' },
    ]),
    totalBytes: 768,
    exitCode: 1,
  },
};

/**
 * Long scrollable output.
 * Demonstrates scrolling behavior.
 */
export const LongOutput: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'find . -type f -name "*.ts"',
    lines: createLines(
      Array.from({ length: 100 }, (_, i) => `./src/components/feature${i}/Component${i}.ts`).join(
        '\n',
      ),
    ),
    totalBytes: 4500,
    exitCode: 0,
  },
};

/**
 * Git log output.
 * Shows formatted git output.
 */
export const GitLogOutput: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'git log --oneline -10',
    lines: createLines(`a1b2c3d Fix: resolve authentication issue
e4f5g6h Feat: add new dashboard component
i7j8k9l Refactor: simplify API layer
m0n1o2p Docs: update README with examples
q3r4s5t Test: add integration tests
u6v7w8x Chore: update dependencies
y9z0a1b Fix: handle edge case in parser
c2d3e4f Feat: implement caching layer
g5h6i7j Style: format code with prettier
k8l9m0n Perf: optimize database queries`),
    totalBytes: 420,
    exitCode: 0,
  },
};

/**
 * Empty output.
 * Command produced no output.
 */
export const EmptyOutput: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'touch newfile.txt',
    lines: [],
    totalBytes: 0,
    exitCode: 0,
  },
};

/**
 * Binary-like content.
 * Shows hex view for non-text content.
 */
export const BinaryContent: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'hexdump -C file.bin',
    lines:
      createLines(`00000000  7f 45 4c 46 02 01 01 00  00 00 00 00 00 00 00 00  |.ELF............|
00000010  03 00 3e 00 01 00 00 00  40 10 00 00 00 00 00 00  |..>.....@.......|
00000020  40 00 00 00 00 00 00 00  98 39 00 00 00 00 00 00  |@........9......|
00000030  00 00 00 00 40 00 38 00  0d 00 40 00 1f 00 1e 00  |....@.8...@.....|
00000040  06 00 00 00 04 00 00 00  40 00 00 00 00 00 00 00  |........@.......|
00000050  40 00 00 00 00 00 00 00  40 00 00 00 00 00 00 00  |@.......@.......|`),
    totalBytes: 512,
    exitCode: 0,
  },
};

/**
 * Docker build output.
 * Typical CI/CD output with build steps.
 */
export const DockerBuildOutput: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'docker build -t myapp .',
    lines: createMixedOutput([
      { content: '[+] Building 45.2s (12/12) FINISHED' },
      { content: ' => [internal] load build definition from Dockerfile                    0.0s' },
      { content: ' => => transferring dockerfile: 1.23kB                                  0.0s' },
      { content: ' => [internal] load .dockerignore                                       0.0s' },
      { content: ' => => transferring context: 234B                                       0.0s' },
      { content: ' => [internal] load metadata for docker.io/library/node:18-alpine       2.1s' },
      { content: ' => [1/7] FROM docker.io/library/node:18-alpine@sha256:abc123...        0.0s' },
      { content: ' => [internal] load build context                                       0.1s' },
      { content: ' => => transferring context: 1.45MB                                     0.1s' },
      { content: ' => CACHED [2/7] WORKDIR /app                                           0.0s' },
      { content: ' => CACHED [3/7] COPY package*.json ./                                  0.0s' },
      { content: ' => [4/7] RUN npm ci --only=production                                 32.5s' },
      { content: ' => [5/7] COPY . .                                                      0.3s' },
      { content: ' => [6/7] RUN npm run build                                             8.2s' },
      { content: ' => [7/7] RUN npm prune --production                                    1.8s' },
      { content: ' => exporting to image                                                  0.2s' },
      { content: ' => => exporting layers                                                 0.2s' },
      { content: ' => => writing image sha256:def456...                                   0.0s' },
      { content: ' => => naming to docker.io/library/myapp                                0.0s' },
      { content: '' },
      { content: "What's Next?" },
      {
        content:
          '  View summary of image vulnerabilities and recommendations → docker scout quickview',
      },
    ]),
    totalBytes: 1536,
    exitCode: 0,
  },
};

/**
 * Permission denied error.
 * Common error scenario.
 */
export const PermissionDenied: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'rm -rf /system/protected',
    lines: createLines("rm: cannot remove '/system/protected': Permission denied", true),
    totalBytes: 58,
    exitCode: 1,
  },
};

/**
 * Verbose output with many stderr warnings.
 * Mixed output with many warning lines.
 */
export const VerboseWithWarnings: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'npm run build',
    lines: createMixedOutput([
      { content: '> my-app@1.0.0 build' },
      { content: '> vite build' },
      { content: '' },
      { content: 'vite v5.0.0 building for production...' },
      { content: 'transforming...' },
      { content: '[WARN] Some import statement is not recognized', isStderr: true },
      { content: '[WARN] Using deprecated API in component.tsx', isStderr: true },
      { content: '[WARN] Large bundle size detected', isStderr: true },
      { content: '' },
      { content: '✓ 234 modules transformed.' },
      { content: 'rendering chunks...' },
      { content: 'computing gzip size...' },
      { content: '' },
      { content: 'dist/index.html                  0.45 kB │ gzip:  0.29 kB' },
      { content: 'dist/assets/index-abc123.css    24.50 kB │ gzip:  5.10 kB' },
      { content: 'dist/assets/index-def456.js    156.32 kB │ gzip: 49.20 kB' },
      { content: '' },
      { content: '✓ built in 3.45s' },
    ]),
    totalBytes: 892,
    exitCode: 0,
  },
};

/**
 * JSON API response.
 * Shows formatted JSON output.
 */
export const JsonOutput: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'curl -s https://api.example.com/data | jq .',
    lines: createLines(`{
  "status": "success",
  "data": {
    "id": "12345",
    "name": "Example Item",
    "metadata": {
      "created": "2024-01-15T10:30:00Z",
      "updated": "2024-01-15T14:45:00Z",
      "version": 3
    },
    "tags": ["important", "reviewed", "approved"],
    "stats": {
      "views": 1234,
      "likes": 89,
      "shares": 23
    }
  }
}`),
    totalBytes: 384,
    exitCode: 0,
  },
};

/**
 * Signal terminated process.
 * Process killed with signal.
 */
export const SignalTerminated: Story = {
  args: {
    isOpen: true,
    onClose: () => {},
    command: 'sleep 1000',
    lines: createLines('Terminated by signal 15 (SIGTERM)', true),
    totalBytes: 34,
    exitCode: 143,
  },
};
