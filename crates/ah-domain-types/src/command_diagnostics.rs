// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Secret-safe rendering of process arguments for logs and diagnostics.
//!
//! Launch argv must remain byte-for-byte unchanged. Diagnostic renderings are
//! a separate projection: credential-bearing option values and environment
//! assignments are replaced before either `Display` or `Debug` formatting can
//! observe them. Keeping this in the dependency-light domain crate lets the
//! executor, recorder, and agent launchers share one rule.

const SENSITIVE_OPTIONS: &[&str] = &[
    "--llm-api-key",
    "--api-key",
    "--openai-api-key",
    "--auth-token",
    "--bootstrap-token",
    "--client-secret",
    "--credential",
    "--password",
    "--secret",
    "--token",
];

const REDACTED: &str = "[REDACTED]";

fn is_sensitive_option(value: &str) -> bool {
    if SENSITIVE_OPTIONS.iter().any(|candidate| value.eq_ignore_ascii_case(candidate)) {
        return true;
    }

    // Agent and helper CLIs have more role-specific spellings than this crate
    // should have to enumerate (`--bearer-token`, `--watchdog-token`,
    // `--shield-secret`, ...). Treat credential-shaped long options as
    // sensitive while leaving ordinary flags such as `--secret-shield-mode`
    // readable.
    let option = value.to_ascii_lowercase();
    option.starts_with("--")
        && ["-api-key", "-token", "-secret", "-password", "-credential"]
            .iter()
            .any(|suffix| option.ends_with(suffix))
}

fn is_sensitive_environment_name(value: &str) -> bool {
    let name = value
        .trim_matches(|character: char| character == '\'' || character == '"')
        .to_ascii_uppercase();
    name.ends_with("_API_KEY")
        || name.ends_with("_TOKEN")
        || name.ends_with("_SECRET")
        || name.ends_with("_PASSWORD")
        || name.ends_with("_CREDENTIAL")
        || name.ends_with("_AUTH_TOKEN")
        || name.ends_with("_ACCESS_TOKEN")
        || name.ends_with("_BOOTSTRAP_TOKEN")
        || name.ends_with("_CLIENT_SECRET")
        || name == "API_KEY"
        || name == "PASSWORD"
        || name == "SECRET"
        || name == "TOKEN"
}

fn redact_assignment(value: &str) -> Option<String> {
    let (name, assigned) = value.split_once('=')?;
    if is_sensitive_option(name) || is_sensitive_environment_name(name) {
        return Some(format!("{name}={REDACTED}"));
    }

    // `--agent-flags=OPENAI_API_KEY=...` and similar wrappers carry an
    // environment assignment as their own value. Preserve the wrapper name
    // while applying the same rule recursively to what it contains.
    redact_assignment(assigned).map(|redacted| format!("{name}={redacted}"))
}

fn redact_one_level(args: &[String]) -> Vec<String> {
    let mut redact_next = false;
    args.iter()
        .map(|arg| {
            if redact_next {
                redact_next = false;
                return REDACTED.to_string();
            }
            if is_sensitive_option(arg) {
                redact_next = true;
                return arg.clone();
            }
            redact_assignment(arg).unwrap_or_else(|| arg.clone())
        })
        .collect()
}

fn nested_shell_redaction(value: &str, remaining_depth: usize) -> Option<String> {
    if remaining_depth == 0 || !value.chars().any(char::is_whitespace) {
        return None;
    }
    let parsed = shell_words::split(value).ok()?;
    if parsed.len() < 2 {
        return None;
    }
    let mut redacted = redact_one_level(&parsed);
    for (original, rendered) in parsed.iter().zip(&mut redacted) {
        if original == rendered {
            if let Some(nested) = nested_shell_redaction(rendered, remaining_depth - 1) {
                *rendered = nested;
            }
        }
    }
    (redacted != parsed).then(|| shell_words::join(redacted.iter().map(String::as_str)))
}

/// The separators between a URL's scheme and its authority: `://` as written,
/// and `:\/\/` as a JSON encoder that escapes `/` writes it.
const URL_AUTHORITY_SEPARATORS: [&str; 2] = ["://", r":\/\/"];

