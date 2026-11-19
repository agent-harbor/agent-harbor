// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration surface of the server's GitHub App settings
//! (`specs/Configuration.md` § "`[github]` Section (server)").
//!
//! The settings are the [`ServerConfig`] fields `github_app_id`,
//! `github_app_slug`, `github_app_pem_path`, `github_oauth_client_id`,
//! `github_oauth_client_secret`, `github_webhook_secret`,
//! `github_oauth_redirect_uri` and `github_per_install_concurrency`. Each has
//! three spellings, following the configuration mapping rules (flag
//! `--github-<key>` ↔ TOML `github.<key>` ↔ environment `AH_GITHUB_<KEY>`):
//!
//! * a `[github]` section of the `ah-rest-server --config` TOML file
//!   ([`TomlGitHubConfig`]);
//! * `AH_GITHUB_*` environment variables ([`GitHubAppSettings::from_env`]);
//! * `ah-rest-server` command-line flags ([`GitHubAppCliArgs`]).
//!
//! A layer overrides the layers below it field by field: the command line
//! over the environment over the TOML file over the defaults.
//!
//! The two secrets (the App's webhook secret and its OAuth client secret)
//! never come from the command line, where every local user can read them in
//! the process list, nor from the TOML file, which is not a secret store: they
//! are read from a file the server alone can read (a `*-file` key, an
//! `AH_GITHUB_*_FILE` variable or a `--github-*-file` flag naming it), or from
//! the environment variable itself, which a deployment fills from its
//! decrypted secret bundle. The App's private key is always a file
//! (`app-pem-file`), read when the server mints an App JWT.

use crate::config::{ServerConfig, read_private_secret_file};
use serde::Deserialize;
use std::path::PathBuf;
use zeroize::Zeroizing;

/// `AH_GITHUB_APP_ID`: [`ServerConfig::github_app_id`].
pub const GITHUB_APP_ID_ENV: &str = "AH_GITHUB_APP_ID";
/// `AH_GITHUB_APP_SLUG`: [`ServerConfig::github_app_slug`].
pub const GITHUB_APP_SLUG_ENV: &str = "AH_GITHUB_APP_SLUG";
/// `AH_GITHUB_APP_PEM_FILE`: [`ServerConfig::github_app_pem_path`].
pub const GITHUB_APP_PEM_FILE_ENV: &str = "AH_GITHUB_APP_PEM_FILE";
/// `AH_GITHUB_OAUTH_CLIENT_ID`: [`ServerConfig::github_oauth_client_id`].
pub const GITHUB_OAUTH_CLIENT_ID_ENV: &str = "AH_GITHUB_OAUTH_CLIENT_ID";
/// `AH_GITHUB_OAUTH_CLIENT_SECRET`: [`ServerConfig::github_oauth_client_secret`].
pub const GITHUB_OAUTH_CLIENT_SECRET_ENV: &str = "AH_GITHUB_OAUTH_CLIENT_SECRET";
/// `AH_GITHUB_OAUTH_CLIENT_SECRET_FILE`: a file holding
/// [`ServerConfig::github_oauth_client_secret`].
pub const GITHUB_OAUTH_CLIENT_SECRET_FILE_ENV: &str = "AH_GITHUB_OAUTH_CLIENT_SECRET_FILE";
/// `AH_GITHUB_WEBHOOK_SECRET`: [`ServerConfig::github_webhook_secret`].
pub const GITHUB_WEBHOOK_SECRET_ENV: &str = "AH_GITHUB_WEBHOOK_SECRET";
/// `AH_GITHUB_WEBHOOK_SECRET_FILE`: a file holding
/// [`ServerConfig::github_webhook_secret`].
pub const GITHUB_WEBHOOK_SECRET_FILE_ENV: &str = "AH_GITHUB_WEBHOOK_SECRET_FILE";
/// `AH_GITHUB_OAUTH_REDIRECT_URI`: [`ServerConfig::github_oauth_redirect_uri`].
pub const GITHUB_OAUTH_REDIRECT_URI_ENV: &str = "AH_GITHUB_OAUTH_REDIRECT_URI";
/// `AH_GITHUB_PER_INSTALL_CONCURRENCY`:
/// [`ServerConfig::github_per_install_concurrency`].
pub const GITHUB_PER_INSTALL_CONCURRENCY_ENV: &str = "AH_GITHUB_PER_INSTALL_CONCURRENCY";

