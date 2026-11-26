# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The module's variables mirror the parameters of the AWS account contract
# (specs/Cloud-VM-AWS-Account-Contract.md, "Parameters"); each description
# names the parameter it carries. No variable holds a secret (AWC-AREQ9): the
# long-lived credential is minted outside Terraform (scripts/mint-credential.sh).

variable "name_prefix" {
  description = "Prefix of every named resource the module creates (roles, policies, the user, the reaper, the budget). Role and policy names are contract parameters, so any value works."
  type        = string
  default     = "agent-harbor"

  validation {
    condition     = can(regex("^[A-Za-z][A-Za-z0-9-]{0,30}$", var.name_prefix))
    error_message = "name_prefix must start with a letter and hold at most 31 letters, digits or hyphens."
  }
}

variable "iam_path" {
  description = "IAM path of the roles, user and policies."
  type        = string
  default     = "/agent-harbor/"

  validation {
    condition     = can(regex("^/([A-Za-z0-9+=,.@_-]+/)*$", var.iam_path))
    error_message = "iam_path must start and end with '/'."
  }
}

variable "regions" {
  description = "Contract parameter `regions`: the regions sessions may use. The reaper runs in the provider's region and reaps all of these."
  type        = list(string)
  default     = ["us-east-1"]

  validation {
    condition     = length(var.regions) > 0 && alltrue([for r in var.regions : can(regex("^[a-z]{2}(-[a-z]+)+-[0-9]$", r))])
    error_message = "regions must name at least one region, each like us-east-1."
  }
}

variable "network" {
  description = <<-EOT
    Contract parameters `network.mode` and `network.ingress`.
      mode = "default-vpc": sessions use the default VPC's subnets.
      mode = "given":       sessions use subnet_ids (and may use security_group_ids) of vpc_id.
      mode = "managed":     the module creates a VPC (cidr_block) with one public subnet per AZ.
    ingress_cidrs: who a per-run security group admits; empty means the operator's own address, which ah determines at launch.
  EOT
  type = object({
    mode               = optional(string, "default-vpc")
    vpc_id             = optional(string)
    subnet_ids         = optional(list(string), [])
    security_group_ids = optional(list(string), [])
    cidr_block         = optional(string, "10.80.0.0/16")
    subnet_count       = optional(number, 2)
    ingress_cidrs      = optional(list(string), [])
  })
  default = {}

  validation {
    condition     = contains(["default-vpc", "given", "managed"], var.network.mode)
    error_message = "network.mode must be default-vpc, given or managed."
  }
  validation {
    condition     = var.network.mode != "given" || (var.network.vpc_id != null && length(var.network.subnet_ids) > 0)
    error_message = "network.mode = given needs vpc_id and at least one subnet id."
  }
  validation {
    condition     = var.network.mode != "managed" || (can(cidrhost(var.network.cidr_block, 0)) && var.network.subnet_count >= 1 && var.network.subnet_count <= 6)
    error_message = "network.mode = managed needs a valid cidr_block and 1 to 6 subnets."
  }
  validation {
    condition     = alltrue([for c in var.network.ingress_cidrs : can(cidrhost(c, 0))])
    error_message = "network.ingress_cidrs must be CIDR blocks."
  }
}

variable "instance_types" {
  description = "Contract parameter `instance_types`: the allowlist the provisioner may launch."
  type        = list(string)
  default     = ["t3.small", "t3.medium"]

  validation {
    condition     = length(var.instance_types) > 0 && alltrue([for t in var.instance_types : can(regex("^[a-z0-9-]+\\.[a-z0-9]+$", t))])
    error_message = "instance_types must name at least one instance type, each like t3.small (no wildcards)."
  }
}

variable "limits" {
  description = "Contract parameters `limits.instances`, `limits.vcpus`, `limits.max_deadline` (minutes) and `limits.volume_gib`. The counts are enforced by ah and the doctor and watched here by alarms (AWS will not lower its quotas below the defaults); the longest deadline is enforced by ah and the reaper's cap."
  type = object({
    instances            = optional(number, 4)
    vcpus                = optional(number, 8)
    max_deadline_minutes = optional(number, 240)
    volume_gib           = optional(number, 100)
  })
  default = {}

  validation {
    condition = (
      var.limits.instances >= 1 && var.limits.vcpus >= 1 &&
      var.limits.max_deadline_minutes >= 5 && var.limits.max_deadline_minutes <= 10080 &&
      var.limits.volume_gib >= 1 && var.limits.volume_gib <= 16384
    )
    error_message = "limits: instances and vcpus at least 1, max_deadline_minutes 5 to 10080, volume_gib 1 to 16384."
  }
}

