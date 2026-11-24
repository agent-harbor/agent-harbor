/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for FileDiff.
 *
 * Demonstrates the file-level diff header with status badges,
 * navigation buttons (Previous/Next), the "Load Full File" button,
 * and different file statuses (modified, added, deleted).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { FileDiff } from '@agent-harbor/webui-shared/components/task-details/FileDiff';
import type { ModifiedFile } from '@agent-harbor/webui-shared/components/task-details/file-types';

export default {
  title: 'Components/TaskDetails/FileDiff',
  component: FileDiff,

  parameters: {
    layout: 'centered',
  },

  decorators: [
    (Story: () => any) => (
      // A definite width: in the centered layout a `w-full` box shrinks to its content.
      <div class="w-[48rem] max-w-[calc(100vw-2rem)] bg-surface-card rounded-xl border border-bdr overflow-hidden">
        <Story />
      </div>
    ),
  ],

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof FileDiff>;

type Story = StoryObj<typeof FileDiff>;

// =============================================================================
// File fixtures
// =============================================================================

const modifiedFile: ModifiedFile = {
  id: 'f1',
  path: 'src/handlers/auth.rs',
  status: 'modified',
  linesAdded: 12,
  linesRemoved: 5,
};

const addedFile: ModifiedFile = {
  id: 'f2',
  path: 'src/providers/registry.rs',
  status: 'added',
  linesAdded: 18,
  linesRemoved: 0,
};

const deletedFile: ModifiedFile = {
  id: 'f3',
  path: 'src/legacy/config_loader.rs',
  status: 'deleted',
  linesAdded: 0,
  linesRemoved: 14,
};

// =============================================================================
// Diff content fixtures
// =============================================================================

const modifiedDiffContent = `@@ -8,10 +8,15 @@
 use axum::extract::State;
 use axum::response::Json;
-use crate::auth::verify_token;
+use crate::auth::{verify_token, refresh_token};
+use crate::session::SessionStore;

 pub async fn login(
     State(state): State<AppState>,
     Json(payload): Json<LoginRequest>,
-) -> Result<Json<LoginResponse>, StatusCode> {
-    let token = verify_token(&payload.credentials)?;
-    Ok(Json(LoginResponse { token }))
+) -> Result<Json<LoginResponse>, AppError> {
+    let token = verify_token(&payload.credentials)
+        .map_err(|e| AppError::unauthorized(e))?;
+    let session = state.sessions.create(token.user_id).await?;
+    Ok(Json(LoginResponse {
+        token: token.value,
+        session_id: session.id,
+    }))
 }`;

const addedDiffContent = `@@ -0,0 +1,18 @@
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

const deletedDiffContent = `@@ -1,14 +0,0 @@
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
// Callbacks
// =============================================================================

const noop = () => {};
const logNavigate = (direction: 'prev' | 'next', idx: number) =>
  console.log(`[FileDiff story] navigate ${direction} from index ${idx}`);
const logLoadFull = (file: ModifiedFile) =>
  console.log(`[FileDiff story] load full file: ${file.path}`);

// =============================================================================
// Stories
// =============================================================================

/**
 * A modified file showing the status badge, line counts,
 * and diff content with both additions and deletions.
 */
export const ModifiedFileStory: Story = {
  name: 'Modified File',
  args: {
    file: modifiedFile,
    index: 1,
    totalFiles: 3,
    onNavigate: logNavigate,
    onLoadFullFile: logLoadFull,
    diffContent: modifiedDiffContent,
  },
};

/**
 * A newly added file where all lines are additions.
 * The status badge shows "Added" with green styling.
 */
export const AddedFileStory: Story = {
  name: 'Added File',
  args: {
    file: addedFile,
    index: 0,
    totalFiles: 3,
    onNavigate: logNavigate,
    onLoadFullFile: logLoadFull,
    diffContent: addedDiffContent,
  },
};

/**
 * A deleted file where all lines are deletions.
 * The status badge shows "Deleted" with red styling.
 */
export const DeletedFileStory: Story = {
  name: 'Deleted File',
  args: {
    file: deletedFile,
    index: 2,
    totalFiles: 3,
    onNavigate: logNavigate,
    onLoadFullFile: logLoadFull,
    diffContent: deletedDiffContent,
  },
};

/**
 * Demonstrates Previous/Next button states.
 * - First file (index 0): Previous is disabled, Next is enabled.
 * - Middle file: both buttons are enabled (see ModifiedFileStory above).
 * - Last file: Previous is enabled, Next is disabled.
 */
export const WithNavigation: Story = {
  name: 'Navigation (First File)',
  args: {
    file: { ...modifiedFile, path: 'src/main.rs' },
    index: 0,
    totalFiles: 4,
    onNavigate: logNavigate,
    onLoadFullFile: logLoadFull,
    diffContent: modifiedDiffContent,
  },
};

/** The whole file "Load Full File" fetched, shown under the diff (RSB-40). */
const FULL_FILE_TEXT = [
  "import { AuthConfig } from './config';",
  "import { createToken, refreshToken } from './token';",
  "import { TokenStore } from './store';",
  '',
  'export async function authenticate(config: AuthConfig): Promise<Token> {',
  '  const tokenStore = new TokenStore(config.storePath);',
  '  const existing = await tokenStore.load();',
  '  if (existing && !existing.isExpired()) return existing;',
  '  return createToken(config.clientId, config.secret);',
  '}',
].join('\n');

/**
 * After "Load Full File": the file's whole text in an inset block under the
 * diff (its type, size and the text).
 */
export const LoadFullFile: Story = {
  args: {
    file: modifiedFile,
    index: 0,
    totalFiles: 1,
    onNavigate: noop,
    onLoadFullFile: logLoadFull,
    diffContent: modifiedDiffContent,
    preview: {
      loading: false,
      metadata: { binary: false, contentType: 'text/typescript', sizeBytes: FULL_FILE_TEXT.length },
      text: FULL_FILE_TEXT,
      bytesLoaded: FULL_FILE_TEXT.length,
    },
  },
};

/**
 * Mirrors the live Task Details side panel where generated review-session
 * paths can be long while navigation and file-loading controls still need
 * to remain readable.
 */
export const LongPathNarrowPanel: Story = {
  name: 'Long Path in Narrow Panel',
  decorators: [
    (Story: () => any) => (
      <div class="w-[28rem] overflow-hidden rounded-lg border border-bdr bg-surface-card">
        <Story />
      </div>
    ),
  ],
  args: {
    file: {
      ...modifiedFile,
      path: 'crates/ah-vm-lifecycle/tests/manager_and_reconcile.rs',
      linesAdded: 45,
      linesRemoved: 0,
    },
    index: 0,
    totalFiles: 1,
    onNavigate: noop,
    onLoadFullFile: logLoadFull,
    diffContent: modifiedDiffContent,
  },
};
