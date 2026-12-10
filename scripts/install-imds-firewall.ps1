# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# install-imds-firewall.ps1 — Windows-guest counterpart to
# `packaging/sc27-base-images/ubuntu/install-imds-firewall.sh`.
#
# STATUS: STUB — deferred to the Windows-guest milestone tracked in
# the BI3 Outstanding Tasks section of
# `milestones/Cloud-VM-Bootstrap-Wire.plan.org`.
#
# The eventual implementation will use Windows Firewall outbound rules
# scoped via the service SID (S-1-5-80-*) of the `ah-enroll` and
# `spire-agent` Windows services.  Tracking notes:
#
#   - `New-NetFirewallRule -Direction Outbound -RemoteAddress 169.254.169.254
#       -Action Block -Service ahEnroll -Enabled True` and the
#       matching IPv6 rule for `fd00:ec2::254`.
#   - SID lookup via `(sc.exe showsid ahEnroll).Stdout`.
#   - Idempotency: remove existing rules with the AhImdsGuard rule
#     group prefix before re-creating.
#
# Until the Windows-guest base-image work lands this script is a stub
# that prints the design and exits non-zero so a deployer notices.

param(
  [switch]$CheckSyntax
)

$ErrorActionPreference = "Stop"

if ($CheckSyntax) {
  Write-Output "install-imds-firewall.ps1 is a stub; deferred per BI3 Outstanding Tasks"
  exit 2
}

Write-Error @"
install-imds-firewall.ps1 is not yet implemented.

The Windows-guest IMDS-leak guard is tracked in
`milestones/Cloud-VM-Bootstrap-Wire.plan.org §BI3` Outstanding Tasks.
The Linux equivalent (`packaging/sc27-base-images/ubuntu/install-imds-firewall.sh`) is the
reference shape; the Windows port lands with the broader Windows-guest
base-image milestone.
"@
exit 1