/// True for a character that ends a URL's authority: `/`, `?` and `#` (RFC 3986
/// §3.2, <https://www.rfc-editor.org/rfc/rfc3986#section-3.2>), or one no URL
/// carries unencoded at all (§2; the WHATWG URL Standard also reads `\` as a
/// path separator), so a URL inside JSON or a shell string ends where its
/// quoting does. `'` is not one: it is a sub-delim, legal in a userinfo.
fn ends_url_authority(character: char) -> bool {
    matches!(
        character,
        '/' | '?' | '#' | '\\' | '"' | '<' | '>' | '`' | '{' | '}' | '|' | '^'
    ) || character.is_whitespace()
}

/// `value` with the userinfo of every URL in it masked, `None` when it has
/// none: `http://ah-session:<secret>@127.0.0.1:8080` renders as
/// `http://[REDACTED]@127.0.0.1:8080`.
///
/// A userinfo (RFC 3986 §3.2.1,
/// <https://www.rfc-editor.org/rfc/rfc3986#section-3.2.1>) is a credential
/// wherever it appears: the proxy secret in a connector server's `HTTPS_PROXY`
/// (issue #394), a token as a git remote's user name. The whole userinfo is
/// masked, user name included, up to the authority's **last** `@`, so a
/// password with a stray `@` in it is masked whole. Host and port stay
/// readable. The URL can sit anywhere in the argument: alone, as an option's or
/// an environment assignment's value, inside JSON or inside a shell command.
fn redact_url_userinfo(value: &str) -> Option<String> {
    let mut rendered = String::with_capacity(value.len());
    let mut rest = value;
    let mut masked = false;
    while let Some((at, separator_len)) = URL_AUTHORITY_SEPARATORS
        .iter()
        .filter_map(|separator| rest.find(separator).map(|at| (at, separator.len())))
        .min()
    {
        let authority_start = at + separator_len;
        rendered.push_str(&rest[..authority_start]);
        let after = &rest[authority_start..];
        let authority_len = after.find(ends_url_authority).unwrap_or(after.len());
        let authority = &after[..authority_len];
        match authority.rfind('@') {
            Some(userinfo_len) if userinfo_len > 0 => {
                rendered.push_str(REDACTED);
                rendered.push_str(&authority[userinfo_len..]);
                masked = true;
            }
            _ => rendered.push_str(authority),
        }
        rest = &after[authority_len..];
    }
    rendered.push_str(rest);
    masked.then_some(rendered)
}

