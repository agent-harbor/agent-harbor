// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Devcontainer.json configuration parsing.
//!
//! Provides strongly-typed structs for the [devcontainer.json specification]
//! (https://containers.dev/implementors/json_reference/), including support for:
//!
//! - Base image (`image`) or Dockerfile-based builds (`build`)
//! - Container environment variables (`containerEnv`)
//! - Mount entries in both Docker string syntax and structured object format
//! - Port forwarding (`forwardPorts`)
//! - Lifecycle commands (`postCreateCommand`, `postStartCommand`)
//! - Remote user configuration (`remoteUser`)
//!
//! ## JSONC Support
//!
//! Devcontainer.json files commonly contain comments (JSONC format). The parser
//! strips single-line (`//`) and multi-line (`/* */`) comments before passing
//! the content to serde_json, following the same approach used by VS Code.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Parsed representation of a `devcontainer.json` configuration file.
///
/// Only the fields relevant to container lifecycle management are included.
/// Fields like `features`, `customizations`, and IDE-specific settings are
/// either stored as opaque JSON or omitted entirely.
///
/// See <https://containers.dev/implementors/json_reference/> for the full
/// specification.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevcontainerConfig {
    /// Human-readable name for the devcontainer.
    ///
    /// Used by IDEs and CLI tools for display purposes (e.g. in the VS Code
    /// Remote Explorer). Has no effect on container behavior.
    #[serde(default)]
    pub name: Option<String>,

    /// Base container image to use (e.g. `"mcr.microsoft.com/devcontainers/base:ubuntu"`).
    ///
    /// Mutually exclusive with `build` -- if both are set, `build` takes precedence.
    #[serde(default)]
    pub image: Option<String>,

    /// Dockerfile-based build configuration.
    ///
    /// When present, the container image is built from the specified Dockerfile
    /// rather than pulled from a registry.
    #[serde(default)]
    pub build: Option<BuildConfig>,

    /// Environment variables to set inside the container.
    ///
    /// These are injected as `-e KEY=VALUE` arguments to `docker run`.
    #[serde(default)]
    pub container_env: HashMap<String, String>,

    /// Mount entries for the container.
    ///
    /// Each entry can be either a Docker mount string
    /// (e.g. `"type=bind,source=/host/path,target=/container/path"`) or a
    /// structured object with `source`, `target`, and `type` fields.
    #[serde(default)]
    pub mounts: Vec<MountEntry>,

    /// Ports to forward from the container to the host.
    ///
    /// Each entry is a container port number. The host port is assigned
    /// dynamically or matched 1:1 depending on the runtime configuration.
    #[serde(default)]
    pub forward_ports: Vec<u16>,

    /// Command to run after the container is first created.
    ///
    /// Runs only once during initial creation, not on subsequent starts.
    #[serde(default)]
    pub post_create_command: Option<CommandSpec>,

    /// Command to run every time the container starts.
    #[serde(default)]
    pub post_start_command: Option<CommandSpec>,

    /// The default user inside the container.
    ///
    /// Corresponds to the `--user` flag in Docker. If not set, the container
    /// runs as the image's default user (usually root).
    #[serde(default)]
    pub remote_user: Option<String>,

    /// Devcontainer features to install.
    ///
    /// Stored as opaque JSON since feature resolution is out of scope for the
    /// initial implementation. The keys are feature identifiers and the values
    /// are feature-specific configuration objects.
    #[serde(default)]
    pub features: HashMap<String, serde_json::Value>,
}

/// Dockerfile-based build configuration for a devcontainer.
///
/// See <https://containers.dev/implementors/json_reference/#image-specific>
/// for the full specification of build-related fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildConfig {
    /// Path to the Dockerfile, relative to the build context.
    ///
    /// Defaults to `"Dockerfile"` if not specified.
    pub dockerfile: Option<String>,

    /// Build context path, relative to the devcontainer.json location.
    ///
    /// Defaults to `"."` (the directory containing devcontainer.json).
    pub context: Option<String>,

    /// Build arguments passed to `docker build --build-arg`.
    #[serde(default)]
    pub args: HashMap<String, String>,
}

/// A mount entry that can be either a Docker mount string or a structured object.
///
/// The devcontainer.json spec allows mounts to be specified as either:
/// - A string in Docker mount syntax: `"type=bind,source=/host,target=/container"`
/// - An object with explicit fields: `{ "source": "/host", "target": "/container", "type": "bind" }`
///
/// See <https://containers.dev/implementors/json_reference/#general-properties>
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MountEntry {
    /// Docker mount string syntax (e.g. `"type=bind,source=/host/path,target=/container/path"`).
    String(String),

    /// Structured mount object with explicit fields.
    Object {
        /// Host source path or volume name.
        source: String,
        /// Target path inside the container.
        target: String,
        /// Mount type (e.g. `"bind"`, `"volume"`, `"tmpfs"`).
        ///
        /// Defaults to `"bind"` if not specified.
        #[serde(rename = "type", default = "default_mount_type")]
        mount_type: String,
        /// Whether the mount should be read-only.
        ///
        /// Accepts both the devcontainer-style `readOnly` key and the Docker
        /// spelling `readonly`. Defaults to read-write when omitted.
        #[serde(default, rename = "readOnly", alias = "readonly")]
        read_only: bool,
    },
}