variable "ami_owners" {
  description = "Contract parameter `ami.owners`: account ids (or the alias amazon) images may come from. Empty means this account (where the Agent Harbor session image is built) and Canonical (099720109477)."
  type        = list(string)
  default     = []

  validation {
    condition     = alltrue([for o in var.ami_owners : can(regex("^([0-9]{12}|amazon|aws-marketplace)$", o))])
    error_message = "ami_owners must be 12-digit account ids, amazon or aws-marketplace."
  }
}

variable "tags" {
  description = "Contract parameters `tags.prefix` and `tags.extra`. extra is passed to ah (output ah_config) to add to every session resource."
  type = object({
    prefix = optional(string, "ah:")
    extra  = optional(map(string), {})
  })
  default = {}

  validation {
    condition     = can(regex("^[A-Za-z0-9_.:/=+@-]{1,32}$", var.tags.prefix)) && !startswith(lower(var.tags.prefix), "aws:")
    error_message = "tags.prefix must be 1 to 32 tag-key characters and must not start with aws:."
  }
}

variable "resource_tags" {
  description = "Tags for the module's own resources (roles, the reaper, the budget). Never the session tags: the module's resources are not ah-managed and the reaper never touches them."
  type        = map(string)
  default     = {}
}

variable "credential" {
  description = <<-EOT
    Contract parameters `credential.source` and `credential.session_seconds` (AWC-AREQ2).
      sources: any of vault-static-key, roles-anywhere, profile, web-identity, ambient.
        vault-static-key creates the key's IAM user (AssumeRole, and self-rotation) (no access key: mint it with scripts/mint-credential.sh).
        roles-anywhere creates a trust anchor (roles_anywhere.ca_certificate_pem or .acm_pca_arn) and a profile.
        profile and ambient trust trusted_principal_arns (an SSO role, an instance or task role).
        web-identity trusts web_identity.provider_arn for the given audiences and subjects.
      allow_key_self_rotation: lets the IAM user rotate its own access key, so that ah rotates it on a schedule
        (iam:CreateAccessKey, DeleteAccessKey, ListAccessKeys and UpdateAccessKey on the user itself; nothing else
        in IAM). On by default; turn it off for a team that rotates the key by hand as an administrator.
  EOT
  type = object({
    sources                 = optional(list(string), ["vault-static-key"])
    session_seconds         = optional(number, 3600)
    trusted_principal_arns  = optional(list(string), [])
    allow_key_self_rotation = optional(bool, true)
    roles_anywhere = optional(object({
      ca_certificate_pem  = optional(string)
      acm_pca_arn         = optional(string)
      subject_common_name = string
    }))
    web_identity = optional(object({
      provider_arn = string
      audiences    = list(string)
      subjects     = list(string)
    }))
  })
  default = {}

  validation {
    condition = length(var.credential.sources) > 0 && alltrue([
      for s in var.credential.sources : contains(["vault-static-key", "roles-anywhere", "profile", "web-identity", "ambient"], s)
    ])
    error_message = "credential.sources must list one or more of vault-static-key, roles-anywhere, profile, web-identity, ambient."
  }
  validation {
    condition     = var.credential.session_seconds >= 900 && var.credential.session_seconds <= 3600
    error_message = "credential.session_seconds must be 900 to 3600 (AWC-AREQ2: at most one hour)."
  }
  validation {
    condition = !contains(var.credential.sources, "roles-anywhere") || (
      var.credential.roles_anywhere != null &&
      ((try(var.credential.roles_anywhere.ca_certificate_pem, null) != null) != (try(var.credential.roles_anywhere.acm_pca_arn, null) != null))
    )
    error_message = "credential.sources roles-anywhere needs roles_anywhere with exactly one of ca_certificate_pem or acm_pca_arn."
  }
  validation {
    condition = try(var.credential.roles_anywhere.ca_certificate_pem, null) == null || (
      can(regex("-----BEGIN CERTIFICATE-----", var.credential.roles_anywhere.ca_certificate_pem)) &&
      !can(regex("PRIVATE KEY", var.credential.roles_anywhere.ca_certificate_pem))
    )
    error_message = "credential.roles_anywhere.ca_certificate_pem must be the CA's certificate (PEM) and must not contain a private key."
  }
  validation {
    condition     = !(contains(var.credential.sources, "profile") || contains(var.credential.sources, "ambient")) || length(var.credential.trusted_principal_arns) > 0
    error_message = "credential.sources profile or ambient needs trusted_principal_arns."
  }
  validation {
    condition     = !contains(var.credential.sources, "web-identity") || var.credential.web_identity != null
    error_message = "credential.sources web-identity needs web_identity."
  }
}