/// Where one secret setting comes from.
#[derive(Clone)]
pub enum SecretSource {
    /// The value itself (only an environment variable carries one).
    Value(Zeroizing<String>),
    /// A file holding it, read only if it is a regular file that only this
    /// server's user can access; surrounding whitespace is trimmed.
    File(PathBuf),
}

impl std::fmt::Debug for SecretSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Value(_) => f.write_str("Value(<redacted>)"),
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
        }
    }
}

impl SecretSource {
    /// The secret, read from its file when it is one. An empty secret, and a
    /// file that is not a private regular file, are errors naming `setting`,
    /// never the secret.
    fn resolve(&self, setting: &str) -> Result<String, String> {
        let value = match self {
            Self::Value(value) => Zeroizing::new(value.trim().to_string()),
            Self::File(path) => {
                let raw =
                    Zeroizing::new(read_private_secret_file(path, &format!("{setting} file"))?);
                Zeroizing::new(raw.trim().to_string())
            }
        };
        if value.is_empty() {
            return Err(format!("{setting} is empty"));
        }
        Ok(value.to_string())
    }
}

/// One layer of the GitHub App settings: every field is optional, and a set
/// field overrides the same field of a lower layer
/// ([`GitHubAppSettings::over`]).
#[derive(Debug, Clone, Default)]
pub struct GitHubAppSettings {
    /// `app-id`.
    pub app_id: Option<u64>,
    /// `app-slug`.
    pub app_slug: Option<String>,
    /// `app-pem-file`: the App's PEM-encoded private key.
    pub app_pem_file: Option<PathBuf>,
    /// `oauth-client-id`.
    pub oauth_client_id: Option<String>,
    /// `oauth-client-secret` (environment only) or `oauth-client-secret-file`.
    pub oauth_client_secret: Option<SecretSource>,
    /// `webhook-secret` (environment only) or `webhook-secret-file`.
    pub webhook_secret: Option<SecretSource>,
    /// `oauth-redirect-uri`.
    pub oauth_redirect_uri: Option<String>,
    /// `per-install-concurrency` (positive).
    pub per_install_concurrency: Option<usize>,
}

/// `[github]` section of the `ah-rest-server` TOML file. It has no key for a
/// secret's value: `deny_unknown_fields` refuses `webhook-secret` and
/// `oauth-client-secret`, so a secret pasted into the file stops the server
/// instead of being served from a file that is not a secret store.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlGitHubConfig {
    /// `app-id`.
    #[serde(rename = "app-id")]
    pub app_id: Option<u64>,
    /// `app-slug`.
    #[serde(rename = "app-slug")]
    pub app_slug: Option<String>,
    /// `app-pem-file`.
    #[serde(rename = "app-pem-file")]
    pub app_pem_file: Option<String>,
    /// `oauth-client-id`.
    #[serde(rename = "oauth-client-id")]
    pub oauth_client_id: Option<String>,
    /// `oauth-client-secret-file`.
    #[serde(rename = "oauth-client-secret-file")]
    pub oauth_client_secret_file: Option<String>,
    /// `webhook-secret-file`.
    #[serde(rename = "webhook-secret-file")]
    pub webhook_secret_file: Option<String>,
    /// `oauth-redirect-uri`.
    #[serde(rename = "oauth-redirect-uri")]
    pub oauth_redirect_uri: Option<String>,
    /// `per-install-concurrency`.
    #[serde(rename = "per-install-concurrency")]
    pub per_install_concurrency: Option<usize>,
}

