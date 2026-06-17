#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
SC15_SCENARIO_NAME="aws"
# shellcheck disable=SC1091
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
export TERM=xterm AWS_ACCESS_KEY_ID=test AWS_SECRET_ACCESS_KEY=test AWS_REGION=us-east-1
export AWS_EC2_ENDPOINT="http://$MOCK_HOST:4566"
scenario_log "create via aws-ec2 against Moto (wire-shape only)"
scenario_launch aws-ec2
scenario_assert_moto_instance_created 4566
scenario_assert_moto_carrier_roundtrip 4566
scenario_log "PASS"
