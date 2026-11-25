# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The roles of AWC-AREQ3 and the credential sources of AWC-AREQ2. No access
# key, signing certificate or private key is a resource here (AWC-AREQ9):
# scripts/mint-credential.sh creates the long-lived credential outside
# Terraform and hands it straight to the vault.

# --- The permission boundary (created unless boundary.arn names one) -------

resource "aws_iam_policy" "boundary" {
  count       = local.create_boundary ? 1 : 0
  name        = local.names.boundary
  path        = var.iam_path
  description = "Agent Harbor: the cap on the session provisioner, whatever else is attached (AWC-AREQ3)."
  policy      = data.aws_iam_policy_document.boundary.minified_json
  tags        = local.module_tags
}

# --- The provisioner role (what ah assumes) --------------------------------

resource "aws_iam_role" "provisioner" {
  name                 = local.names.provisioner
  path                 = var.iam_path
  description          = "Agent Harbor: launches and tears down session VMs (AWC-AREQ3)."
  assume_role_policy   = data.aws_iam_policy_document.provisioner_trust.minified_json
  permissions_boundary = local.provisioner_boundary
  # STS sessions are at most one hour (AWC-AREQ2); 3600 is also IAM's minimum.
  max_session_duration = 3600
  tags                 = local.module_tags

  # The trust policy names the user by ARN; IAM refuses a principal that
  # does not exist yet.
  depends_on = [aws_iam_user.provisioner, aws_iam_policy.boundary]
}

resource "aws_iam_role_policy" "provisioner" {
  name   = "sessions"
  role   = aws_iam_role.provisioner.name
  policy = data.aws_iam_policy_document.provisioner.minified_json
}

# What the budget action attaches at the cap (L4). Not attached by Terraform.
resource "aws_iam_policy" "deny_create" {
  name        = local.names.deny_create
  path        = var.iam_path
  description = "Agent Harbor: attached to the provisioner by the budget action when the cap is reached (AWC-AREQ5 L4)."
  policy      = data.aws_iam_policy_document.deny_create.minified_json
  tags        = local.module_tags
}

# --- Credential source vault-static-key: the AssumeRole-only user ----------

resource "aws_iam_policy" "user_boundary" {
  count       = local.create_user ? 1 : 0
  name        = local.names.user_boundary
  path        = var.iam_path
  description = "Agent Harbor: caps the provisioner key's user at assuming the provisioner (AWC-AREQ2)."
  policy      = data.aws_iam_policy_document.user.minified_json
  tags        = local.module_tags
}

resource "aws_iam_user" "provisioner" {
  count                = local.create_user ? 1 : 0
  name                 = local.names.user
  path                 = var.iam_path
  permissions_boundary = local.arns.user_boundary
  # The access key is created by scripts/mint-credential.sh and rotated by
  # ah; it is never a Terraform resource (AWC-AREQ9). force_destroy lets a
  # destroy remove the user even though it holds that key.
  force_destroy = true
  tags          = local.module_tags

  depends_on = [aws_iam_policy.user_boundary]
}

resource "aws_iam_user_policy" "provisioner" {
  count  = local.create_user ? 1 : 0
  name   = "assume-provisioner"
  user   = aws_iam_user.provisioner[0].name
  policy = data.aws_iam_policy_document.user.minified_json
}

# --- Credential source roles-anywhere --------------------------------------

resource "aws_rolesanywhere_trust_anchor" "provisioner" {
  count   = local.create_ra ? 1 : 0
  name    = local.names.roles_anywhere
  enabled = true
  source {
    source_type = var.credential.roles_anywhere.acm_pca_arn != null ? "AWS_ACM_PCA" : "CERTIFICATE_BUNDLE"
    source_data {
      # The CA's certificate (public) or the private CA's ARN; never a key.
      acm_pca_arn           = var.credential.roles_anywhere.acm_pca_arn
      x509_certificate_data = var.credential.roles_anywhere.ca_certificate_pem
    }
  }
  tags = local.module_tags
}

resource "aws_rolesanywhere_profile" "provisioner" {
  count            = local.create_ra ? 1 : 0
  name             = local.names.roles_anywhere
  enabled          = true
  role_arns        = [aws_iam_role.provisioner.arn]
  duration_seconds = var.credential.session_seconds
  tags             = local.module_tags
}

# --- Guest instance profile (optional) -------------------------------------

resource "aws_iam_policy" "guest_boundary" {
  count       = var.guest.enabled ? 1 : 0
  name        = local.names.guest_boundary
  path        = var.iam_path
  description = "Agent Harbor: keeps session guests away from the provisioner, the reaper and billing (AWC-AREQ3)."
  policy      = data.aws_iam_policy_document.guest_boundary.minified_json
  tags        = local.module_tags
}

resource "aws_iam_role" "guest" {
  count                = var.guest.enabled ? 1 : 0
  name                 = local.names.guest
  path                 = var.iam_path
  description          = "Agent Harbor: the session guest's instance profile role (AWC-AREQ3)."
  assume_role_policy   = data.aws_iam_policy_document.guest_trust.minified_json
  permissions_boundary = local.arns.guest_boundary
  tags                 = local.module_tags
  depends_on           = [aws_iam_policy.guest_boundary]
}

resource "aws_iam_role_policy" "guest" {
  count  = var.guest.enabled && var.guest.policy_json != null ? 1 : 0
  name   = "session-image"
  role   = aws_iam_role.guest[0].name
  policy = var.guest.policy_json
}

resource "aws_iam_instance_profile" "guest" {
  count = var.guest.enabled ? 1 : 0
  name  = local.names.guest
  path  = var.iam_path
  role  = aws_iam_role.guest[0].name
  tags  = local.module_tags
}
