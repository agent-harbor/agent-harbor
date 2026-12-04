// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rotation of the `aws-provisioner` static key (AWC-AREQ2: "rotated by `ah`
//! on a schedule").
//!
//! The key rotates **itself**, through the narrow self-rotation permission
//! the contract gives the provisioner's IAM user
//! (`specs/Cloud-VM-AWS-Account-Contract.md`, "Self-rotation permission"):
//! `iam:CreateAccessKey`, `iam:DeleteAccessKey` and `iam:ListAccessKeys` on
//! its own user (the contract also grants `iam:UpdateAccessKey`, which this
//! sequence does not need: the old key is deleted once the new one is stored). IAM resolves the user from the access key that signs the
//! request when no `UserName` is sent
//! (<https://docs.aws.amazon.com/IAM/latest/APIReference/API_CreateAccessKey.html>),
//! so the credential needs to know no user name, and the permission cannot
//! reach another user.
//!
//! # Order, and why a failure keeps the old key
//!
//! 1. `GetCallerIdentity` with the **old** key: it works, and says whose
//!    key it is.
//! 2. `ListAccessKeys` (the signing user's keys, the old one among them):
//!    the user has room for a second key (IAM allows two; a third is
//!    refused, and rotation stops without deleting anything it did not
//!    create).
//! 3. `CreateAccessKey`: the replacement exists next to the old key.
//! 4. **Verify** the replacement with `GetCallerIdentity`: it must answer,
//!    as the same principal, retried a few times because a new key takes a
//!    moment to propagate. If it does not, the replacement is deleted and the
//!    old key stays in the vault: nothing was lost.
//! 5. **Replace** the vault entry. If the vault refuses, the replacement is
//!    deleted and the old key stays.
//! 6. **Delete** the old key, signed with the new one. If this fails the
//!    rotation still succeeded (the vault holds the new key); the outcome
//!    reports the old key id that remains to delete.
//!
//! The old key is deleted only after the new one is verified and stored, so
//! at no point is there no working key.
//!
//! A no-op rotation: a request carries when it was asked for; if the vault
//! entry changed at or after that time (another device rotated it first),
//! nothing is called.

use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::aws_credentials::AwsEnvironment;
use crate::aws_provisioner::{
    AwsProvisionerCredential, ProvisionerError, ProvisionerMaterial, ProvisionerStore, Secret,
};
use crate::aws_query::{CallCredentials, QueryCall, QueryError, QueryService, execute, xml_text};

/// Tuning that tests and callers may change; the defaults suit real IAM.
#[derive(Debug, Clone)]
pub struct RotationOptions {
    /// How many times the replacement key is tried against STS before it is
    /// declared unusable.
    pub verify_attempts: u32,
    /// The pause between those tries (IAM propagation takes seconds).
    pub verify_delay: Duration,
}

impl Default for RotationOptions {
    fn default() -> Self {
        Self {
            verify_attempts: 6,
            verify_delay: Duration::from_secs(5),
        }
    }
}

/// What happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RotationOutcome {
    /// The vault entry changed at or after the request: nothing was called.
    NotNeeded {
        /// When the entry last changed.
        last_change: DateTime<Utc>,
    },
    /// The vault holds a new, verified key.
    Rotated {
        /// The key that was replaced.
        old_key_id: String,
        /// The key now in the vault.
        new_key_id: String,
        /// Whether the old key was deleted in IAM.
        old_key_deleted: bool,
        /// Why it was not, when it was not. The old key id above remains
        /// valid until it is deleted by hand.
        cleanup_error: Option<String>,
    },
}

