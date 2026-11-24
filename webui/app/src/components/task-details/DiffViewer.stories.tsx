/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for DiffViewer.
 *
 * Demonstrates unified diff rendering with syntax highlighting,
 * intra-line character-level diffs, hunk expanders, lazy loading,
 * and file-level addition/deletion scenarios.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { DiffViewer } from '@agent-harbor/webui-shared/components/task-details/DiffViewer';

export default {
  title: 'Components/TaskDetails/DiffViewer',
  component: DiffViewer,

  parameters: {
    layout: 'padded',
  },

  decorators: [
    (Story: () => any) => (
      <div class="mx-auto w-full max-w-4xl overflow-hidden rounded-xl border border-bdr-interactive bg-surface-elevated">
        <Story />
      </div>
    ),
  ],

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof DiffViewer>;

type Story = StoryObj<typeof DiffViewer>;

// =============================================================================
// Diff content fixtures
// =============================================================================

const simpleDiff = `@@ -1,5 +1,7 @@
 import { Router } from '@solidjs/router';
-import { createSignal } from 'solid-js';
+import { createSignal, createMemo } from 'solid-js';
+import { useSession } from './contexts/SessionContext';

 export default function App() {
-  const [count, setCount] = createSignal(0);
+  const [count, setCount] = createSignal(0);
+  const session = useSession();
   return <div>{count()}</div>;
 }`;

const intraLineDiff = `@@ -3,7 +3,7 @@
 import { formatDate } from '../utils/date';

 export function UserCard(props: UserCardProps) {
-  const displayName = () => props.user.firstName + ' ' + props.user.lastName;
+  const displayName = () => props.user.givenName + ' ' + props.user.familyName;
-  const avatarUrl = () => \`https://avatars.example.com/\${props.user.id}?size=64\`;
+  const avatarUrl = () => \`https://cdn.example.com/avatars/\${props.user.id}?size=128\`;
   const joinDate = () => formatDate(props.user.createdAt);
 }`;

const multiHunkDiff = `@@ -1,6 +1,6 @@
 import express from 'express';
-const app = express();
+const app = express.default();

 app.get('/', (req, res) => {
-  res.send('Hello');
+  res.json({ message: 'Hello' });
 });
@@ -15,4 +15,6 @@
 app.listen(3000, () => {
   console.log('Server started');
+  console.log('Port: 3000');
+  console.log('Environment:', process.env.NODE_ENV);
 });`;

const largeDiffLines: string[] = [];
largeDiffLines.push('@@ -1,60 +1,70 @@');
for (let i = 1; i <= 30; i++) {
  largeDiffLines.push(` // context line ${i}`);
}
largeDiffLines.push('-  const oldConfig = loadConfig("legacy.json");');
largeDiffLines.push('+  const newConfig = loadConfig("config.toml");');
for (let i = 31; i <= 50; i++) {
  largeDiffLines.push(` // context line ${i}`);
}
largeDiffLines.push('@@ -80,20 +90,30 @@');
for (let i = 0; i < 10; i++) {
  largeDiffLines.push(`-  fn deprecated_method_${i}() -> Result<(), Error> { Ok(()) }`);
  largeDiffLines.push(`+  fn updated_method_${i}() -> Result<(), Box<dyn Error>> { Ok(()) }`);
}
for (let i = 51; i <= 70; i++) {
  largeDiffLines.push(` // trailing context ${i}`);
}
const largeDiff = largeDiffLines.join('\n');

const addedFileDiff = `@@ -0,0 +1,18 @@
+use std::collections::HashMap;
+use std::io;
+
+/// Registry that maps provider names to endpoint URLs.
+pub struct ProviderRegistry {
+    providers: HashMap<String, String>,
+}
+
+impl ProviderRegistry {
+    pub fn new() -> Self {
+        Self {
+            providers: HashMap::new(),
+        }
+    }
+
+    pub fn register(&mut self, name: String, url: String) {
+        self.providers.insert(name, url);
+    }
+}`;

const deletedFileDiff = `@@ -1,14 +0,0 @@
-use std::env;
-use std::process;
-
-/// Legacy configuration loader -- replaced by config.toml support.
-pub fn load_legacy_config() -> Result<String, io::Error> {
-    let path = env::var("CONFIG_PATH")
-        .unwrap_or_else(|_| "config.json".to_string());
-    let contents = std::fs::read_to_string(&path)?;
-    Ok(contents)
-}
-
-pub fn validate_config(raw: &str) -> bool {
-    !raw.is_empty()
-}`;

// =============================================================================
// Stories
// =============================================================================

/**
 * A small diff with one hunk showing a few additions and deletions.
 * Demonstrates basic line-level coloring with green/red backgrounds.
 */
export const SimpleChange: Story = {
  args: {
    content: simpleDiff,
  },
};

/**
 * A diff with paired deletion/addition lines that trigger intra-line
 * character-level highlighting. Changed portions within each line are
 * rendered with brighter background colors.
 */
export const IntraLineHighlighting: Story = {
  args: {
    content: intraLineDiff,
  },
};

/**
 * A diff with multiple hunk headers, demonstrating the HunkExpander
 * separator between discontinuous sections of the file.
 */
export const MultipleHunks: Story = {
  args: {
    content: multiHunkDiff,
  },
};

/**
 * A longer diff that exceeds the lazy-loading threshold (100 lines).
 * The component shows an initial batch and provides a "Load more" button
 * for the remaining lines.
 */
export const LargeDiff: Story = {
  args: {
    content: largeDiff,
    lazyLoad: true,
    initialLines: 50,
    batchSize: 30,
  },
};

/**
 * An entirely new file where every line is an addition.
 * Demonstrates the all-green rendering for newly created files.
 */
export const AddedFile: Story = {
  args: {
    content: addedFileDiff,
  },
};

/**
 * An entirely deleted file where every line is a deletion.
 * Demonstrates the all-red rendering for removed files.
 */
export const DeletedFile: Story = {
  args: {
    content: deletedFileDiff,
  },
};