/// The `ah-rest-server` flags of the GitHub App settings, flattened into the
/// binary's arguments. There is deliberately no flag for a secret's value
/// (`--github-webhook-secret`, `--github-oauth-client-secret`): a process's
/// arguments are visible to every local user, so the secrets are passed as
/// files.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct GitHubAppCliArgs {
    /// GitHub App id (`github.app-id`, `AH_GITHUB_APP_ID`).
    #[arg(long = "github-app-id", value_name = "ID")]
    pub app_id: Option<u64>,
    /// GitHub App slug (`github.app-slug`, `AH_GITHUB_APP_SLUG`).
    #[arg(long = "github-app-slug", value_name = "SLUG")]
    pub app_slug: Option<String>,
    /// File holding the GitHub App's PEM private key (`github.app-pem-file`,
    /// `AH_GITHUB_APP_PEM_FILE`).
    #[arg(long = "github-app-pem-file", value_name = "PATH")]
    pub app_pem_file: Option<PathBuf>,
    /// OAuth client id of the GitHub App (`github.oauth-client-id`,
    /// `AH_GITHUB_OAUTH_CLIENT_ID`).
    #[arg(long = "github-oauth-client-id", value_name = "ID")]
    pub oauth_client_id: Option<String>,
    /// File holding the GitHub App's OAuth client secret
    /// (`github.oauth-client-secret-file`, `AH_GITHUB_OAUTH_CLIENT_SECRET_FILE`).
    #[arg(long = "github-oauth-client-secret-file", value_name = "PATH")]
    pub oauth_client_secret_file: Option<PathBuf>,
    /// File holding the GitHub App's webhook secret
    /// (`github.webhook-secret-file`, `AH_GITHUB_WEBHOOK_SECRET_FILE`).
    #[arg(long = "github-webhook-secret-file", value_name = "PATH")]
    pub webhook_secret_file: Option<PathBuf>,
    /// Redirect URI of "Sign in with GitHub" (`github.oauth-redirect-uri`,
    /// `AH_GITHUB_OAUTH_REDIRECT_URI`).
    #[arg(long = "github-oauth-redirect-uri", value_name = "URI")]
    pub oauth_redirect_uri: Option<String>,
    /// In-flight GitHub API calls per installation
    /// (`github.per-install-concurrency`, `AH_GITHUB_PER_INSTALL_CONCURRENCY`).
    #[arg(long = "github-per-install-concurrency", value_name = "N")]
    pub per_install_concurrency: Option<usize>,
}

impl GitHubAppSettings {
    /// The command-line layer.
    pub fn from_cli(args: &GitHubAppCliArgs) -> Self {
        Self {
            app_id: args.app_id,
            app_slug: args.app_slug.clone(),
            app_pem_file: args.app_pem_file.clone(),
            oauth_client_id: args.oauth_client_id.clone(),
            oauth_client_secret: args.oauth_client_secret_file.clone().map(SecretSource::File),
            webhook_secret: args.webhook_secret_file.clone().map(SecretSource::File),
            oauth_redirect_uri: args.oauth_redirect_uri.clone(),
            per_install_concurrency: args.per_install_concurrency,
        }
    }

    /// The TOML layer (`[github]`).
    pub fn from_toml(section: &TomlGitHubConfig) -> Self {
        Self {
            app_id: section.app_id,
            app_slug: section.app_slug.clone(),
            app_pem_file: section.app_pem_file.as_ref().map(PathBuf::from),
            oauth_client_id: section.oauth_client_id.clone(),
            oauth_client_secret: section
                .oauth_client_secret_file
                .as_ref()
                .map(|path| SecretSource::File(PathBuf::from(path))),
            webhook_secret: section
                .webhook_secret_file
                .as_ref()
                .map(|path| SecretSource::File(PathBuf::from(path))),
            oauth_redirect_uri: section.oauth_redirect_uri.clone(),
            per_install_concurrency: section.per_install_concurrency,
        }
    }