/// Render argv without credential values.
///
/// Covers ordinary two-token options, `--name=value`, quoted values (the whole
/// value is discarded before `Debug` can quote it), sensitive environment
/// assignments, a shell command embedded in one argv element, and the userinfo
/// of any URL in any argument (see [`redact_url_userinfo`]). The returned
/// vector is only for diagnostics; callers must launch with the original.
pub fn redact_cli_args_for_diagnostics(args: &[String]) -> Vec<String> {
    redact_one_level(args)
        .into_iter()
        .map(|arg| nested_shell_redaction(&arg, 4).unwrap_or(arg))
        .map(|arg| redact_url_userinfo(&arg).unwrap_or(arg))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_diagnostics_redact_all_supported_argument_shapes_without_mutating_argv() {
        let secret = "deployment-secret-that-must-never-be-logged";
        let args = vec![
            "ah".to_string(),
            "--llm-api-key".to_string(),
            secret.to_string(),
            format!("--auth-token={secret}"),
            format!("--openai-api-key='{secret}'"),
            "--agent-flags".to_string(),
            format!("OPENAI_API_KEY={secret}"),
            format!("--agent-flags=GITHUB_TOKEN={secret}"),
            format!("sh -c \"ah agent start --llm-api-key '{secret}'\""),
            "--model".to_string(),
            "gpt-production".to_string(),
        ];

        let rendered = redact_cli_args_for_diagnostics(&args);
        let display = rendered.join(" ");
        let debug = format!("{rendered:?}");
        assert!(
            !display.contains(secret),
            "Display rendering leaked: {display}"
        );
        assert!(!debug.contains(secret), "Debug rendering leaked: {debug}");
        assert_eq!(rendered[1], "--llm-api-key");
        assert_eq!(rendered[2], REDACTED);
        assert_eq!(rendered[3], "--auth-token=[REDACTED]");
        assert_eq!(rendered[6], "OPENAI_API_KEY=[REDACTED]");
        assert_eq!(rendered[9..], args[9..]);
        assert_eq!(
            args[2], secret,
            "diagnostic projection must not mutate launch argv"
        );
    }

    #[test]
    fn cli_diagnostics_leave_non_sensitive_arguments_readable() {
        let args = vec![
            "ah".to_string(),
            "--model=gpt-production".to_string(),
            "--prompt".to_string(),
            "fix the tests".to_string(),
        ];
        assert_eq!(redact_cli_args_for_diagnostics(&args), args);
    }

    #[test]
    fn cli_diagnostics_cover_role_specific_secret_options_and_nested_shells() {
        let secret = "role-specific-secret-that-must-never-be-logged";
        let args = vec![
            "helper".to_string(),
            "--bearer-token".to_string(),
            secret.to_string(),
            format!("--shield-secret={secret}"),
            format!("sh -c \"sh -c 'helper --watchdog-token {secret}'\""),
            "--secret-shield-mode".to_string(),
            "strict".to_string(),
        ];

        let rendered = redact_cli_args_for_diagnostics(&args);
        assert!(!rendered.join(" ").contains(secret));
        assert_eq!(rendered[1], "--bearer-token");
        assert_eq!(rendered[2], REDACTED);
        assert_eq!(rendered[3], "--shield-secret=[REDACTED]");
        assert_eq!(&rendered[5..], &args[5..]);
    }

    /// Issue #394: a connector server's `HTTPS_PROXY` carries the session's
    /// broker secret as a URL userinfo, and a launcher that serialized the
    /// server's env onto argv (Amp's `--mcp-config '<json>'`) logged it.
    #[test]
    fn cli_diagnostics_mask_url_userinfo_wherever_a_url_appears() {
        let secret = "proxy-secret-that-must-never-be-logged";
        let proxy = format!("http://ah-session:{secret}@127.0.0.1:43123");
        let args = vec![
            "amp".to_string(),
            proxy.clone(),
            format!("--proxy=https://user:{secret}@proxy.example:8443/path?q=1#f"),
            format!("HTTPS_PROXY={proxy}"),
            format!(r#"{{"svc":{{"env":{{"HTTPS_PROXY":"{proxy}","LOG":"a@b"}}}}}}"#),
            format!(r#"{{"remote":"https:\/\/{secret}@git.example\/org\/repo.git"}}"#),
            format!("https://{secret}@git.example/org/repo.git"),
            format!("socks5://user:p@{secret}@10.0.0.1:1080"),
            format!("sh -c \"curl -x '{proxy}' https://api.example/v1\""),
        ];

        let rendered = redact_cli_args_for_diagnostics(&args);
        let display = rendered.join(" ");
        assert!(
            !display.contains(secret),
            "Display rendering leaked: {display}"
        );
        assert!(!format!("{rendered:?}").contains(secret));
        assert_eq!(rendered[1], "http://[REDACTED]@127.0.0.1:43123");
        assert_eq!(
            rendered[2],
            "--proxy=https://[REDACTED]@proxy.example:8443/path?q=1#f"
        );
        assert_eq!(rendered[3], "HTTPS_PROXY=http://[REDACTED]@127.0.0.1:43123");
        assert_eq!(
            rendered[4],
            r#"{"svc":{"env":{"HTTPS_PROXY":"http://[REDACTED]@127.0.0.1:43123","LOG":"a@b"}}}"#
        );
        assert_eq!(
            rendered[5],
            r#"{"remote":"https:\/\/[REDACTED]@git.example\/org\/repo.git"}"#
        );
        assert_eq!(rendered[6], "https://[REDACTED]@git.example/org/repo.git");
        assert_eq!(rendered[7], "socks5://[REDACTED]@10.0.0.1:1080");
        assert_eq!(
            rendered[8],
            "sh -c \"curl -x 'http://[REDACTED]@127.0.0.1:43123' https://api.example/v1\""
        );
        assert_eq!(
            args[1], proxy,
            "diagnostic projection must not mutate launch argv"
        );
    }

    #[test]
    fn cli_diagnostics_leave_urls_without_userinfo_readable() {
        let args = vec![
            "https://api.example/v1/items?owner=a@b".to_string(),
            "https://registry.example/@scope/pkg".to_string(),
            "--url=http://127.0.0.1:8080/path".to_string(),
            "git@github.com:org/repo.git".to_string(),
            "mailto:someone@example.org".to_string(),
            r#"{"url":"http://host:1","email":"a@b"}"#.to_string(),
            "see http://127.0.0.1:8080 then mail admin@example.org".to_string(),
        ];
        assert_eq!(redact_cli_args_for_diagnostics(&args), args);
    }
}