/// Default mount type for structured mount objects.
fn default_mount_type() -> String {
    "bind".to_string()
}

/// A command specification that can be either a single string or an array of strings.
///
/// The devcontainer.json spec allows commands to be specified as:
/// - A single string (executed via shell): `"npm install"`
/// - An array of strings (executed directly): `["npm", "install"]`
///
/// See <https://containers.dev/implementors/json_reference/#lifecycle-scripts>
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CommandSpec {
    /// A single command string, executed via the default shell.
    Single(String),

    /// An array of command parts, executed directly without a shell.
    Array(Vec<String>),
}

impl DevcontainerConfig {
    /// Parse a devcontainer configuration from a JSON string.
    ///
    /// Supports JSONC (JSON with Comments) by stripping single-line (`//`)
    /// and multi-line (`/* */`) comments before parsing. This matches the
    /// behavior of VS Code and the devcontainer CLI.
    ///
    /// # Errors
    ///
    /// Returns an error if the JSON is malformed or contains fields with
    /// unexpected types.
    pub fn from_json(json: &str) -> Result<Self> {
        let stripped = strip_jsonc_comments(json);
        serde_json::from_str(&stripped).context("failed to parse devcontainer.json")
    }

    /// Parse a devcontainer configuration from a file path.
    ///
    /// Reads the file contents and delegates to [`DevcontainerConfig::from_json`].
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or contains invalid JSON.
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read devcontainer.json from {}", path.display()))?;
        Self::from_json(&content)
    }

    /// Returns the effective image name for this configuration.
    ///
    /// If a `build` section is present with a dockerfile, returns `None` since
    /// the image must be built first. Otherwise returns the `image` field.
    pub fn effective_image(&self) -> Option<&str> {
        // Build takes precedence over image.
        if self.build.as_ref().and_then(|b| b.dockerfile.as_deref()).is_some() {
            return None;
        }
        self.image.as_deref()
    }

    /// Returns the effective Dockerfile path relative to the config location.
    ///
    /// Returns `None` if no build configuration or dockerfile is specified.
    pub fn effective_dockerfile(&self) -> Option<&str> {
        self.build.as_ref().and_then(|b| b.dockerfile.as_deref())
    }

    /// Returns the effective build context path relative to the config location.
    ///
    /// Defaults to `"."` if a build section is present but no context is specified.
    /// Returns `None` if there is no build section.
    pub fn effective_build_context(&self) -> Option<&str> {
        self.build.as_ref().map(|b| b.context.as_deref().unwrap_or("."))
    }
}

