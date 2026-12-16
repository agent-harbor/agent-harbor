// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CPAF access fragment: the credential and restore steps every
//! service's setup runs (`specs/Cloud-Environments.md` § One setup fragment
//! for every service; `specs/Cloud-Private-Artifact-Fetch.md` § The four
//! operations, § Shipped implementations).
//!
//! A family's `access` operation produces it: the shipped `github-release`
//! implementation is rendered here, and a workspace's own command is run
//! with its inputs as JSON on standard input and prints
//! `{"fragment": "<shell text>"}` on standard output.
//!
//! The fragment holds no credential. The credential is read from the
//! environment variable named by the family's `secret` (or the
//! environment's single declared secret), which the service fills in from
//! its secret store, or which provision writes into the setup text where the
//! service has no store (Claude Code). Tracing is off around every line that
//! touches it, and it reaches `curl` through `--config -` on standard input,
//! never a command line. Agent Harbor never fetches bundle parts itself
//! (CENV-D1): `restore.sh` does, with the token in `REPRO_BUNDLE_TOKEN` (U1).

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use ah_process_output::ReliableWaitWithOutput as _;
use serde::Serialize;

use crate::declaration::{DeclaredEnvironment, Family, Operation, is_repo_slug};
use crate::service::{CredentialTier, ServiceId};

/// The shipped access implementation of CPAF § Shipped implementations.
pub const GITHUB_RELEASE: &str = "github-release";

/// The setup text of a family's access operation for one credential tier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AccessFragment {
    /// The family.
    pub family: String,
    /// The tier the fragment was made for.
    pub tier: CredentialTier,
    /// The environment variable the setup reads the credential from, when
    /// the artifacts are private.
    pub secret: Option<String>,
    /// The shell text (bash): credential, restore and the restore check.
    pub text: String,
}

/// Why no access fragment could be made.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccessError {
    /// The family's access operation is not one this build ships.
    #[error(
        "family {family:?}: unknown shipped access implementation {implementation:?}; expected \"github-release\" or a `command`"
    )]
    UnknownImplementation {
        /// The family.
        family: String,
        /// The implementation named.
        implementation: String,
    },
    /// A required parameter is missing or invalid.
    #[error("family {family:?}: {reason}")]
    Invalid {
        /// The family.
        family: String,
        /// Why.
        reason: String,
    },
    /// The workspace's access command failed or printed no fragment.
    #[error("family {family:?}: the access command {program:?} failed: {reason}")]
    Command {
        /// The family.
        family: String,
        /// The program.
        program: String,
        /// Why (its exit status and the tail of its standard error).
        reason: String,
    },
}

/// The access fragment of `env`'s family for `service`'s credential tier.
/// `workspace_root` is the directory a `command` operation runs in.
pub fn resolve_access(
    env: &DeclaredEnvironment,
    family: &Family,
    service: ServiceId,
    workspace_root: &Path,
) -> Result<AccessFragment, AccessError> {
    let tier = service.credential_tier();
    let secret = credential_name(env, family)?;
    match &family.access {
        Operation::Shipped { implementation, .. } if implementation == GITHUB_RELEASE => {
            github_release_fragment(env, family, tier, secret)
        }
        Operation::Shipped { implementation, .. } => Err(AccessError::UnknownImplementation {
            family: family.name.clone(),
            implementation: implementation.clone(),
        }),
        Operation::Command { argv } => {
            let text = run_access_command(
                env,
                family,
                service,
                tier,
                secret.as_deref(),
                argv,
                workspace_root,
            )?;
            Ok(AccessFragment {
                family: family.name.clone(),
                tier,
                secret,
                text,
            })
        }
    }
}

/// The variable the credential is read from: the access operation's
/// `secret`, else the environment's one declared secret, else none (a
/// public artifact host).
fn credential_name(
    env: &DeclaredEnvironment,
    family: &Family,
) -> Result<Option<String>, AccessError> {
    let invalid = |reason: String| AccessError::Invalid {
        family: family.name.clone(),
        reason,
    };
    if let Some(named) = family.access.param_str("secret") {
        if !env.secrets.iter().any(|s| s == named) {
            return Err(invalid(format!(
                "access names secret {named:?}, which environment {:?} does not declare in `secrets`",
                env.name
            )));
        }
        return Ok(Some(named.to_string()));
    }
    match env.secrets.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(one.clone())),
        _ => Err(invalid(format!(
            "environment {:?} declares several secrets; name the artifact reader with `access = {{ …, secret = \"NAME\" }}`",
            env.name
        ))),
    }
}

