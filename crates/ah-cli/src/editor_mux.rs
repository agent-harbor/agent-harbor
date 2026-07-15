// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Editor-facing multiplexer dispatch helpers.
//!
//! This command is intentionally small: editor plugins resolve daemon task and
//! branch metadata, then ask the Rust multiplexer adapter to open a host-native
//! editor/client process rooted at the selected branch workspace.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_mux_core::{CommandOptions, Multiplexer, SplitDirection, WindowOptions};
use ah_tui::click_to_open::EditorPlacement;
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};

#[derive(Debug, Clone, Args)]
pub struct EditorMuxArgs {
    #[command(subcommand)]
    pub command: EditorMuxCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum EditorMuxCommand {
    /// Open an editor/client command in a new host-native instance.
    OpenNew(OpenNewArgs),
}

#[derive(Debug, Clone, Args)]
pub struct OpenNewArgs {
    /// Host adapter to use. `auto` inspects editor process environment variables.
    #[arg(long, value_enum, default_value_t = EditorMuxHost::Auto)]
    pub host: EditorMuxHost,
    /// Working directory for the new editor/client instance.
    #[arg(long)]
    pub cwd: PathBuf,
    /// Optional host title/tab/window name.
    #[arg(long)]
    pub title: Option<String>,
    /// Where the editor opens (`editor.placement`): `new-window` (default),
    /// `new-pane`, `split-horizontal`, or `split-vertical`. Split/pane
    /// placements dispatch through the multiplexer's `split_pane`.
    #[arg(long, default_value = "new-window")]
    pub placement: String,
    /// Command and arguments to run in the new instance.
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EditorMuxHost {
    Auto,
    Tmux,
    Zellij,
    Wezterm,
    Screen,
    Kitty,
    Iterm2,
    Bare,
    /// Agent Harbor's built-in multiplexer — opened files are hosted in-viewer,
    /// not through this dispatch.
    Ah,
}

impl EditorMuxArgs {
    pub async fn run(self) -> Result<()> {
        match self.command {
            EditorMuxCommand::OpenNew(args) => args.run(),
        }
    }
}

impl OpenNewArgs {
    fn run(self) -> Result<()> {
        if self.command.is_empty() {
            bail!("open-new requires a command to run");
        }
        if !self.cwd.is_dir() {
            bail!("open-new cwd is not a directory: {}", self.cwd.display());
        }

        let host = match self.host {
            EditorMuxHost::Auto => detect_editor_mux_host(),
            host => host,
        };
        let command_line = shell_words::join(self.command.iter().map(String::as_str));
        let title = self.title.as_deref().unwrap_or("Agent Harbor");

        // Resolve the requested placement (`editor.placement`). Split / new-pane
        // placements dispatch through the multiplexer's `split_pane`; anything
        // else opens a new window (the historical behaviour).
        let placement =
            EditorPlacement::parse(&self.placement).unwrap_or(EditorPlacement::NewWindow);

        if let Some(direction) = placement.split_direction() {
            // new-pane / split-horizontal / split-vertical → split a pane.
            let mux_name = match host {
                EditorMuxHost::Tmux => "tmux",
                EditorMuxHost::Zellij => "zellij",
                EditorMuxHost::Wezterm => "wezterm",
                EditorMuxHost::Screen => "screen",
                EditorMuxHost::Kitty => "kitty",
                EditorMuxHost::Iterm2 => "iterm2",
                EditorMuxHost::Ah => {
                    bail!(
                        "the built-in `ah` multiplexer opens files in-viewer, not via `editor-mux`"
                    )
                }
                EditorMuxHost::Bare => return open_bare_terminal(&self.cwd, title, &command_line),
                EditorMuxHost::Auto => unreachable!("auto host resolved before dispatch"),
            };
            return open_split(mux_name, &self.cwd, direction, &command_line);
        }

        match host {
            EditorMuxHost::Auto => unreachable!("auto host should be resolved before dispatch"),
            EditorMuxHost::Tmux => open_tmux(&self.cwd, title, &command_line),
            EditorMuxHost::Zellij => open_zellij(&self.cwd, &command_line),
            EditorMuxHost::Wezterm => open_with_mux("wezterm", &self.cwd, title, &command_line),
            EditorMuxHost::Screen => open_with_mux("screen", &self.cwd, title, &command_line),
            EditorMuxHost::Kitty => open_with_mux("kitty", &self.cwd, title, &command_line),
            EditorMuxHost::Iterm2 => open_with_mux("iterm2", &self.cwd, title, &command_line),
            EditorMuxHost::Bare => open_bare_terminal(&self.cwd, title, &command_line),
            EditorMuxHost::Ah => {
                bail!("the built-in `ah` multiplexer opens files in-viewer, not via `editor-mux`")
            }
        }
    }
}

/// Split a pane in the named external multiplexer, running `command_line` in it.
fn open_split(host: &str, cwd: &Path, direction: SplitDirection, command_line: &str) -> Result<()> {
    let mux = ah_mux::multiplexer_by_name(host)
        .with_context(|| format!("creating {host} mux adapter"))?;
    mux.split_pane(
        None,
        None,
        direction,
        None,
        &CommandOptions {
            cwd: Some(cwd),
            env: None,
        },
        Some(command_line),
    )
    .map(|_| ())
    .map_err(|err| anyhow::anyhow!(err))
}

pub fn detect_editor_mux_host() -> EditorMuxHost {
    if std::env::var_os("TMUX").is_some() {
        return EditorMuxHost::Tmux;
    }
    if std::env::var_os("ZELLIJ").is_some() || std::env::var_os("ZELLIJ_SESSION_NAME").is_some() {
        return EditorMuxHost::Zellij;
    }
    if std::env::var_os("WEZTERM_PANE").is_some() {
        return EditorMuxHost::Wezterm;
    }
    if std::env::var_os("STY").is_some() {
        return EditorMuxHost::Screen;
    }
    if std::env::var_os("KITTY_LISTEN_ON").is_some() {
        return EditorMuxHost::Kitty;
    }
    if std::env::var_os("ITERM_SESSION_ID").is_some() {
        return EditorMuxHost::Iterm2;
    }
    EditorMuxHost::Bare
}

fn open_tmux(cwd: &Path, title: &str, command_line: &str) -> Result<()> {
    let mux: Box<dyn Multiplexer + Send + Sync> =
        if let Some((socket, session)) = current_tmux_target()? {
            Box::new(ah_mux::TmuxMultiplexer::with_socket_and_existing_session(
                socket, session,
            ))
        } else {
            Box::new(ah_mux::multiplexer_by_name("tmux").context("creating tmux mux adapter")?)
        };
    open_window(&*mux, cwd, title, command_line)
}

fn current_tmux_target() -> Result<Option<(String, String)>> {
    let Some(tmux) = std::env::var("TMUX").ok() else {
        return Ok(None);
    };
    let socket = tmux
        .split(',')
        .next()
        .and_then(|path| std::path::Path::new(path).file_name())
        .and_then(|name| name.to_str())
        .map(ToOwned::to_owned)
        .context("TMUX did not contain a socket name")?;
    let output = Command::new("tmux")
        .args(["display-message", "-p", "#S"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .context("detecting current tmux session")?;
    if !output.status.success() {
        bail!(
            "tmux display-message failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let session = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if session.is_empty() {
        bail!("tmux display-message returned an empty session name");
    }
    Ok(Some((socket, session)))
}

fn open_with_mux(host: &str, cwd: &Path, title: &str, command_line: &str) -> Result<()> {
    let mux = ah_mux::multiplexer_by_name(host)
        .with_context(|| format!("creating {host} mux adapter"))?;
    open_window(&*mux, cwd, title, command_line)
}

fn open_zellij(cwd: &Path, command_line: &str) -> Result<()> {
    let mux = ah_mux::multiplexer_by_name("zellij").context("creating zellij mux adapter")?;
    mux.split_pane(
        None,
        None,
        SplitDirection::Vertical,
        None,
        &CommandOptions {
            cwd: Some(cwd),
            env: None,
        },
        Some(command_line),
    )
    .map(|_| ())
    .map_err(|err| anyhow::anyhow!(err))
}

fn open_window(
    mux: &(dyn Multiplexer + Send + Sync),
    cwd: &Path,
    title: &str,
    command_line: &str,
) -> Result<()> {
    mux.open_window(&WindowOptions {
        title: Some(title),
        cwd: Some(cwd),
        init_command: Some(command_line),
        focus: true,
        ..WindowOptions::default()
    })
    .map(|_| ())
    .map_err(|err| anyhow::anyhow!(err))
}

fn open_bare_terminal(cwd: &Path, title: &str, command_line: &str) -> Result<()> {
    // `title` is used only by the Linux/Unix terminal branch below.
    #[cfg(target_os = "macos")]
    let _ = title;
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "tell application \"Terminal\" to do script {}",
            applescript_quote(&format!(
                "cd {} && {}",
                shell_words::quote(&cwd.to_string_lossy()),
                command_line
            ))
        );
        Command::new("osascript")
            .args(["-e", &script])
            .status()
            .context("opening Terminal.app")?
            .success()
            .then_some(())
            .context("Terminal.app open command failed")
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let terminal =
            std::env::var("TERMINAL").unwrap_or_else(|_| "x-terminal-emulator".to_string());
        let wrapped = format!(
            "cd {} && exec {}",
            shell_words::quote(&cwd.to_string_lossy()),
            command_line
        );
        let status = Command::new(terminal)
            .arg("-T")
            .arg(title)
            .arg("-e")
            .arg("sh")
            .arg("-lc")
            .arg(wrapped)
            .status()
            .context("opening bare terminal")?;
        if status.success() {
            Ok(())
        } else {
            bail!("bare terminal open command failed with {status}");
        }
    }

    #[cfg(windows)]
    {
        let status = Command::new("cmd")
            .args(["/C", "start", title, "cmd", "/K"])
            .arg(format!("cd /D {} && {}", cwd.display(), command_line))
            .status()
            .context("opening Windows terminal")?;
        if status.success() {
            Ok(())
        } else {
            bail!("Windows terminal open command failed with {status}");
        }
    }
}

#[cfg(target_os = "macos")]
fn applescript_quote(value: &str) -> String {
    format!("{value:?}")
}
