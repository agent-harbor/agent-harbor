// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive editor integration for task content creation.
//!
//! This module provides functionality for interactively editing task content using
//! the user's preferred text editor, with fallback to common editors. It handles
//! temporary file creation, template processing, and validation.
//!
//! # The scratch-file contract
//!
//! The file handed to `$EDITOR` is not an anonymous temp file: its name, its
//! extension and its directory are a **public contract** that the Emacs and Vim
//! integrations match on to switch into their task-prompt modes. See
//! `specs/CLI/task.md` ("Editor scratch-file contract") for the normative
//! description; [`PromptKind`] and the `*_PREFIX` / `*_EXTENSION` constants below
//! are the implementation of it.

use ah_process_output::ReliableOutput;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Template text added to temporary files when editing tasks interactively.
///
/// This exact text must be present in the template for proper comment stripping.
pub const EDITOR_HINT: &str = r#"# Please write your task prompt above.
# Enter an empty prompt to abort the task creation process.
# Feel free to leave this comment in the file. It will be ignored.
# Saving and exiting will deliver work according to the configured delivery method."#;

/// Name of the dedicated subdirectory of the system temp directory that holds
/// editor scratch files.
///
/// Editors MAY match on this directory component, but MUST NOT depend on it:
/// when the directory cannot be created or is not safely owned, scratch files
/// fall back to the bare system temp directory. The basename and extension are
/// the load-bearing half of the contract.
pub const SCRATCH_DIR_NAME: &str = "agent-harbor";

/// Filename extension for interactive **task prompt** scratch files.
pub const TASK_PROMPT_EXTENSION: &str = "ahtask";

/// Filename extension for interactive **plan prompt** scratch files.
pub const PLAN_PROMPT_EXTENSION: &str = "ahplan";

/// Basename prefix for interactive task prompt scratch files.
pub const TASK_PROMPT_PREFIX: &str = "ah-task-prompt-";

/// Basename prefix for interactive plan prompt scratch files.
pub const PLAN_PROMPT_PREFIX: &str = "ah-plan-prompt-";

/// Environment variable carrying the absolute path of the scratch file that the
/// editor was launched on.
///
/// The path is also argv[1], but integrations that open additional buffers (or
/// that are driven through an editor server such as `emacsclient`) use this to
/// confirm which buffer is the Agent Harbor prompt.
pub const PROMPT_FILE_ENV: &str = "AH_PROMPT_FILE";

/// Environment variable carrying the prompt kind: `task` or `plan`.
pub const PROMPT_KIND_ENV: &str = "AH_PROMPT_KIND";

/// Environment variable carrying the directory the prompt was invoked from.
///
/// Editor integrations run `ah autocomplete` with this as the working directory
/// so that `@`-completions resolve against the user's workspace rather than
/// against the temp directory the scratch file lives in.
pub const PROMPT_WORKSPACE_ENV: &str = "AH_PROMPT_WORKSPACE";

/// Which kind of prompt an interactive editor session is collecting.
///
/// The variant selects the scratch file's basename prefix and extension, which
/// is how an editor tells an `ah task create` prompt from an `ah plan` prompt.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PromptKind {
    /// A task prompt (`ah task create` with no `--prompt`).
    Task,
    /// A plan prompt (`ah plan` with no inline prompt).
    Plan,
}

impl PromptKind {
    /// The dedicated filename extension for this kind, without a leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            PromptKind::Task => TASK_PROMPT_EXTENSION,
            PromptKind::Plan => PLAN_PROMPT_EXTENSION,
        }
    }

    /// The basename prefix for this kind.
    pub fn prefix(self) -> &'static str {
        match self {
            PromptKind::Task => TASK_PROMPT_PREFIX,
            PromptKind::Plan => PLAN_PROMPT_PREFIX,
        }
    }

    /// The value published in [`PROMPT_KIND_ENV`].
    pub fn env_value(self) -> &'static str {
        match self {
            PromptKind::Task => "task",
            PromptKind::Plan => "plan",
        }
    }
}