/// Shell-quote `text` for bash (single quotes; `'` closed and escaped).
pub fn shell_quote(text: &str) -> String {
    if !text.is_empty()
        && text.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@+,".contains(c))
    {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The shipped `github-release` fragment.
fn github_release_fragment(
    env: &DeclaredEnvironment,
    family: &Family,
    tier: CredentialTier,
    secret: Option<String>,
) -> Result<AccessFragment, AccessError> {
    let invalid = |reason: String| AccessError::Invalid {
        family: family.name.clone(),
        reason,
    };
    let repository = family
        .access
        .param_str("repository")
        .or_else(|| family.upload.param_str("repository"))
        .ok_or_else(|| {
            invalid("github-release access needs `repository` (on `access` or `upload`)".into())
        })?;
    if !is_repo_slug(repository) {
        return Err(invalid(format!(
            "repository {repository:?} is not `owner/name`"
        )));
    }
    let app_id = family.access.param_int("app-id");
    let installation_id = family.access.param_int("installation-id");
    let app = match (app_id, installation_id) {
        (Some(app), Some(installation)) if app > 0 && installation > 0 => Some((app, installation)),
        (None, None) => None,
        _ => {
            return Err(invalid(
                "`app-id` and `installation-id` are given together, as positive integers".into(),
            ));
        }
    };
    let tag = format!("latest-{}", family.name);
    let mut out = String::new();
    let line = |out: &mut String, text: &str| {
        out.push_str(text);
        out.push('\n');
    };

    line(
        &mut out,
        &format!("# ah: access (CPAF github-release), family {}", family.name),
    );
    line(&mut out, "ah_gh_api=https://api.github.com");
    line(&mut out, &format!("ah_repo={repository}"));
    line(&mut out, &format!("ah_tag={tag}"));
    // The token reaches curl as a `--config` header on standard input, never
    // on its command line. curl (7.58 and later) drops a custom
    // Authorization header on a redirect to another host, so the asset
    // host never sees it (CPAF § Shipped implementations).
    line(&mut out, "ah_curl() {");
    line(&mut out, "  if [ -n \"${REPRO_BUNDLE_TOKEN:-}\" ]; then");
    line(
        &mut out,
        "    printf 'header = \"Authorization: Bearer %s\"\\n' \"$REPRO_BUNDLE_TOKEN\" \\",
    );
    line(
        &mut out,
        "      | curl --proto '=https' --proto-redir '=https' -fsSL --config - \"$@\"",
    );
    line(&mut out, "  else");
    line(
        &mut out,
        "    curl --proto '=https' --proto-redir '=https' -fsSL \"$@\"",
    );
    line(&mut out, "  fi");
    line(&mut out, "}");

    if let Some(secret) = &secret {
        line(&mut out, "");
        line(
            &mut out,
            "# ah: credential. Tracing stays off while the credential is in a variable.",
        );
        line(&mut out, "set +x");
        line(
            &mut out,
            &format!(": \"${{{secret}:?the artifact-reader credential {secret} is not set}}\""),
        );
        match (tier, app) {
            (CredentialTier::LongLived, Some((app, installation))) => {
                let repo_name = repository.split_once('/').map_or(repository, |(_, n)| n);
                // A GitHub App JWT (RS256, <https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-json-web-token-jwt-for-a-github-app>),
                // exchanged for an installation token restricted to the
                // artifact repository and Contents: read
                // (<https://docs.github.com/en/rest/apps/apps#create-an-installation-access-token-for-an-app>).
                line(
                    &mut out,
                    "ah_b64url() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }",
                );
                line(&mut out, "ah_now=$(date +%s)");
                line(
                    &mut out,
                    "ah_jwt_h=$(printf '{\"alg\":\"RS256\",\"typ\":\"JWT\"}' | ah_b64url)",
                );
                line(
                    &mut out,
                    &format!(
                        "ah_jwt_p=$(printf '{{\"iat\":%s,\"exp\":%s,\"iss\":\"{app}\"}}' \"$((ah_now - 60))\" \"$((ah_now + 540))\" | ah_b64url)"
                    ),
                );
                line(
                    &mut out,
                    &format!(
                        "ah_jwt_s=$(printf '%s.%s' \"$ah_jwt_h\" \"$ah_jwt_p\" | openssl dgst -sha256 -binary -sign <(printf '%s\\n' \"${secret}\") | ah_b64url)"
                    ),
                );
                line(
                    &mut out,
                    "REPRO_BUNDLE_TOKEN=\"$ah_jwt_h.$ah_jwt_p.$ah_jwt_s\"",
                );
                line(
                    &mut out,
                    &format!(
                        "REPRO_BUNDLE_TOKEN=$(ah_curl -X POST -H 'Accept: application/vnd.github+json' -d '{{\"repositories\":[\"{repo_name}\"],\"permissions\":{{\"contents\":\"read\"}}}}' \"$ah_gh_api/app/installations/{installation}/access_tokens\" | sed -n 's/.*\"token\": *\"\\([^\"]*\\)\".*/\\1/p')"
                    ),
                );
                line(
                    &mut out,
                    &format!("unset {secret} ah_jwt_h ah_jwt_p ah_jwt_s ah_now"),
                );
                line(
                    &mut out,
                    "[ -n \"$REPRO_BUNDLE_TOKEN\" ] || { echo 'ah: could not mint an artifact-reader token' >&2; exit 1; }",
                );
            }
            // The refreshed tier's secret is an installation token the fleet
            // rewrites; the long-lived tier without an App is the fallback
            // fine-grained token (CPAF § The read credential).
            _ => {
                line(&mut out, &format!("REPRO_BUNDLE_TOKEN=\"${secret}\""));
                line(&mut out, &format!("unset {secret}"));
            }
        }
        line(&mut out, "export REPRO_BUNDLE_TOKEN");
    }

    line(&mut out, "");
    line(
        &mut out,
        &format!(
            "# ah: restore {} from the family's latest pointer (CENV-D3).",
            env.bundle.selector
        ),
    );
    line(&mut out, "ah_restore=$(mktemp)");
    line(
        &mut out,
        "ah_asset=$(ah_curl -H 'Accept: application/vnd.github+json' \"$ah_gh_api/repos/$ah_repo/releases/tags/$ah_tag\" \\",
    );
    line(
        &mut out,
        "  | tr -d '\\n' | sed -n 's/.*\"url\": *\"\\([^\"]*\\/releases\\/assets\\/[0-9]*\\)\"[^{}]*\"name\": *\"restore\\.sh\".*/\\1/p')",
    );
    line(
        &mut out,
        "[ -n \"$ah_asset\" ] || { echo \"ah: no restore.sh in release $ah_tag of $ah_repo\" >&2; exit 1; }",
    );
    line(
        &mut out,
        "ah_curl -H 'Accept: application/octet-stream' -o \"$ah_restore\" \"$ah_asset\"",
    );
    // `restore.sh` exits 0 after refusing a half unless REPRO_BUNDLE_STRICT
    // is set (reprobuild-pm spec/Workspace-Bundles.md §7), so a setup would
    // otherwise start a task without its software.
    line(
        &mut out,
        "if ! REPRO_BUNDLE_STRICT=1 bash \"$ah_restore\" --activate \"github-release:$ah_repo@$ah_tag\"; then",
    );
    line(
        &mut out,
        "  unset REPRO_BUNDLE_TOKEN; rm -f \"$ah_restore\"",
    );
    line(
        &mut out,
        &format!(
            "  echo 'ah: bundle {} was not restored; see /var/log/repro-bundle.log' >&2",
            env.bundle.selector
        ),
    );
    line(&mut out, "  exit 1");
    line(&mut out, "fi");
    line(&mut out, "unset REPRO_BUNDLE_TOKEN; rm -f \"$ah_restore\"");

    Ok(AccessFragment {
        family: family.name.clone(),
        tier,
        secret,
        text: out,
    })
}

/// The JSON a workspace's access command reads on standard input.
#[derive(Serialize)]
struct AccessCommandInput<'a> {
    operation: &'static str,
    family: &'a str,
    environment: &'a str,
    selector: &'a str,
    service: ServiceId,
    tier: CredentialTier,
    secret: Option<&'a str>,
}

#[derive(serde::Deserialize)]
struct AccessCommandOutput {
    fragment: String,
}

fn run_access_command(
    env: &DeclaredEnvironment,
    family: &Family,
    service: ServiceId,
    tier: CredentialTier,
    secret: Option<&str>,
    argv: &[String],
    workspace_root: &Path,
) -> Result<String, AccessError> {
    let failed = |reason: String| AccessError::Command {
        family: family.name.clone(),
        program: argv[0].clone(),
        reason,
    };
    let input = serde_json::to_vec(&AccessCommandInput {
        operation: "access",
        family: &family.name,
        environment: &env.name,
        selector: &env.bundle.selector,
        service,
        tier,
        secret,
    })
    .map_err(|e| failed(e.to_string()))?;
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(workspace_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| failed(format!("cannot start it: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A command that exits without reading its input closes the pipe;
        // its exit status says whether that was a failure.
        let _ = stdin.write_all(&input);
    }
    let output = child.reliable_wait_with_output().map_err(|e| failed(e.to_string()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr
            .lines()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        return Err(failed(format!("{} ({})", output.status, tail.trim())));
    }
    let parsed: AccessCommandOutput = serde_json::from_slice(&output.stdout)
        .map_err(|e| failed(format!("its output is not {{\"fragment\": \"…\"}}: {e}")))?;
    if parsed.fragment.trim().is_empty() {
        return Err(failed("it printed an empty fragment".into()));
    }
    if let Some(found) = ah_domain_types::secret_patterns::find_secrets(&parsed.fragment).first() {
        return Err(failed(format!(
            "its fragment holds a credential ({}); a fragment reads credentials from the environment",
            found.kind.label()
        )));
    }
    let mut text = parsed.fragment;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_leaves_plain_words_and_quotes_the_rest() {
        assert_eq!(shell_quote("repro"), "repro");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote(""), "''");
    }
}
