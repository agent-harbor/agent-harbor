#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Mint the long-lived AWS credential of the account contract outside
# Terraform and hand it straight to the Agent Harbor vault
# (specs/Cloud-VM-AWS-Account-Contract.md, AWC-AREQ2, AWC-AREQ8, AWC-AREQ9).
#
#   mint-credential.sh static-key --user <iam-user> --label <name> --role-arn <arn> [--region <r>]
#   mint-credential.sh roles-anywhere --label <name> --subject-cn <cn> --role-arn <arn>
#       --trust-anchor-arn <arn> --profile-arn <arn> (--acm-pca-arn <arn> | --sign-command <cmd>)
#       [--region <r>] [--validity-days <n>]
#
# Run it as an administrator of the account (an SSO profile: AWS_PROFILE).
# The module's outputs give every argument (provisioner_user_name,
# provisioner_role_arn, roles_anywhere).
#
# static-key creates the IAM user's access key (`aws iam create-access-key`)
# and refuses when the user already has one: rotation is `ah`'s job, through
# the user's own self-rotation permission (credential.allow_key_self_rotation,
# on by default).
# roles-anywhere generates a P-256 key and a CSR with openssl, has the CSR
# signed by the ACM private CA (or by --sign-command, which reads the CSR on
# stdin and prints the certificate PEM), and keeps the key.
#
# Either way the secret exists only in this shell's memory: it is captured
# from the minting command's stdout, never put in an argument or in the
# environment of another process, never written to a file, and given to
# `ah credentials push --kind aws-provisioner --from-stdin` on stdin as one
# JSON document. If the vault refuses it, a minted access key is deleted
# again, so no key exists outside the vault; a certificate is useless
# without its key, which goes with this process.
#
# Environment: AH (default ah) and AWS (default aws) name the CLIs; AWS_PROFILE
# selects the administrator's profile.
#
# Tested with recording stand-ins for aws and ah (tests/test_mint_credential.py);
# it has never been run against an account by the tests.

set -euo pipefail
set +x # never trace: a trace would print the secret
umask 077

AH="${AH:-ah}"
AWS="${AWS:-aws}"
export AWS_PAGER=""

die() {
  echo "mint-credential: $*" >&2
  exit 1
}

usage() {
  sed -n '9,14p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
}

# JSON string escaping for the payload, in the shell (no other process sees
# the values): backslash, quote and the control characters PEM and keys can
# hold.
json_string() {
  local s="$1"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  s="${s//$'\n'/\\n}"
  s="${s//$'\r'/\\r}"
  s="${s//$'\t'/\\t}"
  printf '"%s"' "$s"
}

# The one call that hands the secret to the vault: exactly
# `ah credentials push --kind aws-provisioner --account <label> --from-stdin`,
# the interface AWP1 implements (confirmed by the manager 2026-11-25). The
# payload is on stdin; nothing secret is an argument or touches a file.
vault_push() {
  local label="$1" payload="$2"
  printf '%s' "$payload" | "$AH" credentials push --kind aws-provisioner --account "$label" --from-stdin
}

# Refuse when the AWS CLI's history is on: it records every response,
# the new key's secret among them, in ~/.aws/cli/history.
require_no_cli_history() {
  local history
  history="$("$AWS" configure get cli_history 2>/dev/null || true)"
  if [[ "$history" == "enabled" ]]; then
    die "the AWS CLI's cli_history is enabled, which would store the new secret on disk; disable it first (aws configure set cli_history disabled)"
  fi
}