/// Error type for editor operations.
#[derive(Debug, thiserror::Error)]
pub enum EditorError {
    #[error("Failed to find a suitable text editor")]
    NoEditorFound,
    #[error("Editor failed to start or exited with error")]
    EditorFailed,
    #[error("Failed to create temporary file: {0}")]
    TempFileError(#[from] std::io::Error),
    #[error("Aborted: empty task prompt.")]
    EmptyTaskPrompt,
    #[error("Non-interactive environment, cannot prompt for input")]
    NonInteractive,
}

/// Result type for editor operations.
pub type EditorResult<T> = std::result::Result<T, EditorError>;

/// Discover the user's preferred text editor.
///
/// This function implements the same editor discovery logic as the Ruby implementation:
/// 1. Check the EDITOR environment variable
/// 2. Fall back to common editors in order: nano, pico, micro, vim, helix, vi
/// 3. Default to nano if none are found
///
/// # Returns
/// The name of the editor command to use.
pub fn discover_editor() -> &'static str {
    // First try EDITOR environment variable
    if let Ok(editor) = env::var("EDITOR") {
        if !editor.trim().is_empty() {
            return Box::leak(editor.into_boxed_str());
        }
    }

    // Fall back to common editors in order
    let editors = ["nano", "pico", "micro", "vim", "helix", "vi"];

    for editor in &editors {
        if editor_available(editor) {
            return editor;
        }
    }

    // Final fallback
    "nano"
}

/// Check if an editor command is available in PATH.
///
/// # Arguments
/// * `editor` - The editor command name to check
///
/// # Returns
/// `true` if the editor is available, `false` otherwise
fn editor_available(editor: &str) -> bool {
    Command::new("command")
        .args(["-v", editor])
        .reliable_output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Directory that interactive editor scratch files are created in.
///
/// This is `<system temp>/agent-harbor` whenever that directory can be created
/// and is safely ours, and the bare system temp directory otherwise. The
/// fallback matters on multi-user hosts where `/tmp` is shared: a directory we
/// do not own is not a directory we are willing to drop prompt text into, and
/// the scratch file's basename already carries the recognizable part of the
/// contract.
pub fn prompt_scratch_dir() -> PathBuf {
    let dir = env::temp_dir().join(SCRATCH_DIR_NAME);
    match prepare_scratch_dir(&dir) {
        Ok(()) => dir,
        Err(_) => env::temp_dir(),
    }
}

/// Create the scratch directory and refuse it unless it is a real, private
/// directory belonging to this user.
fn prepare_scratch_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;

    // `symlink_metadata` deliberately does not follow links: a symlink planted
    // at this path would otherwise read as a directory and redirect our writes.
    let metadata = fs::symlink_metadata(dir)?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a directory", dir.display()),
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        if metadata.permissions().mode() & 0o777 != 0o700 {
            // Tighten it. If the directory belongs to someone else this fails
            // with EPERM, which is exactly the signal we want: the caller then
            // falls back to the bare temp directory.
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
    }

    Ok(())
}

/// Create the scratch file for an interactive `kind` prompt session.
///
/// The returned [`tempfile::NamedTempFile`] keeps the file on disk for as long
/// as the handle (or the [`tempfile::TempPath`] it is split into) is alive.
///
/// Concurrency: `tempfile`'s builder creates the file with `O_EXCL` and retries
/// on collision, so two `ah task create` invocations — including two in the same
/// second, and including a pid that the OS has recycled — can never be handed
/// the same path. The pid in the basename is there to make the file
/// attributable while it exists, not to make it unique.
fn create_scratch_file(kind: PromptKind) -> io::Result<tempfile::NamedTempFile> {
    let prefix = format!("{}{}-", kind.prefix(), std::process::id());
    let suffix = format!(".{}", kind.extension());
    let builder = || {
        tempfile::Builder::new()
            .prefix(&prefix)
            .suffix(&suffix)
            .rand_bytes(10)
            .tempfile_in(prompt_scratch_dir())
    };

    match builder() {
        Ok(file) => Ok(file),
        // The dedicated subdirectory may exist but be unwritable (another
        // user owns it on a shared `/tmp`). The bare temp directory still
        // yields a correctly *named* scratch file, which is the half of the
        // contract editors actually match on.
        Err(_) => tempfile::Builder::new()
            .prefix(&prefix)
            .suffix(&suffix)
            .rand_bytes(10)
            .tempfile_in(env::temp_dir()),
    }
}