/// Why a rotation did not replace the key. In every variant the vault still
/// holds the old, working key.
#[derive(Debug, thiserror::Error)]
pub enum RotationError {
    /// The credential cannot be rotated this way.
    #[error("not rotatable: {0}")]
    NotRotatable(String),
    /// The vault could not be read.
    #[error(transparent)]
    Store(#[from] ProvisionerError),
    /// An IAM or STS call failed before a replacement existed.
    #[error("{step} failed: {source}")]
    Call {
        /// The step.
        step: &'static str,
        /// The failure.
        #[source]
        source: QueryError,
    },
    /// The user already has two access keys, so no replacement can be made.
    #[error(
        "the IAM user already has {0} access keys (the IAM limit is two): delete the unused one \
         and rotate again; nothing was changed"
    )]
    NoRoomForSecondKey(usize),
    /// The replacement did not verify. It was deleted when `new_key_deleted`.
    #[error("the replacement key {new_key_id} did not verify ({detail}); the old key was kept{}",
        deletion_note(*.new_key_deleted))]
    VerifyFailed {
        /// The replacement's id.
        new_key_id: String,
        /// Why verification failed.
        detail: String,
        /// Whether the replacement was deleted again.
        new_key_deleted: bool,
    },
    /// The vault refused the new key. The old key was kept.
    #[error("the vault refused the replacement key {new_key_id} ({detail}); the old key was kept{}",
        deletion_note(*.new_key_deleted))]
    StoreFailed {
        /// The replacement's id.
        new_key_id: String,
        /// The vault's refusal.
        detail: String,
        /// Whether the replacement was deleted again.
        new_key_deleted: bool,
    },
}

/// What became of a replacement key that was not kept.
fn deletion_note(deleted: bool) -> &'static str {
    if deleted {
        " and the replacement was deleted"
    } else {
        " and the replacement could NOT be deleted: delete it by hand"
    }
}

/// A key as `CreateAccessKey` returns it.
struct NewKey {
    id: String,
    secret: Secret,
}

fn call(step: &'static str, result: Result<String, QueryError>) -> Result<String, RotationError> {
    result.map_err(|source| RotationError::Call { step, source })
}

/// Who a key belongs to, as `GetCallerIdentity` answers.
fn caller_identity(
    env: &AwsEnvironment,
    region: &str,
    creds: CallCredentials<'_>,
) -> Result<(String, String), QueryError> {
    let body = execute(QueryCall::signed(
        QueryService::Sts,
        env.endpoint_sts.as_deref(),
        region,
        "GetCallerIdentity",
        Vec::new(),
        creds,
    ))?;
    let doc = roxmltree::Document::parse(&body).map_err(|e| QueryError::Transport {
        action: "GetCallerIdentity".into(),
        detail: format!("the response is not XML: {e}"),
    })?;
    let field = |name: &str| {
        xml_text(&doc, name).ok_or_else(|| QueryError::Transport {
            action: "GetCallerIdentity".into(),
            detail: format!("the response has no <{name}>"),
        })
    };
    Ok((field("Account")?, field("Arn")?))
}

fn iam_call(
    env: &AwsEnvironment,
    action: &'static str,
    params: Vec<(String, String)>,
    creds: CallCredentials<'_>,
) -> Result<String, QueryError> {
    execute(QueryCall::signed(
        QueryService::Iam,
        env.endpoint_iam.as_deref(),
        "us-east-1",
        action,
        params,
        creds,
    ))
}

fn delete_key(
    env: &AwsEnvironment,
    key_id: &str,
    signer: CallCredentials<'_>,
) -> Result<(), QueryError> {
    iam_call(
        env,
        "DeleteAccessKey",
        vec![("AccessKeyId".to_string(), key_id.to_string())],
        signer,
    )
    .map(|_| ())
}

