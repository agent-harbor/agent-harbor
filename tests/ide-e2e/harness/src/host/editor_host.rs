// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub use tui_testing::vt100::Screen;

/// Cross-editor control plane for terminal-rendered editor sidebars.
///
/// Implementations are editor-specific. Emacs and Vim/Neovim hosts send PTY
/// input for `keys`, translate high-level commands in `execute`, and use their
/// RPC side channel for `eval_json`.
#[async_trait]
pub trait EditorHost: Send {
    /// Send keystrokes to the editor's PTY.
    async fn keys(&mut self, keys: &str) -> Result<()>;

    /// Execute a user-visible editor command.
    async fn execute(&mut self, command: &str) -> Result<()>;

    /// Evaluate an expression in the editor and return JSON.
    async fn eval_json(&mut self, expr: &str) -> Result<Value>;

    /// Evaluate an expression in the editor and deserialize the JSON result.
    async fn eval<T>(&mut self, expr: &str) -> Result<T>
    where
        T: DeserializeOwned + Send,
        Self: Sized,
    {
        let value = self.eval_json(expr).await?;
        serde_json::from_value(value)
            .with_context(|| format!("deserializing editor eval result for expression `{expr}`"))
    }

    /// Read the current vt100-parsed screen.
    fn screen(&self) -> &Screen;

    /// Read a normalized screen representation for stable snapshots.
    fn normalized_screen(&self) -> String;
}