/// Edit task content interactively using the user's editor.
///
/// This function creates a temporary file with the editor hint template,
/// opens it in the user's preferred editor, reads the result back,
/// processes the template, and validates the content.
///
/// # Arguments
/// * `initial_content` - Optional initial content to pre-fill in the editor
///
/// # Returns
/// The processed task content, or an error if editing fails or content is empty.
///
/// # Errors
/// Returns `EditorError::EmptyTaskPrompt` if the processed content is empty.
/// Returns `EditorError::EditorFailed` if the editor exits with a non-zero status.
/// Returns `EditorError::NoEditorFound` if no suitable editor is available.
pub fn edit_content_interactive(initial_content: Option<&str>) -> EditorResult<String> {
    edit_content_interactive_with_hint(initial_content, EDITOR_HINT)
}

/// Interactive editor flow with a custom hint block (used by CLI to respect comment prefixes).
pub fn edit_content_interactive_with_hint(
    initial_content: Option<&str>,
    hint: &str,
) -> EditorResult<String> {
    edit_content_interactive_for(initial_content, hint, PromptKind::Task)
}

/// Interactive editor flow for an explicit [`PromptKind`].
///
/// The kind selects the scratch file's basename prefix and extension, which is
/// what the Emacs and Vim integrations key their task-prompt modes off.
pub fn edit_content_interactive_for(
    initial_content: Option<&str>,
    hint: &str,
    kind: PromptKind,
) -> EditorResult<String> {
    let editor = discover_editor();

    // Split the handle into the open `File` and a `TempPath`. Holding the
    // `TempPath` is what keeps the file on disk: dropping a `NamedTempFile`
    // *deletes* it, so writing the template and then dropping the handle
    // before launching the editor (as this function used to do) handed the
    // editor a path that no longer existed and silently lost the hint block.
    let (mut file, temp_path) = create_scratch_file(kind)?.into_parts();

    // Write initial content and template
    if let Some(content) = initial_content {
        write!(file, "{}\n\n", content)?;
    } else {
        writeln!(file)?;
    }
    write!(file, "{}", hint)?;
    file.flush()?;

    // Close our write handle (but not the file) so the editor can take over.
    drop(file);

    let workspace = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // Run the editor. The scratch-file contract is published through the
    // child's environment as well as argv so that integrations driven through
    // an editor server can recognize the buffer.
    let status = Command::new(editor)
        .arg(temp_path.as_os_str())
        .env(PROMPT_FILE_ENV, temp_path.as_os_str())
        .env(PROMPT_KIND_ENV, kind.env_value())
        .env(PROMPT_WORKSPACE_ENV, &workspace)
        .status()
        .map_err(|_| EditorError::EditorFailed)?;

    if !status.success() {
        return Err(EditorError::EditorFailed);
    }

    // Read the result back
    let content = fs::read_to_string(&temp_path)?;

    // Process the template
    let processed = process_template(content);

    // Validate content
    if processed.trim().is_empty() {
        return Err(EditorError::EmptyTaskPrompt);
    }

    Ok(processed)
}

/// Whether `path` is an Agent Harbor interactive prompt scratch file, and of
/// which kind.
///
/// This is the Rust-side mirror of the matching the editor integrations do, and
/// exists so tests can assert that both halves agree on one rule.
pub fn classify_prompt_path(path: &Path) -> Option<PromptKind> {
    let name = path.file_name()?.to_str()?;
    for kind in [PromptKind::Task, PromptKind::Plan] {
        let dot_ext = format!(".{}", kind.extension());
        if name.starts_with(kind.prefix()) && name.ends_with(&dot_ext) {
            return Some(kind);
        }
    }
    None
}