    /// The environment layer, read through `lookup` (an empty or blank value
    /// counts as unset). Setting both a secret's variable and its `_FILE`
    /// variable is an error, as is an app id or a concurrency that is not a
    /// number: one would silently shadow the other, or a typo would leave the
    /// setting at its default.
    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());
        let secret = |value_env: &str, file_env: &str| match (get(value_env), get(file_env)) {
            (Some(_), Some(_)) => Err(format!("set only one of {value_env} and {file_env}")),
            (Some(value), None) => Ok(Some(SecretSource::Value(Zeroizing::new(value)))),
            (None, Some(path)) => Ok(Some(SecretSource::File(PathBuf::from(path.trim())))),
            (None, None) => Ok(None),
        };
        let number = |name: &str| {
            get(name)
                .map(|raw| {
                    raw.trim()
                        .parse::<u64>()
                        .map_err(|_| format!("{name} must be a non-negative integer, got {raw:?}"))
                })
                .transpose()
        };
        let per_install_concurrency = number(GITHUB_PER_INSTALL_CONCURRENCY_ENV)?
            .map(|value| {
                usize::try_from(value)
                    .map_err(|_| format!("{GITHUB_PER_INSTALL_CONCURRENCY_ENV} is too large"))
            })
            .transpose()?;
        Ok(Self {
            app_id: number(GITHUB_APP_ID_ENV)?,
            app_slug: get(GITHUB_APP_SLUG_ENV).map(|value| value.trim().to_string()),
            app_pem_file: get(GITHUB_APP_PEM_FILE_ENV).map(|path| PathBuf::from(path.trim())),
            oauth_client_id: get(GITHUB_OAUTH_CLIENT_ID_ENV).map(|value| value.trim().to_string()),
            oauth_client_secret: secret(
                GITHUB_OAUTH_CLIENT_SECRET_ENV,
                GITHUB_OAUTH_CLIENT_SECRET_FILE_ENV,
            )?,
            webhook_secret: secret(GITHUB_WEBHOOK_SECRET_ENV, GITHUB_WEBHOOK_SECRET_FILE_ENV)?,
            oauth_redirect_uri: get(GITHUB_OAUTH_REDIRECT_URI_ENV)
                .map(|value| value.trim().to_string()),
            per_install_concurrency,
        })
    }

    /// [`Self::from_env`] over the process environment.
    pub fn from_process_env() -> Result<Self, String> {
        Self::from_env(|name| std::env::var(name).ok())
    }

    /// This layer over `lower`: each field this layer sets wins.
    pub fn over(self, lower: Self) -> Self {
        Self {
            app_id: self.app_id.or(lower.app_id),
            app_slug: self.app_slug.or(lower.app_slug),
            app_pem_file: self.app_pem_file.or(lower.app_pem_file),
            oauth_client_id: self.oauth_client_id.or(lower.oauth_client_id),
            oauth_client_secret: self.oauth_client_secret.or(lower.oauth_client_secret),
            webhook_secret: self.webhook_secret.or(lower.webhook_secret),
            oauth_redirect_uri: self.oauth_redirect_uri.or(lower.oauth_redirect_uri),
            per_install_concurrency: self.per_install_concurrency.or(lower.per_install_concurrency),
        }
    }

    /// Write the fields this layer sets into `config`, reading the secret
    /// files. Nothing is written unless every field resolves, so a
    /// provisioning mistake (an unreadable, shared or empty secret file, a
    /// zero concurrency) refuses the configuration instead of starting a
    /// server with fewer settings than the operator configured.
    pub fn apply_to(&self, config: &mut ServerConfig) -> Result<(), String> {
        let oauth_client_secret = self
            .oauth_client_secret
            .as_ref()
            .map(|source| source.resolve("github.oauth-client-secret"))
            .transpose()?;
        let webhook_secret = self
            .webhook_secret
            .as_ref()
            .map(|source| source.resolve("github.webhook-secret"))
            .transpose()?;
        if self.per_install_concurrency == Some(0) {
            return Err("github.per-install-concurrency must be positive".to_string());
        }
        if let Some(app_id) = self.app_id {
            config.github_app_id = Some(app_id);
        }
        if let Some(slug) = &self.app_slug {
            config.github_app_slug = Some(slug.clone());
        }
        if let Some(path) = &self.app_pem_file {
            config.github_app_pem_path = Some(path.clone());
        }
        if let Some(client_id) = &self.oauth_client_id {
            config.github_oauth_client_id = Some(client_id.clone());
        }
        if let Some(secret) = oauth_client_secret {
            config.github_oauth_client_secret = Some(secret);
        }
        if let Some(secret) = webhook_secret {
            config.github_webhook_secret = Some(secret);
        }
        if let Some(uri) = &self.oauth_redirect_uri {
            config.github_oauth_redirect_uri = uri.clone();
        }
        if let Some(concurrency) = self.per_install_concurrency {
            config.github_per_install_concurrency = concurrency;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! The layering, the secret sources and the refusals of the GitHub App
    //! settings, over real files in a temporary directory. The environment is
    //! a map handed to [`GitHubAppSettings::from_env`], not the process
    //! environment, so the tests do not race other tests in the process.

    use super::*;
    use clap::Parser;
    use std::collections::HashMap;

    /// A binary whose arguments are the GitHub flags alone, as `ah-rest-server`
    /// flattens them into its own.
    #[derive(Parser, Debug)]
    struct Binary {
        #[command(flatten)]
        github: GitHubAppCliArgs,
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> =
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name| map.get(name).cloned()
    }

    #[cfg(unix)]
    fn private_file(dir: &std::path::Path, name: &str, contents: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    fn toml_layer(text: &str) -> GitHubAppSettings {
        let section: TomlGitHubConfig = toml::from_str(text).expect("valid [github] section");
        GitHubAppSettings::from_toml(&section)
    }

    /// The command line overrides the environment, which overrides the TOML
    /// file, field by field; a field no layer sets keeps its default.
    #[cfg(unix)]
    #[test]
    fn github_settings_layer_cli_over_env_over_toml() {
        let dir = tempfile::tempdir().unwrap();
        let toml_secret = private_file(dir.path(), "toml-webhook", "from-toml\n");
        let cli_secret = private_file(dir.path(), "cli-webhook", "  from-cli-file \n");
        let client_secret = private_file(dir.path(), "client", "client-from-toml\n");
        let toml = toml_layer(&format!(
            r#"
            app-id = 1
            app-slug = "toml-slug"
            app-pem-file = "/run/agent-harbor/github-app.pem"
            oauth-client-id = "toml-client"
            oauth-client-secret-file = "{}"
            webhook-secret-file = "{}"
            oauth-redirect-uri = "https://toml.example/api/v1/chat/github/user-oauth-callback"
            per-install-concurrency = 3
            "#,
            client_secret.display(),
            toml_secret.display(),
        ));
        let environment = GitHubAppSettings::from_env(env(&[
            (GITHUB_APP_ID_ENV, "2"),
            (GITHUB_APP_SLUG_ENV, "env-slug"),
            (GITHUB_WEBHOOK_SECRET_ENV, "from-env"),
            (GITHUB_PER_INSTALL_CONCURRENCY_ENV, "7"),
        ]))
        .unwrap();
        let cli = Binary::try_parse_from([
            "ah-rest-server",
            "--github-app-id",
            "3",
            "--github-webhook-secret-file",
            cli_secret.to_str().unwrap(),
        ])
        .unwrap();

        // TOML alone.
        let mut config = ServerConfig::default();
        toml.clone().apply_to(&mut config).unwrap();
        assert_eq!(config.github_app_id, Some(1));
        assert_eq!(config.github_webhook_secret.as_deref(), Some("from-toml"));
        assert_eq!(
            config.github_oauth_client_secret.as_deref(),
            Some("client-from-toml")
        );
        assert_eq!(config.github_per_install_concurrency, 3);

        // The environment over the TOML file.
        let mut config = ServerConfig::default();
        environment.clone().over(toml.clone()).apply_to(&mut config).unwrap();
        assert_eq!(config.github_app_id, Some(2));
        assert_eq!(config.github_app_slug.as_deref(), Some("env-slug"));
        assert_eq!(config.github_webhook_secret.as_deref(), Some("from-env"));
        assert_eq!(config.github_per_install_concurrency, 7);
        assert_eq!(
            config.github_oauth_client_id.as_deref(),
            Some("toml-client")
        );

        // The command line over both.
        let mut config = ServerConfig::default();
        GitHubAppSettings::from_cli(&cli.github)
            .over(environment)
            .over(toml)
            .apply_to(&mut config)
            .unwrap();
        assert_eq!(config.github_app_id, Some(3));
        assert_eq!(config.github_app_slug.as_deref(), Some("env-slug"));
        assert_eq!(
            config.github_webhook_secret.as_deref(),
            Some("from-cli-file")
        );
        assert_eq!(
            config.github_oauth_client_secret.as_deref(),
            Some("client-from-toml")
        );
        assert_eq!(
            config.github_app_pem_path.as_deref(),
            Some(std::path::Path::new("/run/agent-harbor/github-app.pem"))
        );
        assert_eq!(
            config.github_oauth_redirect_uri,
            "https://toml.example/api/v1/chat/github/user-oauth-callback"
        );
        assert_eq!(config.github_per_install_concurrency, 7);

        // No layer: the defaults.
        let mut config = ServerConfig::default();
        GitHubAppSettings::default().apply_to(&mut config).unwrap();
        let defaults = ServerConfig::default();
        assert_eq!(config.github_app_id, None);
        assert_eq!(config.github_webhook_secret, None);
        assert_eq!(
            config.github_oauth_redirect_uri,
            defaults.github_oauth_redirect_uri
        );
        assert_eq!(
            config.github_per_install_concurrency,
            defaults.github_per_install_concurrency
        );
    }

    /// A secret file must be a regular file only its owner can access, and
    /// hold a non-empty secret; the error names the setting, never the secret.
    /// Nothing is applied when one setting fails.
    #[cfg(unix)]
    #[test]
    fn github_secret_files_must_be_private_and_non_empty() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shared = private_file(dir.path(), "shared", "the-webhook-secret\n");
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o644)).unwrap();
        let empty = private_file(dir.path(), "empty", " \n");
        let missing = dir.path().join("missing");
        for (path, expected) in [
            (&shared, "group or others"),
            (&empty, "github.webhook-secret is empty"),
            (&missing, "github.webhook-secret file"),
        ] {
            let mut config = ServerConfig::default();
            let error = GitHubAppSettings {
                app_id: Some(9),
                webhook_secret: Some(SecretSource::File(path.clone())),
                ..Default::default()
            }
            .apply_to(&mut config)
            .unwrap_err();
            assert!(error.contains(expected), "{}: {error}", path.display());
            assert!(!error.contains("the-webhook-secret"), "{error}");
            assert_eq!(config.github_app_id, None, "nothing applied on an error");
        }
        let dir_error = GitHubAppSettings {
            oauth_client_secret: Some(SecretSource::File(dir.path().to_path_buf())),
            ..Default::default()
        }
        .apply_to(&mut ServerConfig::default())
        .unwrap_err();
        assert!(dir_error.contains("not a regular file"), "{dir_error}");
    }

    /// No flag takes a secret's value: `--github-webhook-secret` and
    /// `--github-oauth-client-secret` are unknown arguments, so a secret is
    /// never in the process list. The file flags are accepted.
    #[test]
    fn github_secret_values_have_no_command_line_flag() {
        for flag in ["--github-webhook-secret", "--github-oauth-client-secret"] {
            let error = Binary::try_parse_from(["ah-rest-server", flag, "s3cret"]).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{flag}: {error}"
            );
        }
        let parsed = Binary::try_parse_from([
            "ah-rest-server",
            "--github-webhook-secret-file",
            "/run/secrets/webhook",
            "--github-oauth-client-secret-file",
            "/run/secrets/client",
        ])
        .unwrap();
        assert_eq!(
            parsed.github.webhook_secret_file.as_deref(),
            Some(std::path::Path::new("/run/secrets/webhook"))
        );
    }

    /// The TOML section has no key for a secret's value, and refuses one.
    #[test]
    fn github_toml_section_refuses_inline_secrets() {
        for key in ["webhook-secret", "oauth-client-secret"] {
            let error = toml::from_str::<TomlGitHubConfig>(&format!("{key} = \"s3cret\""))
                .unwrap_err()
                .to_string();
            assert!(error.contains(key), "{key}: {error}");
        }
    }

    /// Both a secret's variable and its `_FILE` variable, a non-numeric app id
    /// or concurrency and a zero concurrency are refused; blank values are
    /// unset.
    #[test]
    fn github_environment_refuses_ambiguous_or_malformed_values() {
        let both = GitHubAppSettings::from_env(env(&[
            (GITHUB_WEBHOOK_SECRET_ENV, "a"),
            (GITHUB_WEBHOOK_SECRET_FILE_ENV, "/run/secrets/webhook"),
        ]))
        .unwrap_err();
        assert!(both.contains(GITHUB_WEBHOOK_SECRET_FILE_ENV), "{both}");
        let both = GitHubAppSettings::from_env(env(&[
            (GITHUB_OAUTH_CLIENT_SECRET_ENV, "a"),
            (GITHUB_OAUTH_CLIENT_SECRET_FILE_ENV, "/run/secrets/client"),
        ]))
        .unwrap_err();
        assert!(both.contains(GITHUB_OAUTH_CLIENT_SECRET_FILE_ENV), "{both}");
        for (name, value) in [
            (GITHUB_APP_ID_ENV, "agent-harbor"),
            (GITHUB_PER_INSTALL_CONCURRENCY_ENV, "-1"),
        ] {
            let error = GitHubAppSettings::from_env(env(&[(name, value)])).unwrap_err();
            assert!(error.contains(name), "{error}");
        }
        let zero =
            GitHubAppSettings::from_env(env(&[(GITHUB_PER_INSTALL_CONCURRENCY_ENV, "0")])).unwrap();
        assert!(zero.apply_to(&mut ServerConfig::default()).unwrap_err().contains("positive"));
        let blank = GitHubAppSettings::from_env(env(&[
            (GITHUB_WEBHOOK_SECRET_ENV, "  "),
            (GITHUB_APP_ID_ENV, ""),
        ]))
        .unwrap();
        assert!(blank.webhook_secret.is_none() && blank.app_id.is_none());
        // A secret's value never reaches a `Debug` rendering.
        let value =
            GitHubAppSettings::from_env(env(&[(GITHUB_WEBHOOK_SECRET_ENV, "s3cret")])).unwrap();
        assert!(!format!("{value:?}").contains("s3cret"));
    }
}