variable "reaper" {
  description = "Contract parameters `reaper.period` and `reaper.grace` (minutes), plus the reaper's operational settings."
  type = object({
    period_minutes     = optional(number, 10)
    grace_minutes      = optional(number, 5)
    dry_run            = optional(bool, false)
    log_retention_days = optional(number, 30)
    max_wait_seconds   = optional(number, 300)
  })
  default = {}

  validation {
    condition = (
      var.reaper.period_minutes >= 1 && var.reaper.period_minutes <= 60 && floor(var.reaper.period_minutes) == var.reaper.period_minutes &&
      var.reaper.grace_minutes >= 0 && var.reaper.max_wait_seconds >= 0 && var.reaper.max_wait_seconds <= 600
    )
    error_message = "reaper: period_minutes a whole number 1 to 60, grace_minutes at least 0, max_wait_seconds 0 to 600."
  }
  validation {
    condition     = contains([1, 3, 5, 7, 14, 30, 60, 90, 120, 150, 180, 365, 400, 545, 731, 1096, 1827, 2192, 2557, 2922, 3288, 3653], var.reaper.log_retention_days)
    error_message = "reaper.log_retention_days must be a CloudWatch Logs retention value (1, 3, 5, 7, 14, 30, 60, 90, ...)."
  }
}

variable "budget" {
  description = "Contract parameters `budget.cap` and `budget.currency` (L4): a monthly budget with an alert at alert_percent and, at action_percent, the deny-create policy attached to the provisioner. scope = account (all spend) or managed (only spend tagged <prefix>managed=true; needs that cost allocation tag active)."
  type = object({
    cap            = number
    currency       = optional(string, "USD")
    alert_percent  = optional(number, 80)
    action_percent = optional(number, 100)
    alert_emails   = optional(list(string), [])
    scope          = optional(string, "account")
  })

  validation {
    condition     = var.budget.cap > 0 && var.budget.cap <= 1000000
    error_message = "budget.cap must be a positive amount (at most 1000000)."
  }
  validation {
    condition     = can(regex("^[A-Z]{3}$", var.budget.currency))
    error_message = "budget.currency must be a three-letter currency code."
  }
  validation {
    condition     = var.budget.alert_percent > 0 && var.budget.alert_percent < var.budget.action_percent && var.budget.action_percent <= 1000
    error_message = "budget.alert_percent must be positive and below action_percent."
  }
  validation {
    condition     = contains(["account", "managed"], var.budget.scope)
    error_message = "budget.scope must be account or managed."
  }
}

variable "boundary" {
  description = "Contract parameter `boundary.arn`: an existing permission boundary for the provisioner. Null means the module creates the reference boundary (recommended)."
  type = object({
    arn = optional(string)
  })
  default = {}
}

variable "guest" {
  description = "The optional guest instance profile (AWC-AREQ3). policy_json is what the session image needs from AWS (none by default); a boundary keeps it away from the provisioner, the reaper and billing whatever the policy says."
  type = object({
    enabled     = optional(bool, false)
    policy_json = optional(string)
  })
  default = {}
}

variable "alarm_emails" {
  description = "Addresses subscribed to the alarm topic (reaper failures, reaper deletions, vCPU and instance counts over the limits, budget alerts)."
  type        = list(string)
  default     = []
}

variable "doctor_max_age_days" {
  description = "Contract parameter `doctor.max_age`, passed to ah through output ah_config."
  type        = number
  default     = 7

  validation {
    condition     = var.doctor_max_age_days >= 1
    error_message = "doctor_max_age_days must be at least 1."
  }
}