/// Process editor template by removing hints and normalizing line endings.
///
/// This function performs the same processing as the Ruby implementation:
/// 1. Remove the EDITOR_HINT text (with or without leading newline)
/// 2. Normalize line endings from CRLF to LF
///
/// # Arguments
/// * `content` - The raw content from the edited file
///
/// # Returns
/// The processed content with template hints removed and line endings normalized
fn process_template(mut content: String) -> String {
    // Remove the hint with leading newline (most common case)
    content = content.replace(&format!("\n{}", EDITOR_HINT), "");

    // Remove the hint without leading newline (edge case)
    content = content.replace(EDITOR_HINT, "");

    // Normalize line endings from CRLF to LF
    content.replace("\r\n", "\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::env;
    use tempfile::NamedTempFile;

    /// Verifies editor discovery respects the EDITOR environment variable.
    #[test]
    #[serial_test::serial(env)]
    fn test_discover_editor_with_env_var() {
        // Test with EDITOR set
        env::set_var("EDITOR", "vim");
        assert_eq!(discover_editor(), "vim");
        env::remove_var("EDITOR");

        // Test with empty EDITOR
        env::set_var("EDITOR", "");
        assert_ne!(discover_editor(), "");
        env::remove_var("EDITOR");
    }

    /// Verifies editor_available can check for common editors without panic.
    #[test]
    #[serial_test::parallel(env)]
    fn test_editor_available() {
        // Should be able to check availability of editors
        // Note: In some environments, no editors may be available, which is fine
        let _ = editor_available("nano");
        let _ = editor_available("vi");
        let _ = editor_available("vim");
    }

    /// Verifies template processing removes hints and normalizes line endings.
    #[test]
    #[serial_test::parallel(env)]
    fn test_process_template() {
        let hint_with_newline = format!("\n{}", EDITOR_HINT);
        let hint_without_newline = EDITOR_HINT.to_string();

        // Test with leading newline
        let input1 = format!("Some content{}", hint_with_newline);
        assert_eq!(process_template(input1), "Some content");

        // Test without leading newline
        let input2 = format!("Some content{}", hint_without_newline);
        assert_eq!(process_template(input2), "Some content");

        // Test CRLF normalization
        let input3 = "Line 1\r\nLine 2\r\n".to_string();
        assert_eq!(process_template(input3), "Line 1\nLine 2\n");

        // Test both hint removal and CRLF normalization
        let input4 = format!("Task content\r\nMore content{}", hint_with_newline);
        assert_eq!(process_template(input4), "Task content\nMore content");
    }

    /// Verifies empty content and hint-only content become empty strings.
    #[test]
    #[serial_test::parallel(env)]
    fn test_process_template_empty_content() {
        // Empty content should remain empty
        assert_eq!(process_template(String::new()), "");

        // Only hint should be removed, leaving empty content
        let input = EDITOR_HINT.to_string();
        assert_eq!(process_template(input), "");

        // Hint with leading newline should also leave empty content
        let input = format!("\n{}", EDITOR_HINT);
        assert_eq!(process_template(input), "");
    }

    /// Verifies that hint-only file content is detected as empty after processing.
    #[test]
    #[serial_test::parallel(env)]
    fn test_empty_validation() {
        // Create a temporary file with only the hint
        let mut temp_file = NamedTempFile::new().unwrap();
        write!(temp_file, "{}", EDITOR_HINT).unwrap();
        temp_file.flush().unwrap();

        let content = fs::read_to_string(temp_file.path()).unwrap();
        let processed = process_template(content);
        assert_eq!(processed.trim(), "");

        // This should fail validation
        assert!(processed.trim().is_empty());
    }

    /// The scratch file's name is the contract the editor integrations match
    /// on, so pin its three recognizable parts: the basename prefix, the pid
    /// segment, and the dedicated extension.
    #[test]
    #[serial_test::parallel(env)]
    fn scratch_file_name_follows_the_editor_contract() {
        for (kind, extension, prefix) in [
            (PromptKind::Task, "ahtask", "ah-task-prompt-"),
            (PromptKind::Plan, "ahplan", "ah-plan-prompt-"),
        ] {
            let file = create_scratch_file(kind).expect("scratch file");
            let path = file.path().to_path_buf();
            let name =
                path.file_name().and_then(|n| n.to_str()).expect("utf-8 basename").to_string();

            assert!(
                name.starts_with(prefix),
                "{name} should start with {prefix}"
            );
            assert!(
                name.ends_with(&format!(".{extension}")),
                "{name} should end with .{extension}"
            );
            assert!(
                name.starts_with(&format!("{prefix}{}-", std::process::id())),
                "{name} should carry the pid segment"
            );
            assert_eq!(
                classify_prompt_path(&path),
                Some(kind),
                "{name} should classify back to its own kind"
            );
        }
    }

    /// Non-prompt paths must not be mistaken for prompt scratch files; in
    /// particular the extension alone is not enough, and neither is the prefix.
    #[test]
    #[serial_test::parallel(env)]
    fn classify_prompt_path_rejects_near_misses() {
        for candidate in [
            "/tmp/notes.ahtask",
            "/tmp/ah-task-prompt-1-abc.txt",
            "/tmp/ah-task-prompt-1-abc.ahplan",
            "/tmp/ah-plan-prompt-1-abc.ahtask",
            "/tmp/tmpXXXX",
        ] {
            assert_eq!(
                classify_prompt_path(Path::new(candidate)),
                None,
                "{candidate} should not classify as a prompt scratch file"
            );
        }
    }

    /// Two concurrent invocations must never be handed the same path, even
    /// though they share a pid segment within one process.
    #[test]
    #[serial_test::parallel(env)]
    fn concurrent_scratch_files_do_not_collide() {
        let files: Vec<_> = (0..32)
            .map(|_| create_scratch_file(PromptKind::Task).expect("scratch file"))
            .collect();
        let paths: HashSet<_> = files.iter().map(|f| f.path().to_path_buf()).collect();
        assert_eq!(
            paths.len(),
            files.len(),
            "scratch file paths must be unique"
        );
    }

    /// The scratch file must exist, and must already contain the hint, at the
    /// moment the editor is launched. A fake editor stands in for `$EDITOR` and
    /// copies whatever it was given to a side channel, which is the only way to
    /// observe the file in the state the real editor would see it.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn editor_sees_a_named_file_that_already_holds_the_hint() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let observed = dir.path().join("observed");
        let fake_editor = dir.path().join("fake-editor");

        // The fake editor records the path it was given, the file's contents,
        // and the contract environment variables, then writes a prompt.
        fs::write(
            &fake_editor,
            format!(
                "#!/bin/sh\n\
                 {{\n\
                   echo \"path=$1\"\n\
                   echo \"env_file=${}\"\n\
                   echo \"env_kind=${}\"\n\
                   echo \"env_workspace=${}\"\n\
                   echo 'exists='$([ -f \"$1\" ] && echo yes || echo no)\n\
                   echo '--- contents ---'\n\
                   cat \"$1\"\n\
                 }} > '{}'\n\
                 printf 'prompt body\\n' > \"$1\"\n",
                PROMPT_FILE_ENV,
                PROMPT_KIND_ENV,
                PROMPT_WORKSPACE_ENV,
                observed.display()
            ),
        )
        .expect("write fake editor");
        fs::set_permissions(&fake_editor, fs::Permissions::from_mode(0o755))
            .expect("chmod fake editor");

        // SAFETY-ish: these tests run serially within this module's process via
        // the same `EDITOR` manipulation the discovery test above already uses.
        env::set_var("EDITOR", &fake_editor);
        let result = edit_content_interactive_for(None, EDITOR_HINT, PromptKind::Task);
        env::remove_var("EDITOR");

        assert_eq!(result.expect("prompt").trim(), "prompt body");

        let log = fs::read_to_string(&observed).expect("fake editor log");
        assert!(
            log.contains("exists=yes"),
            "scratch file must exist when the editor opens it: {log}"
        );
        assert!(
            log.contains(EDITOR_HINT),
            "scratch file must already hold the hint: {log}"
        );

        let observed_path =
            log.lines().find_map(|line| line.strip_prefix("path=")).expect("path line");
        assert_eq!(
            classify_prompt_path(Path::new(observed_path)),
            Some(PromptKind::Task),
            "editor argv must be a recognizable task-prompt path: {observed_path}"
        );
        assert!(
            log.contains(&format!("env_file={observed_path}")),
            "{PROMPT_FILE_ENV} must match argv: {log}"
        );
        assert!(
            log.contains("env_kind=task"),
            "{PROMPT_KIND_ENV} must be set: {log}"
        );
        assert!(
            log.lines().any(|line| line
                .strip_prefix("env_workspace=")
                .is_some_and(|value| !value.is_empty())),
            "{PROMPT_WORKSPACE_ENV} must be set: {log}"
        );
    }

    /// The scratch directory must be private to this user.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn scratch_dir_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = prompt_scratch_dir();
        if dir.file_name().and_then(|n| n.to_str()) != Some(SCRATCH_DIR_NAME) {
            // Fell back to the bare temp directory; nothing of ours to assert.
            return;
        }
        let mode = fs::metadata(&dir).expect("scratch dir metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{} should be 0700", dir.display());
    }
}