mint_static_key() {
  local user="" label="" role_arn="" region="${AWS_REGION:-us-east-1}"
  while (($#)); do
    case "$1" in
    --user)
      user="${2:?}"
      shift 2
      ;;
    --label)
      label="${2:?}"
      shift 2
      ;;
    --role-arn)
      role_arn="${2:?}"
      shift 2
      ;;
    --region)
      region="${2:?}"
      shift 2
      ;;
    *) usage ;;
    esac
  done
  [[ -n "$user" && -n "$label" && -n "$role_arn" ]] || usage
  require_no_cli_history

  local existing
  existing="$("$AWS" iam list-access-keys --user-name "$user" --query 'AccessKeyMetadata[].AccessKeyId' --output text --no-cli-pager)"
  if [[ -n "${existing//[[:space:]]/}" && "$existing" != "None" ]]; then
    die "user $user already has an access key ($existing); rotate it with ah (ah credentials rotate), do not mint a second one"
  fi

  local account
  account="$("$AWS" sts get-caller-identity --query Account --output text --no-cli-pager)"

  # The response holds the secret: captured into memory, never echoed.
  local response
  response="$("$AWS" iam create-access-key --user-name "$user" --output json --no-cli-pager)" ||
    die "creating the access key failed"
  local key_id secret created
  [[ "$response" =~ \"AccessKeyId\"[[:space:]]*:[[:space:]]*\"([A-Z0-9]+)\" ]] || die "no AccessKeyId in the create-access-key response"
  key_id="${BASH_REMATCH[1]}"
  [[ "$response" =~ \"SecretAccessKey\"[[:space:]]*:[[:space:]]*\"([A-Za-z0-9/+=]+)\" ]] || {
    "$AWS" iam delete-access-key --user-name "$user" --access-key-id "$key_id" --no-cli-pager || true
    die "no SecretAccessKey in the create-access-key response; the key was deleted"
  }
  secret="${BASH_REMATCH[1]}"
  created="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  response=""

  local payload
  payload="{\"kind\":\"aws-provisioner\",\"source\":\"vault-static-key\",\"account_id\":$(json_string "$account"),\"region\":$(json_string "$region"),\"role_arn\":$(json_string "$role_arn"),\"user_name\":$(json_string "$user"),\"access_key_id\":$(json_string "$key_id"),\"secret_access_key\":$(json_string "$secret"),\"created_at\":$(json_string "$created")}"
  secret=""

  if ! vault_push "$label" "$payload"; then
    payload=""
    echo "mint-credential: the vault refused the key; deleting it so no key exists outside the vault" >&2
    "$AWS" iam delete-access-key --user-name "$user" --access-key-id "$key_id" --no-cli-pager ||
      die "deleting access key $key_id of $user FAILED: delete it by hand (aws iam delete-access-key --user-name $user --access-key-id $key_id)"
    die "the key was not stored; nothing is left behind"
  fi
  payload=""
  echo "mint-credential: access key $key_id of $user is in the vault as $label"
}

mint_roles_anywhere() {
  local label="" cn="" role_arn="" anchor="" profile="" pca="" sign_cmd="" region="${AWS_REGION:-us-east-1}" days=365
  while (($#)); do
    case "$1" in
    --label)
      label="${2:?}"
      shift 2
      ;;
    --subject-cn)
      cn="${2:?}"
      shift 2
      ;;
    --role-arn)
      role_arn="${2:?}"
      shift 2
      ;;
    --trust-anchor-arn)
      anchor="${2:?}"
      shift 2
      ;;
    --profile-arn)
      profile="${2:?}"
      shift 2
      ;;
    --acm-pca-arn)
      pca="${2:?}"
      shift 2
      ;;
    --sign-command)
      sign_cmd="${2:?}"
      shift 2
      ;;
    --region)
      region="${2:?}"
      shift 2
      ;;
    --validity-days)
      days="${2:?}"
      shift 2
      ;;
    *) usage ;;
    esac
  done
  [[ -n "$label" && -n "$cn" && -n "$role_arn" && -n "$anchor" && -n "$profile" ]] || usage
  if [[ -n "$pca" && -n "$sign_cmd" ]] || [[ -z "$pca" && -z "$sign_cmd" ]]; then
    die "give exactly one of --acm-pca-arn and --sign-command"
  fi
  [[ "$cn" =~ ^[A-Za-z0-9._-]+$ ]] || die "--subject-cn must be letters, digits, dot, underscore or hyphen"
  [[ "$days" =~ ^[0-9]+$ ]] || die "--validity-days must be a number"

  # The key and the CSR: the key goes from openssl's stdout into memory and
  # back into openssl on stdin.
  local key csr cert chain=""
  key="$(openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256)" || die "generating the key failed"
  csr="$(printf '%s\n' "$key" | openssl req -new -key /dev/stdin -subj "/CN=$cn")" || die "creating the CSR failed"

  if [[ -n "$pca" ]]; then
    require_no_cli_history
    local cert_arn
    cert_arn="$(printf '%s\n' "$csr" | "$AWS" acm-pca issue-certificate --certificate-authority-arn "$pca" \
      --csr fileb:///dev/stdin --signing-algorithm SHA256WITHECDSA \
      --template-arn "arn:aws:acm-pca:::template/EndEntityClientAuthCertificate/V1" \
      --validity "Value=$days,Type=DAYS" --query CertificateArn --output text --no-cli-pager)" ||
      die "the private CA did not issue the certificate"
    "$AWS" acm-pca wait certificate-issued --certificate-authority-arn "$pca" --certificate-arn "$cert_arn" ||
      die "the certificate $cert_arn was not issued"
    # Certificate and chain are public; read them with the CLI's own query.
    cert="$("$AWS" acm-pca get-certificate --certificate-authority-arn "$pca" --certificate-arn "$cert_arn" --query Certificate --output text --no-cli-pager)" ||
      die "reading the certificate $cert_arn failed"
    chain="$("$AWS" acm-pca get-certificate --certificate-authority-arn "$pca" --certificate-arn "$cert_arn" --query CertificateChain --output text --no-cli-pager)" ||
      die "reading the chain of $cert_arn failed"
  else
    cert="$(printf '%s\n' "$csr" | bash -c "$sign_cmd")" || die "--sign-command failed"
  fi
  [[ "$cert" == *"-----BEGIN CERTIFICATE-----"* ]] || die "the signer returned no certificate"

  # The certificate must be for this key.
  local cert_pub key_pub
  cert_pub="$(printf '%s\n' "$cert" | openssl x509 -noout -pubkey)" || die "the certificate does not parse"
  key_pub="$(printf '%s\n' "$key" | openssl pkey -pubout)" || die "the key does not parse"
  [[ "$cert_pub" == "$key_pub" ]] || die "the certificate is not for the generated key"

  local payload
  payload="{\"kind\":\"aws-provisioner\",\"source\":\"roles-anywhere\",\"region\":$(json_string "$region"),\"role_arn\":$(json_string "$role_arn"),\"trust_anchor_arn\":$(json_string "$anchor"),\"profile_arn\":$(json_string "$profile"),\"certificate_pem\":$(json_string "$cert"),\"certificate_chain_pem\":$(json_string "$chain"),\"private_key_pem\":$(json_string "$key"),\"created_at\":$(json_string "$(date -u +%Y-%m-%dT%H:%M:%SZ)")}"
  key=""
  if ! vault_push "$label" "$payload"; then
    payload=""
    die "the vault refused the certificate; its key is discarded with this process, so the certificate cannot be used"
  fi
  payload=""
  echo "mint-credential: a Roles Anywhere certificate for CN=$cn is in the vault as $label"
}

case "${1:-}" in
static-key)
  shift
  mint_static_key "$@"
  ;;
roles-anywhere)
  shift
  mint_roles_anywhere "$@"
  ;;
*) usage ;;
esac