/// Rotate the static key of the vault credential `name`.
///
/// `request_time` is when the rotation was asked for: an entry that changed
/// at or after it is already newer and nothing is done.
pub fn rotate_static_key(
    store: &dyn ProvisionerStore,
    name: &str,
    request_time: DateTime<Utc>,
    env: &AwsEnvironment,
    options: &RotationOptions,
) -> Result<RotationOutcome, RotationError> {
    let credential = store.load(name)?;
    let last_change = credential.metadata.last_change();
    if last_change >= request_time {
        return Ok(RotationOutcome::NotNeeded { last_change });
    }
    let ProvisionerMaterial::StaticKey {
        access_key_id: old_id,
        secret_access_key: old_secret,
    } = &credential.material
    else {
        return Err(RotationError::NotRotatable(format!(
            "`{name}` is a Roles Anywhere certificate; rotate it by issuing a new certificate and \
             running `ah credentials aws add` again"
        )));
    };
    let region = credential.metadata.region.clone();
    let old = CallCredentials {
        access_key_id: old_id,
        secret_access_key: old_secret.expose(),
        session_token: None,
    };

    // 1. The old key works, and whose it is.
    let (account, old_arn) =
        caller_identity(env, &region, old).map_err(|source| RotationError::Call {
            step: "GetCallerIdentity (old key)",
            source,
        })?;
    if account != credential.metadata.account_id {
        return Err(RotationError::NotRotatable(format!(
            "the key belongs to account {account}, not the credential's account {}",
            credential.metadata.account_id
        )));
    }

    // 2. There is room for a second key.
    let listing = call(
        "ListAccessKeys",
        iam_call(env, "ListAccessKeys", Vec::new(), old),
    )?;
    let listed: Vec<String> = roxmltree::Document::parse(&listing)
        .map(|doc| {
            doc.descendants()
                .filter(|n| n.has_tag_name("AccessKeyId"))
                .filter_map(|n| n.text().map(|t| t.trim().to_string()))
                .collect()
        })
        .map_err(|e| RotationError::Call {
            step: "ListAccessKeys",
            source: QueryError::Transport {
                action: "ListAccessKeys".into(),
                detail: format!("the response is not XML: {e}"),
            },
        })?;
    if listed.len() >= 2 {
        return Err(RotationError::NoRoomForSecondKey(listed.len()));
    }

    // 3. The replacement.
    let created = call(
        "CreateAccessKey",
        iam_call(env, "CreateAccessKey", Vec::new(), old),
    )?;
    let new_key = parse_new_key(&created).map_err(|detail| RotationError::Call {
        step: "CreateAccessKey",
        source: QueryError::Transport {
            action: "CreateAccessKey".into(),
            detail,
        },
    })?;
    let new = CallCredentials {
        access_key_id: &new_key.id,
        secret_access_key: new_key.secret.expose(),
        session_token: None,
    };

    // 4. Verify it, as the same principal.
    if let Err(detail) = verify_new_key(env, &region, new, &old_arn, options) {
        let deleted = delete_key(env, &new_key.id, old).is_ok();
        return Err(RotationError::VerifyFailed {
            new_key_id: new_key.id,
            detail,
            new_key_deleted: deleted,
        });
    }

    // 5. Replace the vault entry.
    let mut replacement: AwsProvisionerCredential = credential.clone();
    replacement.metadata.key_id = new_key.id.clone();
    replacement.metadata.rotated_at = Some(Utc::now());
    replacement.material = ProvisionerMaterial::StaticKey {
        access_key_id: new_key.id.clone(),
        secret_access_key: new_key.secret.clone(),
    };
    if let Err(e) = store.replace(&replacement) {
        let deleted = delete_key(env, &new_key.id, old).is_ok();
        return Err(RotationError::StoreFailed {
            new_key_id: new_key.id,
            detail: e.to_string(),
            new_key_deleted: deleted,
        });
    }

    // 6. Delete the old key, proving the new one by signing with it.
    let cleanup = delete_key(env, old_id, new);
    Ok(RotationOutcome::Rotated {
        old_key_id: old_id.clone(),
        new_key_id: new_key.id.clone(),
        old_key_deleted: cleanup.is_ok(),
        cleanup_error: cleanup.err().map(|e| e.to_string()),
    })
}

fn parse_new_key(xml: &str) -> Result<NewKey, String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| format!("the response is not XML: {e}"))?;
    let field =
        |name: &str| xml_text(&doc, name).ok_or_else(|| format!("the response has no <{name}>"));
    Ok(NewKey {
        id: field("AccessKeyId")?,
        secret: Secret::new(field("SecretAccessKey")?),
    })
}

/// The replacement answers STS as the same principal as the old key.
fn verify_new_key(
    env: &AwsEnvironment,
    region: &str,
    new: CallCredentials<'_>,
    expected_arn: &str,
    options: &RotationOptions,
) -> Result<(), String> {
    let attempts = options.verify_attempts.max(1);
    let mut last = String::new();
    for attempt in 1..=attempts {
        match caller_identity(env, region, new) {
            Ok((_, arn)) if arn == expected_arn => return Ok(()),
            Ok((_, arn)) => {
                // A different principal is not a propagation delay.
                return Err(format!("it belongs to {arn}, not {expected_arn}"));
            }
            Err(e) => last = e.to_string(),
        }
        if attempt < attempts {
            std::thread::sleep(options.verify_delay);
        }
    }
    Err(format!("STS refused it {attempts} times: {last}"))
}
