# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

terraform {
  required_version = ">= 1.3"
  required_providers {
    # 1.62.0 is the oldest hcloud provider this module validates against
    # (`tofu validate`): hcloud_primary_ip.location exists from 1.58 and the
    # module omits assignee_type, which is required until 1.61.
    hcloud = {
      source  = "hetznercloud/hcloud"
      version = ">= 1.62.0"
    }
  }
}