/// Strip JSONC comments from a string, producing valid JSON.
///
/// Handles:
/// - Single-line comments: `// ...` (to end of line)
/// - Multi-line comments: `/* ... */`
/// - Preserves strings containing `//` or `/*` (does not strip inside quoted strings)
///
/// This is a simple state-machine parser -- it does not handle escaped quotes
/// inside strings beyond the basic `\"` escape sequence, which is sufficient
/// for devcontainer.json files in practice.
fn strip_jsonc_comments(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        // Inside a JSON string -- copy everything verbatim until the closing quote.
        if chars[i] == '"' {
            output.push('"');
            i += 1;
            while i < len && chars[i] != '"' {
                // Handle escaped characters (e.g. `\"`, `\\`).
                if chars[i] == '\\' && i + 1 < len {
                    output.push(chars[i]);
                    output.push(chars[i + 1]);
                    i += 2;
                } else {
                    output.push(chars[i]);
                    i += 1;
                }
            }
            // Push the closing quote.
            if i < len {
                output.push('"');
                i += 1;
            }
            continue;
        }

        // Single-line comment: skip to end of line.
        if i + 1 < len && chars[i] == '/' && chars[i + 1] == '/' {
            i += 2;
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        // Multi-line comment: skip to closing `*/`.
        if i + 1 < len && chars[i] == '/' && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            // Skip the closing `*/`.
            if i + 1 < len {
                i += 2;
            }
            continue;
        }

        // Regular character -- copy through.
        output.push(chars[i]);
        i += 1;
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse a full devcontainer.json with all supported fields and verify each
    /// field is correctly deserialized.
    #[test]
    fn test_devcontainer_parse_config() {
        let json = r#"{
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu",
            "build": {
                "dockerfile": "Dockerfile.dev",
                "context": "..",
                "args": {
                    "VARIANT": "22.04",
                    "NODE_VERSION": "18"
                }
            },
            "containerEnv": {
                "RUST_LOG": "debug",
                "EDITOR": "vim"
            },
            "mounts": [
                "type=bind,source=/host/data,target=/data",
                {
                    "source": "/host/cache",
                    "target": "/cache",
                    "type": "volume"
                }
            ],
            "forwardPorts": [3000, 8080, 9080],
            "postCreateCommand": "npm install",
            "postStartCommand": ["echo", "started"],
            "remoteUser": "vscode",
            "features": {
                "ghcr.io/devcontainers/features/rust:1": {
                    "version": "latest"
                }
            }
        }"#;

        let config = DevcontainerConfig::from_json(json).expect("should parse valid JSON");

        // Verify image field.
        assert_eq!(
            config.image.as_deref(),
            Some("mcr.microsoft.com/devcontainers/base:ubuntu")
        );

        // Verify build config.
        let build = config.build.as_ref().expect("build should be present");
        assert_eq!(build.dockerfile.as_deref(), Some("Dockerfile.dev"));
        assert_eq!(build.context.as_deref(), Some(".."));
        assert_eq!(build.args.get("VARIANT").map(String::as_str), Some("22.04"));
        assert_eq!(
            build.args.get("NODE_VERSION").map(String::as_str),
            Some("18")
        );
        assert_eq!(build.args.len(), 2);

        // Verify container environment.
        assert_eq!(
            config.container_env.get("RUST_LOG").map(String::as_str),
            Some("debug")
        );
        assert_eq!(
            config.container_env.get("EDITOR").map(String::as_str),
            Some("vim")
        );
        assert_eq!(config.container_env.len(), 2);

        // Verify mounts -- both string and object formats.
        assert_eq!(config.mounts.len(), 2);
        match &config.mounts[0] {
            MountEntry::String(s) => {
                assert_eq!(s, "type=bind,source=/host/data,target=/data");
            }
            other => panic!("expected MountEntry::String, got: {other:?}"),
        }
        match &config.mounts[1] {
            MountEntry::Object {
                source,
                target,
                mount_type,
                read_only,
            } => {
                assert_eq!(source, "/host/cache");
                assert_eq!(target, "/cache");
                assert_eq!(mount_type, "volume");
                assert!(!read_only, "read-only should default to false");
            }
            other => panic!("expected MountEntry::Object, got: {other:?}"),
        }

        // Verify forward ports.
        assert_eq!(config.forward_ports, vec![3000, 8080, 9080]);

        // Verify post-create command (single string).
        match &config.post_create_command {
            Some(CommandSpec::Single(s)) => assert_eq!(s, "npm install"),
            other => panic!("expected CommandSpec::Single, got: {other:?}"),
        }

        // Verify post-start command (array).
        match &config.post_start_command {
            Some(CommandSpec::Array(parts)) => {
                assert_eq!(parts, &["echo", "started"]);
            }
            other => panic!("expected CommandSpec::Array, got: {other:?}"),
        }

        // Verify remote user.
        assert_eq!(config.remote_user.as_deref(), Some("vscode"));

        // Verify features (opaque JSON).
        assert_eq!(config.features.len(), 1);
        assert!(config.features.contains_key("ghcr.io/devcontainers/features/rust:1"));

        // Verify effective_image returns None when build.dockerfile is set
        // (build takes precedence).
        assert!(
            config.effective_image().is_none(),
            "effective_image should return None when build.dockerfile is set"
        );
        assert_eq!(config.effective_dockerfile(), Some("Dockerfile.dev"));
        assert_eq!(config.effective_build_context(), Some(".."));
    }

    /// Parse a minimal devcontainer.json with only an image field.
    #[test]
    fn test_devcontainer_parse_minimal() {
        let json = r#"{ "image": "alpine:latest" }"#;
        let config = DevcontainerConfig::from_json(json).expect("should parse minimal JSON");

        assert_eq!(config.image.as_deref(), Some("alpine:latest"));
        assert!(config.build.is_none());
        assert!(config.container_env.is_empty());
        assert!(config.mounts.is_empty());
        assert!(config.forward_ports.is_empty());
        assert!(config.post_create_command.is_none());
        assert!(config.post_start_command.is_none());
        assert!(config.remote_user.is_none());
        assert!(config.features.is_empty());

        // effective_image should return the image when no build section is present.
        assert_eq!(config.effective_image(), Some("alpine:latest"));
        assert!(config.effective_dockerfile().is_none());
        assert!(config.effective_build_context().is_none());
    }

    /// Parse a devcontainer.json containing JSONC comments (single-line and multi-line).
    #[test]
    fn test_devcontainer_parse_jsonc() {
        let jsonc = r#"{
            // This is a single-line comment
            "image": "ubuntu:22.04",
            /* This is a
               multi-line comment */
            "containerEnv": {
                "FOO": "bar" // inline comment
            },
            "forwardPorts": [8080 /* port for web server */]
        }"#;

        let config = DevcontainerConfig::from_json(jsonc).expect("should parse JSONC");
        assert_eq!(config.image.as_deref(), Some("ubuntu:22.04"));
        assert_eq!(
            config.container_env.get("FOO").map(String::as_str),
            Some("bar")
        );
        assert_eq!(config.forward_ports, vec![8080]);
    }

    /// Verify that comment-like sequences inside JSON strings are preserved.
    #[test]
    fn test_devcontainer_parse_jsonc_preserves_strings() {
        let jsonc = r#"{
            "image": "registry.example.com/image:latest",
            "containerEnv": {
                "URL": "https://example.com/path"
            }
        }"#;

        let config = DevcontainerConfig::from_json(jsonc).expect("should parse");
        assert_eq!(
            config.image.as_deref(),
            Some("registry.example.com/image:latest")
        );
        assert_eq!(
            config.container_env.get("URL").map(String::as_str),
            Some("https://example.com/path")
        );
    }

    /// Verify that the mount entry default type is "bind".
    #[test]
    fn test_mount_entry_object_default_type() {
        let json = r#"{
            "image": "alpine:latest",
            "mounts": [
                { "source": "/src", "target": "/dst" }
            ]
        }"#;

        let config = DevcontainerConfig::from_json(json).expect("should parse");
        match &config.mounts[0] {
            MountEntry::Object { mount_type, .. } => {
                assert_eq!(mount_type, "bind", "default mount type should be 'bind'");
            }
            other => panic!("expected MountEntry::Object, got: {other:?}"),
        }
    }

    /// Verify that object mounts preserve read-only intent.
    #[test]
    fn test_mount_entry_object_read_only() {
        let json = r#"{
            "image": "alpine:latest",
            "mounts": [
                { "source": "/src", "target": "/dst", "readOnly": true },
                { "source": "/cache", "target": "/cache", "readonly": true }
            ]
        }"#;

        let config = DevcontainerConfig::from_json(json).expect("should parse");
        for mount in &config.mounts {
            match mount {
                MountEntry::Object { read_only, .. } => {
                    assert!(
                        *read_only,
                        "read-only object mount flag should be preserved"
                    );
                }
                other => panic!("expected MountEntry::Object, got: {other:?}"),
            }
        }
    }

    /// Verify that from_file reads and parses correctly.
    #[test]
    fn test_devcontainer_from_file() {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let file_path = dir.path().join("devcontainer.json");
        std::fs::write(
            &file_path,
            r#"{ "image": "node:20", "forwardPorts": [3000] }"#,
        )
        .expect("failed to write test file");

        let config = DevcontainerConfig::from_file(&file_path).expect("should parse from file");
        assert_eq!(config.image.as_deref(), Some("node:20"));
        assert_eq!(config.forward_ports, vec![3000]);
    }

    /// Verify that from_file returns an error for a non-existent file.
    #[test]
    fn test_devcontainer_from_file_missing() {
        let result = DevcontainerConfig::from_file(Path::new("/nonexistent/devcontainer.json"));
        assert!(result.is_err());
    }

    /// Verify that malformed JSON produces a clear error.
    #[test]
    fn test_devcontainer_parse_invalid_json() {
        let result = DevcontainerConfig::from_json("{ invalid json }");
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("failed to parse devcontainer.json"),
            "error should mention devcontainer.json, got: {err_msg}"
        );
    }

    /// Test the JSONC comment stripping function directly.
    #[test]
    fn test_strip_jsonc_comments() {
        // Single-line comments.
        assert_eq!(strip_jsonc_comments("// comment\n{}"), "\n{}");

        // Multi-line comments.
        assert_eq!(strip_jsonc_comments("/* block */{}"), "{}");

        // Nested-looking comments (not real nesting, just consecutive).
        assert_eq!(strip_jsonc_comments("/* a */ {} /* b */"), " {} ");

        // Comments inside strings should be preserved.
        assert_eq!(
            strip_jsonc_comments(r#"{"url": "https://example.com"}"#),
            r#"{"url": "https://example.com"}"#
        );

        // Escaped quotes in strings should not break parsing.
        assert_eq!(
            strip_jsonc_comments(r#"{"val": "he said \"hello\""}"#),
            r#"{"val": "he said \"hello\""}"#
        );
    }
}
