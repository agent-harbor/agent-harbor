// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading and writing one layer's account policies
//! (`specs/Fleet-Account-Repo-Policy.md` §"CLI", milestone FP3).
//!
//! The library half of `ah policy account <label> set|clear --scope <S>` and
//! `ah policy show --scope <S>` for the file-backed layers. Every write goes
//! through [`crate::writer`]'s compare-and-swap commit, so a concurrent
//! editor's change is never lost and the file's comments survive. Writes are
//! declarative and idempotent: setting the policy a layer already holds
//! writes nothing and reports `changed: false`.
//!
//! The fleet-wide database layers (org, team, workspace, repository) are not
//! written here: they are served from HMS and need its admin authorization
//! and audit (milestone FP4).

use std::path::Path;

use ah_config_types::account_policy::{AccountPolicyTable, AccountRepoPolicy};
use anyhow::{Context, Result, bail};

/// The dotted path of an account's policy table.
fn policy_key(token: &str) -> String {
    format!("credentials.account-policy.{token}")
}

/// Refuse an account token that cannot be a policy key: empty, or holding a
/// `.` (which would split the dotted path), whitespace, or a quote. The
/// grammar is `allowed-accounts`': a label, or `<agent>:<label>`.
pub fn validate_token(token: &str) -> Result<()> {
    let valid = !token.is_empty()
        && token.len() <= 128
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '@' | '+'))
        && token.matches(':').count() <= 1
        && !token.starts_with(':')
        && !token.ends_with(':');
    if !valid {
        bail!(
            "'{token}' is not an account label: use a label (`work`) or `<agent>:<label>` \
             (`claude:work`) with letters, digits, `-`, `_`, `@` or `+`"
        );
    }
    Ok(())
}

/// The account policies the configuration file at `path` holds; empty when
/// the file or the table is absent.
pub fn read_layer(path: &Path) -> Result<AccountPolicyTable> {
    if !path.exists() {
        return Ok(AccountPolicyTable::new());
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read the configuration file {}", path.display()))?;
    let document: toml::Value = toml::from_str(&text)
        .with_context(|| format!("parse the configuration file {}", path.display()))?;
    let Some(table) = document
        .get("credentials")
        .and_then(|credentials| credentials.get("account-policy"))
    else {
        return Ok(AccountPolicyTable::new());
    };
    table
        .clone()
        .try_into()
        .with_context(|| format!("[credentials.account-policy] in {}", path.display()))
}

/// Set `token`'s policy in the file at `path` to exactly `policy`. Returns
/// whether the file changed. An empty policy is refused: it restricts
/// nothing, and `clear` is the way to remove one.
pub fn set_policy(path: &Path, token: &str, policy: &AccountRepoPolicy) -> Result<bool> {
    validate_token(token)?;
    if !policy.restricts() {
        bail!(
            "the policy for '{token}' restricts nothing; give --only, --org, --tags, --allow-repo \
             or --deny-repo, or use `clear` to remove it"
        );
    }
    if read_layer(path)?.get(token) == Some(policy) {
        return Ok(false);
    }
    let value = toml::Value::try_from(policy).context("render the account policy")?;
    crate::writer::write_config_key(path, &policy_key(token), value)?;
    Ok(true)
}

/// Remove `token`'s policy from the file at `path`. Returns whether the file
/// changed (`false` when it held none).
pub fn clear_policy(path: &Path, token: &str) -> Result<bool> {
    validate_token(token)?;
    if !read_layer(path)?.contains_key(token) {
        return Ok(false);
    }
    crate::writer::remove_config_key_cas(
        path,
        &policy_key(token),
        &crate::writer::CasOptions::default(),
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only(classes: &[&str]) -> AccountRepoPolicy {
        AccountRepoPolicy {
            allowed_classifications: Some(classes.iter().map(|c| c.to_string()).collect()),
            ..Default::default()
        }
    }

    #[test]
    fn set_is_idempotent_and_keeps_the_rest_of_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# operator notes\n[credentials]\nnative-projection = false\n",
        )
        .expect("seed");

        assert!(set_policy(&path, "kimi", &only(&["open-source"])).expect("set"));
        assert!(
            !set_policy(&path, "kimi", &only(&["open-source"])).expect("again"),
            "an identical policy writes nothing"
        );
        assert!(set_policy(&path, "grok:gmail", &only(&["open-source"])).expect("qualified"));

        let layer = read_layer(&path).expect("read");
        assert_eq!(layer["kimi"], only(&["open-source"]));
        assert_eq!(layer["grok:gmail"], only(&["open-source"]));
        let text = std::fs::read_to_string(&path).expect("text");
        assert!(
            text.contains("# operator notes") && text.contains("native-projection = false"),
            "{text}"
        );

        // The file still loads through the configuration schema.
        let document: serde_json::Value =
            serde_json::to_value(toml::from_str::<toml::Value>(&text).expect("toml"))
                .expect("json");
        crate::loader::validate_against_schema(&document).expect("schema-valid");

        assert!(clear_policy(&path, "kimi").expect("clear"));
        assert!(!clear_policy(&path, "kimi").expect("clear again"));
        assert!(!read_layer(&path).expect("read").contains_key("kimi"));
    }

    #[test]
    fn empty_policies_and_bad_labels_are_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let error = set_policy(&path, "kimi", &AccountRepoPolicy::default()).expect_err("empty");
        assert!(error.to_string().contains("restricts nothing"), "{error}");
        for bad in ["", "a.b", "has space", ":x", "x:", "a:b:c", "quote\""] {
            assert!(
                set_policy(&path, bad, &only(&["open-source"])).is_err(),
                "{bad:?}"
            );
        }
        assert!(!path.exists(), "nothing was written");
        assert!(read_layer(&path).expect("absent file").is_empty());
    }
}
