#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Strict contract for the authorized Pages evidence and deployment workflows."""

from __future__ import annotations

import hashlib
import json
import os
import re
import stat
import subprocess
import sys
import tempfile
from collections.abc import Callable
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import yaml


ORDINAL_1_AUTHORIZATION = (
    "AHPR-MV03-RECOVER-RUN-33068640725-ATTEMPT-1-JOB-98504936089-"
    "F0E8ADC90262FFEA87F5B1E27321DEDE2F42D5C6"
)
ORDINAL_2_AUTHORIZATION = (
    "AHPR-MV03-RECOVER-O2-AFTER-FAILED-RUN-33122806575-ATTEMPT-1-"
    "JOB-98693646498-HEAD-658E663389FE1EEC79D3D92840F618608190461F-"
    "HTTP-400-DEPLOY-RUN-33068640725-ATTEMPT-1-JOB-98504936089-"
    "HEAD-F0E8ADC90262FFEA87F5B1E27321DEDE2F42D5C6"
)
ORDINAL_3_AUTHORIZATION = (
    "AHPR-MV03-RECOVER-O3-AFTER-FAILED-RUN-33126663362-ATTEMPT-1-"
    "JOB-98706342915-HEAD-3FF288BE8CB1139A1343E04B8013856BAC87D05F-"
    "JQ-NULL-TIMESTAMP-DEPLOY-RUN-33068640725-ATTEMPT-1-JOB-98504936089-"
    "HEAD-F0E8ADC90262FFEA87F5B1E27321DEDE2F42D5C6"
)
ORDINAL_4_AUTHORIZATION = (
    "AHPR-MV03-RECOVER-O4-AFTER-FAILED-RUN-33129098810-ATTEMPT-1-"
    "JOB-98714171768-HEAD-BF5C522C845983862EA5829F9496DD69B6A57FFC-"
    "POST-MATCH-TRANSFORM-VALIDATION-EXIT-1-DEPLOY-RUN-33068640725-"
    "ATTEMPT-1-JOB-98504936089-"
    "HEAD-F0E8ADC90262FFEA87F5B1E27321DEDE2F42D5C6"
)
# The consumed ordinal-4 token is retained only to execute the permanently
# unreachable historical shell in this contract suite.
AUTHORIZATION = ORDINAL_4_AUTHORIZATION
CONSUMED_AUTHORIZATIONS = (
    ORDINAL_1_AUTHORIZATION,
    ORDINAL_2_AUTHORIZATION,
    ORDINAL_3_AUTHORIZATION,
    ORDINAL_4_AUTHORIZATION,
)
UPLOAD_ARTIFACT = "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02"
WRANGLER_ACTION = "cloudflare/wrangler-action@9acf94ace14e7dc412b076f2c5c20b8ce93c79cd"
SUBMODULE_TOKEN_STEP = {
    "name": "Generate token for internal submodules",
    "id": "submodule-token",
    "uses": "actions/create-github-app-token@v3",
    "with": {
        "app-id": "${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}",
        "private-key": "${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}",
        "owner": "${{ github.repository_owner }}",
        "repositories": "agent-harbor\nagent-harbor-public\nplatform\n",
        "permission-contents": "read",
    },
}
SUBMODULE_CHECKOUT_STEP = {
    "name": "Checkout code with internal submodules",
    "uses": "actions/checkout@v5",
    "with": {
        "submodules": "recursive",
        "token": "${{ steps.submodule-token.outputs.token }}",
        "persist-credentials": "false",
    },
}
REJECT_IF = """${{ github.event_name == 'workflow_dispatch' &&
    (inputs.recover_production_webui_evidence ||
     inputs.recovery_authorization != '') }}"""
RECOVERY_IF = "${{ false }}"
DEPLOY_GUARD = """${{ github.event_name != 'workflow_dispatch' ||
    (!inputs.recover_production_webui_evidence &&
     inputs.recovery_authorization == '') }}"""
NON_PRODUCTION_DEPLOY_GUARD = """${{ github.event_name != 'workflow_dispatch' ||
    (!inputs.production_webui &&
     !inputs.recover_production_webui_evidence &&
     inputs.recovery_authorization == '') }}"""
FUTURE_IF = """${{ github.event_name == 'workflow_dispatch' &&
    inputs.production_webui &&
    !inputs.recover_production_webui_evidence &&
    inputs.recovery_authorization == '' &&
    needs.deploy-webui.result == 'success' }}"""
ACCOUNT_ID = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
API_TOKEN = "RECOVERY_TOKEN_MUST_NEVER_LEAK"
DEPLOYMENT_ID = "6ba1b8b7-2a7e-4c36-ae55-19bbce778d91"
DEPLOYMENT_URL = "https://3431b4d9.agent-harbor-webui.pages.dev"
ALIAS_URL = "https://main.agent-harbor-webui.pages.dev"
HEAD_SHA = "f0e8adc90262ffea87f5b1e27321dede2f42d5c6"
RECOVERY_SHA = "abcdef0123456789abcdef0123456789abcdef01"
API_URL = (
    f"https://api.cloudflare.com/client/v4/accounts/{ACCOUNT_ID}/pages/projects/"
    "agent-harbor-webui/deployments?env=production&page=1&per_page=10"
)
EXACT_TARGET_BLOCK = """        exact_target: (
          (.id | type) == "string" and
          (.id | test("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")) and
          .project_name == "agent-harbor-webui" and
          .environment == "production" and
          .deployment_trigger.metadata.branch == "main" and
          .deployment_trigger.metadata.commit_hash == "f0e8adc90262ffea87f5b1e27321dede2f42d5c6" and
          .url == "https://3431b4d9.agent-harbor-webui.pages.dev" and
          ($created_epoch | in_original_run_window) and
          ($modified_epoch | in_original_run_window) and
          .latest_stage.name == "deploy" and
          .latest_stage.status == "success" and
          ($stage_started_epoch | in_original_run_window) and
          ($stage_ended_epoch | in_original_run_window)
        )"""


class ContractError(AssertionError):
    """A workflow no longer satisfies the production evidence contract."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def require_order(text: str, fragments: list[str], context: str) -> None:
    position = -1
    for fragment in fragments:
        next_position = text.find(fragment, position + 1)
        require(next_position >= 0, f"{context}: missing {fragment!r}")
        require(next_position > position, f"{context}: reordered {fragment!r}")
        position = next_position


def require_parenthesized_jq_object_comparisons(text: str, context: str) -> None:
    """Reject jq object values whose comparison is outside outer parentheses.

    jq 1.8 accepts ``key: .value == "expected"`` and
    ``key: ($value | type) == "string"`` in an object constructor, but jq 1.6
    parses their comparison operators at the object-entry level and fails to
    compile them. This deliberately checks the grammar rather than invoking the
    locally installed jq, so a newer development tool cannot hide the defect.
    """

    # Blank double-quoted jq strings and comments before identifying entries,
    # so comparison-like literals and keys mentioned in comments cannot affect
    # the structural check. Newlines remain in place for exact diagnostics.
    masked = list(text)
    quoted = False
    escaped = False
    commented = False
    for index, character in enumerate(masked):
        if commented:
            if character == "\n":
                commented = False
            else:
                masked[index] = " "
            continue
        if quoted:
            masked[index] = " "
            if escaped:
                escaped = False
            elif character == "\\":
                escaped = True
            elif character == '"':
                quoted = False
            continue
        if character == '"':
            quoted = True
            masked[index] = " "
        elif character == "#":
            commented = True
            masked[index] = " "
    masked_text = "".join(masked)

    # jq object entries begin at a line boundary or after ``{``/``,``. Search
    # every such entry, including nested constructors inside a pipeline, then
    # scan its complete (possibly multi-line) value to the top-level delimiter.
    entry = re.compile(r"(?:^|[{,])[ \t]*[A-Za-z_][A-Za-z0-9_]*[ \t]*:", re.MULTILINE)
    offenses: list[tuple[int, str]] = []
    operators = ("==", "!=", ">=", "<=", ">", "<")
    for match in entry.finditer(masked_text):
        value_start = match.end()
        line_number = text.count("\n", 0, value_start) + 1
        parentheses = 0
        brackets = 0
        braces = 0
        comparison_at_entry_depth = False
        index = value_start
        while index < len(masked_text):
            character = masked_text[index]
            if character == "(":
                parentheses += 1
            elif character == ")":
                require(
                    parentheses > 0,
                    f"{context}: unmatched ')' after object entry on line "
                    f"{line_number}",
                )
                parentheses -= 1
            elif character == "[":
                brackets += 1
            elif character == "]":
                require(
                    brackets > 0,
                    f"{context}: unmatched ']' after object entry on line "
                    f"{line_number}",
                )
                brackets -= 1
            elif character == "{":
                braces += 1
            elif character == "}":
                if parentheses == brackets == braces == 0:
                    break
                require(
                    braces > 0,
                    f"{context}: unmatched '}}' after object entry on line "
                    f"{line_number}",
                )
                braces -= 1
            elif character == "," and parentheses == brackets == braces == 0:
                break
            else:
                operator = next(
                    (
                        candidate
                        for candidate in operators
                        if masked_text.startswith(candidate, index)
                    ),
                    None,
                )
                if operator is not None:
                    if parentheses == brackets == braces == 0:
                        comparison_at_entry_depth = True
                    index += len(operator) - 1
            index += 1
        if comparison_at_entry_depth:
            offenses.append((line_number, text.splitlines()[line_number - 1].strip()))
    require(
        not offenses,
        f"{context}: jq-1.6-incompatible comparison-valued object entries: {offenses}",
    )


def load_workflow(text: str, context: str) -> dict:
    try:
        value = yaml.load(text, Loader=yaml.BaseLoader)
    except yaml.YAMLError as error:
        raise ContractError(f"{context}: invalid YAML: {error}") from error
    require(isinstance(value, dict), f"{context}: workflow must be a mapping")
    return value


def validate_jq_parser_compatibility_contract() -> None:
    """Prove the static jq-1.6 grammar check is independent of local jq."""

    require_parenthesized_jq_object_comparisons(
        """{
  direct: (.project_name == "agent-harbor-webui"),
  type_check: (($created_epoch | type) == "number"),
  pipeline: (.candidate | .status != "failed"),
  nested: (.items | map({state: (.state == "ready")})),
  selected: [.items[] | select(.state == "ready")],
  # comment_only: .value == "not jq syntax here",
  literal: "operators == != >= <= > < are data"
}""",
        "compatible fixture",
    )
    for name, hostile in (
        ("direct", 'project_exact: .project_name == "agent-harbor-webui",'),
        ("type", 'created_timestamp_valid: ($created_epoch | type) == "number",'),
        ("not-equal", 'status_changed: .status != "ready",'),
        ("pipeline", 'type_valid: .created_on | type == "string",'),
        ("after-parentheses", 'type_valid: (.created_on | type) == "string",'),
        ("relational", "count_valid: .count >= 0,"),
        (
            "nested-object",
            'items: (.items | map({state_valid: .state == "ready"}))',
        ),
        (
            "multiline",
            """type_valid: (
  .created_on | type
) == "string",""",
        ),
    ):
        try:
            require_parenthesized_jq_object_comparisons(
                hostile, f"hostile {name} fixture"
            )
        except ContractError:
            continue
        raise ContractError(
            f"jq-1.6 grammar check accepted unparenthesized {name} comparison"
        )


def validate_test_wrapper() -> None:
    wrapper = (
        Path(__file__).with_name("production-webui-deploy-workflow-test").read_text()
    )
    contract_source = Path(__file__).read_text()
    for prohibited in (
        "pytest.mark." + "skip",
        "pytest.mark." + "xfail",
        "unittest." + "skip",
        "@" + "flaky",
    ):
        require(prohibited not in contract_source, "contract tests may not be ignored")
    require("set -euo pipefail" in wrapper, "workflow test must fail closed")
    require(
        'mktemp "${log_dir}/production-webui-deploy-workflow.XXXXXX.log"' in wrapper,
        "workflow test must preserve a unique full log",
    )
    require(
        '"$workflow" "$reusable" &&\n    actionlint' in wrapper,
        "actionlint success must not mask a failed executable contract",
    )
    require(
        "|| fail" in wrapper, "workflow test failures must surface their unique log"
    )


def validate_mode_truth_table() -> None:
    """Prove recovery is closed while both ordinary dispatch modes remain exact."""

    authorizations = (
        "",
        AUTHORIZATION,
        ORDINAL_1_AUTHORIZATION,
        ORDINAL_2_AUTHORIZATION,
        ORDINAL_3_AUTHORIZATION,
        f"{AUTHORIZATION}-MALFORMED",
        "wrong-confirmation",
    )
    refs = (
        ("refs/heads/main", "main"),
        ("refs/tags/main", "main"),
        ("refs/heads/dev", "dev"),
        ("refs/heads/main", "forged-main-name"),
    )
    for full_ref, ref_name in refs:
        for production in (False, True):
            for recovery in (False, True):
                for authorization in authorizations:
                    reject = recovery or authorization != ""
                    recover = False
                    deploy_webui = not recovery and authorization == ""
                    deploy_non_production = (
                        not production and not recovery and authorization == ""
                    )
                    record = production and not recovery and authorization == ""

                    valid_normal = (
                        not production and not recovery and authorization == ""
                    )
                    valid_production = (
                        production and not recovery and authorization == ""
                    )
                    valid_modes = sum((valid_normal, valid_production))
                    require(valid_modes <= 1, "manual modes overlap")

                    if reject:
                        require(
                            not recover
                            and not deploy_webui
                            and not deploy_non_production
                            and not record,
                            "rejected dispatch could still deploy, recover, or record",
                        )
                    elif valid_normal:
                        require(
                            deploy_webui
                            and deploy_non_production
                            and not recover
                            and not record,
                            "ordinary dispatch behavior changed",
                        )
                    elif valid_production:
                        require(
                            deploy_webui
                            and record
                            and not recover
                            and not deploy_non_production,
                            "production dispatch behavior changed",
                        )
                    else:
                        raise ContractError("unclassified dispatch mode did not reject")

                    if recovery or authorization in CONSUMED_AUTHORIZATIONS:
                        require(
                            reject
                            and not recover
                            and not deploy_webui
                            and not deploy_non_production
                            and not record,
                            "recovery dispatch did not enter only the reject mode",
                        )

    for event_name in ("pull_request", "merge_group", "workflow_run"):
        deploy_guard = event_name != "workflow_dispatch" or False
        non_production_guard = event_name != "workflow_dispatch" or False
        # The exact deploy guards short-circuit on the event name, independently
        # of absent `inputs` values and GitHub's loose equality rules.
        require(
            deploy_guard and non_production_guard,
            f"{event_name} no longer keeps all four existing deploy jobs",
        )


def validate(workflow_text: str, reusable_text: str) -> None:
    workflow = load_workflow(workflow_text, "deploy-sites")
    reusable = load_workflow(reusable_text, "reusable-deploy-site")
    require(
        all(token not in workflow_text for token in CONSUMED_AUTHORIZATIONS[:-1]),
        "old recovery authorizations must not remain in workflow source",
    )

    triggers = workflow.get("on", {})
    require(
        set(triggers)
        == {"pull_request", "merge_group", "workflow_dispatch", "workflow_run"},
        "existing PR, merge-queue, dispatch, and workflow-run triggers must remain enabled",
    )
    require(triggers["pull_request"] == {"branches": ["dev"]}, "PR trigger changed")
    # The deploy-site checks are required on `dev`, which merges through a
    # merge queue; without this trigger every queued PR waits forever.
    require(
        triggers["merge_group"] == {"types": ["checks_requested"]},
        "merge-queue trigger changed",
    )
    require(
        triggers["workflow_run"]
        == {"workflows": ["CI"], "types": ["completed"], "branches": ["dev", "**"]},
        "workflow-run trigger changed",
    )
    inputs = triggers["workflow_dispatch"]["inputs"]
    require(
        set(inputs)
        == {
            "production_webui",
            "recover_production_webui_evidence",
            "recovery_authorization",
        },
        "dispatch inputs must remain closed",
    )
    require(inputs["production_webui"]["type"] == "boolean", "production mode type")
    require(inputs["production_webui"]["default"] == "false", "production default")
    require(
        inputs["production_webui"]["required"] == "true", "production input required"
    )
    require(
        inputs["recover_production_webui_evidence"]["type"] == "boolean",
        "evidence mode must be boolean",
    )
    require(
        inputs["recover_production_webui_evidence"]["default"] == "false",
        "evidence mode must default closed",
    )
    require(
        inputs["recover_production_webui_evidence"]["required"] == "true",
        "evidence input required",
    )
    require(
        inputs["recover_production_webui_evidence"]["description"]
        == "Closed historical evidence switch; every true value is rejected",
        "closed evidence input description changed",
    )
    require(
        inputs["recovery_authorization"]["default"] == "",
        "recovery authorization must default empty",
    )
    require(
        inputs["recovery_authorization"]["type"] == "string"
        and inputs["recovery_authorization"]["required"] == "false",
        "authorization must be an optional string",
    )
    require(
        inputs["recovery_authorization"]["description"]
        == "Closed and consumed historical input; every nonempty value is rejected",
        "consumed authorization description changed",
    )

    jobs = workflow["jobs"]
    require(
        set(jobs)
        == {
            "reject-invalid-manual-mode",
            "recover-production-webui-evidence",
            "deploy-docs-site",
            "deploy-webui",
            "deploy-webui-storybook",
            "deploy-website",
            "record-production-webui-deployment-evidence",
            "comment-deployments",
        },
        "unexpected job added to deployment workflow",
    )
    reject_job = jobs["reject-invalid-manual-mode"]
    reject_if = reject_job["if"]
    require(reject_if == REJECT_IF, "invalid manual mode guard changed")
    require(
        all(token not in reject_if for token in CONSUMED_AUTHORIZATIONS),
        "reject guard must not recognize a consumed authorization",
    )
    require(reject_job["runs-on"] == "ubuntu-latest", "reject job runner")
    require(reject_job["timeout-minutes"] == "1", "reject job timeout")
    require(reject_job["permissions"] == {"contents": "read"}, "reject permissions")
    require(len(reject_job["steps"]) == 1, "reject job must have one local step")
    require(
        reject_job["steps"][0]["name"] == "Reject closed recovery inputs",
        "reject step must identify the closed recovery surface",
    )
    require(
        reject_job["steps"][0]["run"].rstrip().endswith("exit 1"),
        "invalid manual mode must produce a failing job",
    )
    require(
        "historical production evidence recovery is closed and consumed"
        in reject_job["steps"][0]["run"]
        and "ordinary dispatch requires recovery disabled and an empty recovery authorization"
        in reject_job["steps"][0]["run"],
        "rejection must explain the consumed recovery and ordinary input contract",
    )

    recovery = jobs["recover-production-webui-evidence"]
    require(recovery["if"] == RECOVERY_IF, "recovery mode guard changed")
    require(
        all(token not in recovery["if"] for token in CONSUMED_AUTHORIZATIONS),
        "unreachable recovery guard must not recognize any authorization",
    )
    require(recovery["runs-on"] == "ubuntu-latest", "recovery must use GitHub runner")
    require(recovery["timeout-minutes"] == "5", "recovery timeout must stay short")
    require(recovery["permissions"] == {"contents": "read"}, "recovery permissions")
    require(
        recovery["outputs"]
        == {
            "deployment-id": "${{ steps.validate.outputs.deployment-id }}",
            "evidence-sha256": "${{ steps.validate.outputs.evidence-sha256 }}",
        },
        "only validated evidence may become a job output",
    )
    require(
        len(recovery["steps"]) == 3,
        "recovery has exactly capture, validation, and upload steps",
    )
    for historical_fact in (
        "# run_id=33132329757; run_attempt=1; recovery_job_id=98724470330",
        "# head_sha=9a00a05d06725681c61301076e21bed4a4e80f2e",
        "# bounded_gets=1; envelope_validation=success",
        "# capture=failure; jq_compile_errors=11",
        "# capture_failure_fact=JQ-OBJECT-VALUE-COMPARISON-PARSER-EXIT-3",
        "# validator=skipped; upload=skipped; artifact_produced=false",
        "# other_jobs_skipped=7",
        "# enter the job and no further recovery ordinal is authorized.",
    ):
        require(
            historical_fact in workflow_text,
            f"ordinal-4 historical outcome missing: {historical_fact}",
        )

    capture, target_validation, recovered_upload = recovery["steps"]
    require("uses" not in capture, "capture cannot invoke another action")
    require(capture["id"] == "capture", "capture output identity")
    require(
        capture["env"]
        == {
            "CLOUDFLARE_ACCOUNT_ID": "${{ secrets.CLOUDFLARE_ACCOUNT_ID }}",
            "CLOUDFLARE_API_TOKEN": "${{ secrets.CLOUDFLARE_API_TOKEN }}",
            "RECOVERY_AUTHORIZATION": "${{ inputs.recovery_authorization }}",
        },
        "capture may receive only existing Cloudflare credentials and authorization",
    )
    capture_run = capture["run"]
    require(
        workflow_text.count(ORDINAL_4_AUTHORIZATION) == 1
        and ORDINAL_4_AUTHORIZATION in capture_run,
        "consumed ordinal-4 token may remain only in the dead historical shell",
    )
    require_parenthesized_jq_object_comparisons(
        capture_run, "historical recovery capture"
    )
    require("actions/checkout" not in workflow_text, "recovery may not add checkout")
    require(
        "self-hosted" not in capture_run
        and "self-hosted" not in str(recovery["runs-on"]),
        "recovery may not use a self-hosted runner",
    )
    require(
        capture_run.count("curl ") == 1
        and capture_run.count("--request GET") == 1
        and capture_run.count("https://api.cloudflare.com/") == 1,
        "capture must make exactly one explicit Pages GET",
    )
    require(
        "pages/projects/agent-harbor-webui/"
        'deployments?env=production&page=1&per_page=10"' in capture_run,
        "fixed bounded production query changed",
    )
    require(
        "https://developers.cloudflare.com/api/resources/pages/subresources/"
        "projects/subresources/deployments/methods/list/" in capture_run,
        "Pages list API citation missing",
    )
    require(
        "Authorization: Bearer %s" in capture_run
        and '--header "@${auth_header}"' in capture_run,
        "request must use the protected header file",
    )
    require("${{ secrets." not in capture_run, "secret interpolated into shell")
    require("set -x" not in capture_run, "credentials must not be traced")
    require(
        not re.search(r"\b(sleep|retry)\b", capture_run, re.IGNORECASE),
        "capture cannot retry or sleep",
    )
    require(
        capture_run.count("try ") == 1
        and not re.search(r"\btry\s*\(?\s*(?:select|\[|\{)", capture_run),
        "only timestamp conversion may catch an expected conversion error",
    )
    require(
        not re.search(
            r"^\s*(?:aws|gh|git|nix|npm|npx|tofu|terraform|wget|wrangler)\b",
            capture_run,
            re.MULTILINE,
        ),
        "recovery may not invoke another network, cloud, or deploy command",
    )
    require(
        "continue-on-error" not in workflow_text and "|| true" not in capture_run,
        "capture or validation failures cannot be ignored",
    )
    require("trap cleanup EXIT" in capture_run, "raw cleanup must be unconditional")
    require(
        'rm -f -- "$raw_response" "$auth_header" "$staged_diagnostic"' in capture_run,
        "raw response, auth header, and partial diagnostic must be removed",
    )
    require(
        '[[ "$CLOUDFLARE_ACCOUNT_ID" =~ ^[0-9a-f]{32}$ ]]' in capture_run,
        "account ID shape must be fixed before the request",
    )
    require(
        "[[ \"$CLOUDFLARE_API_TOKEN\" != *$'\\r'* ]]" in capture_run
        and "[[ \"$CLOUDFLARE_API_TOKEN\" != *$'\\n'* ]]" in capture_run,
        "token must not inject a second header",
    )
    require(
        "--connect-timeout 15" in capture_run
        and "--max-time 60" in capture_run
        and "--location" not in capture_run
        and "--retry" not in capture_run,
        "GET must be bounded, nonredirecting, and nonretrying",
    )
    require_order(
        capture_run,
        [
            "trap cleanup EXIT",
            f'test "$RECOVERY_AUTHORIZATION" = "{AUTHORIZATION}"',
            'test "$GITHUB_REPOSITORY" = "agent-harbor/agent-harbor"',
            'test "$GITHUB_WORKFLOW" = "Deploy sites"',
            'test "$GITHUB_EVENT_NAME" = "workflow_dispatch"',
            'test "$GITHUB_REF" = "refs/heads/main"',
            'test "$GITHUB_REF_NAME" = "main"',
            '[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]',
            '[[ "$GITHUB_RUN_ID" =~ ^[1-9][0-9]*$ ]]',
            '[[ "$GITHUB_RUN_ATTEMPT" =~ ^[1-9][0-9]*$ ]]',
            '[[ "$CLOUDFLARE_ACCOUNT_ID" =~ ^[0-9a-f]{32}$ ]]',
            'test -n "$CLOUDFLARE_API_TOKEN"',
            "[[ \"$CLOUDFLARE_API_TOKEN\" != *$'\\r'* ]]",
            "[[ \"$CLOUDFLARE_API_TOKEN\" != *$'\\n'* ]]",
            "printf 'Authorization: Bearer %s\\n'",
            "mkdir -m 700",
            "curl --proto '=https'",
            "--request GET",
            ".success == true",
            "def timestamp_epoch:",
            "def sanitized_candidate:",
            "select(",
            '.url == "https://3431b4d9.agent-harbor-webui.pages.dev" or',
            '.deployment_trigger.metadata.commit_hash == "f0e8adc90262ffea87f5b1e27321dede2f42d5c6"',
            "sanitized_candidate",
            'schema: "agent-harbor-production-webui-pages-recovery-diagnostic-v1"',
            'disposition: "diagnostic-not-accepted-evidence"',
            "original_deployment:",
            "prior_failed_recoveries:",
            "recovery_invocation:",
            "ordinal: 4",
            'candidate_filter: "exact-deployment-url-or-exact-commit-hash"',
            "candidates_on_page:",
            "exact_target_matches_on_page:",
            "candidates: $candidates",
            '>"$staged_diagnostic"',
            'mv -- "$staged_diagnostic" "$diagnostic_json"',
            "printf 'diagnostic-json=%s\\n'",
        ],
        "capture admission/request/diagnostic ordering",
    )
    for required in (
        "def string_or_null:",
        "id: (.id | string_or_null)",
        "project_name: (.project_name | string_or_null)",
        "started_on: (.latest_stage.started_on | string_or_null)",
        '(.errors | type == "array" and length == 0)',
        '(.messages | type == "array")',
        '(.result | type == "array")',
        '(.result_info | type == "object")',
        ".result_info.page == 1",
        ".result_info.per_page == 10",
        '(.result_info.count | type == "number")',
        "(.result_info.count | floor) == .result_info.count",
        ".result_info.count >= 0",
        ".result_info.count <= 10",
        ".result_info.count == (.result | length)",
        '(.result_info | has("total_count")) == false',
        '(.result_info.total_count | type == "number")',
        ".result_info.total_count >= .result_info.count",
        '(.result_info | has("total_pages")) == false',
        '(.result_info.total_pages | type == "number")',
        ".result_info.total_pages >= 1",
        "uuid_shape_valid:",
        "project_exact:",
        "environment_exact:",
        "branch_exact:",
        "commit_exact:",
        "url_exact:",
        "created_timestamp_valid:",
        "created_in_original_run_window:",
        "modified_timestamp_valid:",
        "modified_in_original_run_window:",
        "stage_name_exact:",
        "stage_status_exact:",
        "stage_started_timestamp_valid:",
        "stage_started_in_original_run_window:",
        "stage_ended_timestamp_valid:",
        "stage_ended_in_original_run_window:",
        "exact_target:",
        'ref: "codex/mv03-compat-durable-drafts"',
        'head_sha: "f0e8adc90262ffea87f5b1e27321dede2f42d5c6"',
        "run_id: 33068640725",
        "deploy_job_id: 98504936089",
        'completion_url: "https://3431b4d9.agent-harbor-webui.pages.dev"',
        'run_started_at: "2026-08-27T11:43:32Z"',
        'run_completed_at: "2026-08-27T11:45:37Z"',
        "run_id: 33122806575",
        "recovery_job_id: 98693646498",
        'failure_fact: "HTTP-400"',
        "run_id: 33126663362",
        "recovery_job_id: 98706342915",
        'failure_fact: "JQ-NULL-TIMESTAMP"',
        "run_id: 33129098810",
        "recovery_job_id: 98714171768",
        'head_sha: "bf5c522c845983862ea5829f9496dd69b6a57ffc"',
        'failure_fact: "POST-MATCH-TRANSFORM-VALIDATION-EXIT-1"',
        'nullable_safe_match_transform: "success"',
        'nullable_safe_match_transform: "success",\n        artifact_produced: false',
        "artifact_produced: false",
        'wrangler_completed_at: "2026-08-27T11:45:30.7436913Z"',
    ):
        require(required in capture_run, f"capture contract missing: {required}")
    for comparison_entry in (
        'project_exact: (.project_name == "agent-harbor-webui")',
        'environment_exact: (.environment == "production")',
        'branch_exact: (.deployment_trigger.metadata.branch == "main")',
        "commit_exact: (.deployment_trigger.metadata.commit_hash == "
        '"f0e8adc90262ffea87f5b1e27321dede2f42d5c6")',
        'url_exact: (.url == "https://3431b4d9.agent-harbor-webui.pages.dev")',
        'created_timestamp_valid: (($created_epoch | type) == "number")',
        'modified_timestamp_valid: (($modified_epoch | type) == "number")',
        'stage_name_exact: (.latest_stage.name == "deploy")',
        'stage_status_exact: (.latest_stage.status == "success")',
        'stage_started_timestamp_valid: (($stage_started_epoch | type) == "number")',
        'stage_ended_timestamp_valid: (($stage_ended_epoch | type) == "number")',
    ):
        require(
            comparison_entry in capture_run,
            f"jq 1.6 comparison entry changed: {comparison_entry}",
        )
    require(
        capture_run.count(EXACT_TARGET_BLOCK) == 1,
        "exact target UUID/tuple/stage/timestamp policy changed",
    )

    forbidden_artifact_fields = (
        "aliases:",
        "environment_variables:",
        "repository_url:",
        "account_id:",
        "headers:",
        "token:",
        "raw_response:",
    )
    require(
        all(field not in capture_run for field in forbidden_artifact_fields),
        "diagnostic may not copy sensitive or arbitrary Cloudflare fields",
    )

    require("uses" not in target_validation, "validator must be a local shell")
    require(target_validation["id"] == "validate", "validator output identity")
    require("env" not in target_validation, "validator must not receive credentials")
    validation_run = target_validation["run"]
    require_parenthesized_jq_object_comparisons(
        validation_run, "historical recovery validator"
    )
    require("curl " not in validation_run, "validator cannot make a request")
    require("|| true" not in validation_run, "validator failure cannot be ignored")
    require(
        "continue-on-error" not in target_validation,
        "target validation must remain blocking",
    )
    require_order(
        validation_run,
        [
            "def exact_keys($expected):",
            "def timestamp_epoch:",
            "def in_original_run_window:",
            "def exact_target:",
            '(.id | type) == "string"',
            '.project_name == "agent-harbor-webui"',
            '.environment == "production"',
            '.branch == "main"',
            '.commit_hash == "f0e8adc90262ffea87f5b1e27321dede2f42d5c6"',
            '.url == "https://3431b4d9.agent-harbor-webui.pages.dev"',
            "(.created_on | timestamp_epoch | in_original_run_window)",
            "(.modified_on | timestamp_epoch | in_original_run_window)",
            '.latest_stage.name == "deploy"',
            '.latest_stage.status == "success"',
            "(.latest_stage.started_on | timestamp_epoch | in_original_run_window)",
            "(.latest_stage.ended_on | timestamp_epoch | in_original_run_window)",
            ".predicates.candidate_exact_url_or_commit == true",
            ".predicates.uuid_shape_valid == true",
            ".predicates.exact_target == true",
            "select(exact_target)",
            'schema == "agent-harbor-production-webui-pages-recovery-diagnostic-v1"',
            "(. | exact_keys($top_keys))",
            "(.original_deployment | exact_keys($original_keys))",
            ".original_deployment == {",
            "(.prior_failed_recoveries[0] | exact_keys($ordinal_1_keys))",
            ".prior_failed_recoveries == [",
            "(.recovery_invocation | exact_keys($invocation_keys))",
            ".recovery_invocation == {",
            "head_sha: env.GITHUB_SHA",
            "run_id: (env.GITHUB_RUN_ID | tonumber)",
            "run_attempt: (env.GITHUB_RUN_ATTEMPT | tonumber)",
            "(.cloudflare | exact_keys($cloudflare_keys))",
            '.cloudflare.query == {env: "production", page: 1, per_page: 10}',
            '(.cloudflare.result_info | type == "object")',
            "(.cloudflare.candidates | length) == .cloudflare.candidates_on_page",
            ".cloudflare.candidates_on_page <= 10",
            "($validated | length) == 1",
            ".cloudflare.exact_target_matches_on_page == 1",
            'accepted_staged="$(mktemp -d',
            "trap cleanup_accepted EXIT",
            'schema: "agent-harbor-production-webui-pages-deployment-evidence-v1"',
            '>"$staged_evidence"',
            'sha256sum "$staged_evidence"',
            '>"$staged_sha256"',
            'mv -- "$accepted_staged" "$accepted_dir"',
            "trap - EXIT",
            'evidence_json="${accepted_dir}/agent-harbor-production-webui-pages-evidence.json"',
            "printf 'deployment-id=%s\\n'",
            "printf 'evidence-sha256=%s\\n'",
        ],
        "fail-closed target validation before accepted evidence",
    )
    require(
        validation_run.count("try ") == 1
        and not re.search(r"\btry\s*\(?\s*(?:select|\[|\{)", validation_run),
        "validator may catch only timestamp conversion errors",
    )
    for predicate in (
        "project_exact",
        "environment_exact",
        "branch_exact",
        "commit_exact",
        "url_exact",
        "created_timestamp_valid",
        "created_in_original_run_window",
        "modified_timestamp_valid",
        "modified_in_original_run_window",
        "stage_name_exact",
        "stage_status_exact",
        "stage_started_timestamp_valid",
        "stage_started_in_original_run_window",
        "stage_ended_timestamp_valid",
        "stage_ended_in_original_run_window",
    ):
        require(
            f".predicates.{predicate} == true" in validation_run,
            f"validator stopped independently proving {predicate}",
        )
    for admission_check in (
        "(.prior_failed_recoveries[1] | exact_keys($ordinal_2_keys))",
        "(.prior_failed_recoveries[2] | exact_keys($ordinal_3_keys))",
        'failure_fact: "POST-MATCH-TRANSFORM-VALIDATION-EXIT-1"',
        "(.cloudflare.result_info | keys)",
        "(. | exact_keys($candidate_keys))",
        "(.latest_stage | exact_keys($stage_keys))",
        "(.predicates | exact_keys($predicate_keys))",
        'all(.predicates[]; type == "boolean")',
        ".cloudflare.candidates_on_page <= .cloudflare.result_info.count",
    ):
        require(
            admission_check in validation_run,
            f"validator admission contract missing: {admission_check}",
        )

    require(recovered_upload["uses"] == UPLOAD_ARTIFACT, "upload must be pinned")
    require(
        recovered_upload["if"]
        == "${{ always() && steps.capture.outcome == 'success' }}",
        "diagnostic upload must run after successful capture even if validation fails",
    )
    require(
        recovered_upload["with"]
        == {
            "name": (
                "production-webui-pages-diagnostic-deploy-run-33068640725-"
                "attempt-1-recovery-o4"
            ),
            "path": (
                "${{ runner.temp }}/agent-harbor-production-webui-pages-recovery-o4/"
            ),
            "if-no-files-found": "error",
            "retention-days": "90",
        },
        "upload must contain only the isolated diagnostic/evidence directory",
    )

    require(jobs["deploy-webui"]["if"] == DEPLOY_GUARD, "WebUI evidence skip guard")
    for job_name in ("deploy-docs-site", "deploy-webui-storybook", "deploy-website"):
        require(
            jobs[job_name]["if"] == NON_PRODUCTION_DEPLOY_GUARD,
            f"{job_name} evidence skip guard",
        )

    common_secrets = {
        # Pull-only Attic credential for setup-nix on ephemeral runners; the
        # push token never reaches the deploy workflows.
        "ATTIC_PULL_TOKEN": "${{ secrets.ATTIC_PULL_TOKEN }}",
        # Passed only on the events that deploy; pull requests build only.
        "CLOUDFLARE_API_TOKEN": (
            "${{ github.event_name != 'pull_request' && "
            "secrets.CLOUDFLARE_API_TOKEN || '' }}"
        ),
        "CLOUDFLARE_ACCOUNT_ID": (
            "${{ github.event_name != 'pull_request' && "
            "secrets.CLOUDFLARE_ACCOUNT_ID || '' }}"
        ),
        "NEXT_PUBLIC_WORKER_URL": "${{ secrets.NEXT_PUBLIC_WORKER_URL }}",
        "NEXT_PUBLIC_API_KEY": "${{ secrets.NEXT_PUBLIC_API_KEY }}",
        # Only the CI Token Provider App pair that mints the read-only
        # private-submodule token in the reusable workflow's first step.
        "CI_TOKEN_PROVIDER_APP_ID": "${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}",
        "CI_TOKEN_PROVIDER_PRIVATE_KEY": "${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}",
    }
    expected_deploy_inputs = {
        "deploy-docs-site": {
            "label": "Docs site",
            "cf_project": "agent-harbor-docs",
            "build_command": "yarn workspace @agent-harbor/docs.agent-harbor.com build",
            "dist_path": "apps/docs.agent-harbor.com/out",
        },
        "deploy-webui": {
            "label": "WebUI",
            "cf_project": "agent-harbor-webui",
            "build_command": (
                "${{ inputs.production_webui && 'just webui-build-csr' || "
                "'just webui-build' }}"
            ),
            "dist_path": (
                "${{ inputs.production_webui && 'webui/app/dist/client' || "
                "'webui/app/dist' }}"
            ),
            "deployment_branch": "${{ inputs.production_webui && 'main' || '' }}",
        },
        "deploy-webui-storybook": {
            "label": "WebUI Storybook",
            "cf_project": "agent-harbor-webui-storybook",
            "build_command": "just webui-storybook-build",
            "dist_path": "webui/app/storybook-static",
        },
        "deploy-website": {
            "label": "Website",
            "cf_project": "agent-harbor",
            "build_command": "just website-build",
            "dist_path": "apps/agent-harbor.com/out",
        },
    }
    for job_name, expected_inputs in expected_deploy_inputs.items():
        deploy_job = jobs[job_name]
        require(
            deploy_job["uses"] == "./.github/workflows/reusable-deploy-site.yml",
            f"{job_name} reusable workflow changed",
        )
        require(
            deploy_job["with"] == expected_inputs,
            f"{job_name} deployment inputs changed",
        )
        require(
            deploy_job["permissions"] == {"contents": "read"}, f"{job_name} permissions"
        )
        expected_secrets = dict(common_secrets)
        if job_name == "deploy-website":
            expected_secrets["NEXT_PUBLIC_GA_ID"] = "${{ secrets.NEXT_PUBLIC_GA_ID }}"
        require(
            deploy_job["secrets"] == expected_secrets, f"{job_name} secrets changed"
        )

    # The PR comment job carries no deployment credential, so it follows the
    # org runner-mode switch (inline form, fail-safe to self-hosted); the
    # evidence jobs above stay GitHub-hosted.
    comment = jobs["comment-deployments"]
    require(
        comment["runs-on"]
        == "${{ vars.CI_RUNNER_MODE == 'github-hosted' && 'ubuntu-latest' "
        "|| fromJSON('[\"self-hosted\",\"linux\",\"x64\"]') }}",
        "PR comment runner changed (must fail safe to self-hosted)",
    )
    require(
        comment["if"] == "github.event.pull_request.number && always()",
        "PR comment event behavior changed",
    )
    require(
        comment["needs"]
        == [
            "deploy-docs-site",
            "deploy-webui",
            "deploy-webui-storybook",
            "deploy-website",
        ],
        "PR comment dependencies changed",
    )
    require(
        comment["permissions"] == {"pull-requests": "write"}, "PR comment permissions"
    )

    reusable_outputs = reusable["on"]["workflow_call"]["outputs"]
    reusable_job_outputs = reusable["jobs"]["deploy-site"]["outputs"]
    require(
        reusable["on"]["workflow_call"]["secrets"]
        == {
            "ATTIC_PULL_TOKEN": {"required": "false"},
            "CLOUDFLARE_API_TOKEN": {"required": "false"},
            "CLOUDFLARE_ACCOUNT_ID": {"required": "false"},
            "NEXT_PUBLIC_WORKER_URL": {"required": "true"},
            "NEXT_PUBLIC_API_KEY": {"required": "true"},
            "NEXT_PUBLIC_GA_ID": {"required": "false"},
            "CI_TOKEN_PROVIDER_APP_ID": {"required": "true"},
            "CI_TOKEN_PROVIDER_PRIVATE_KEY": {"required": "true"},
        },
        "reusable deploy credential surface changed",
    )
    for output in (
        "deployment-url",
        "pages-deployment-id",
        "pages-deployment-alias-url",
        "pages-environment",
    ):
        require(output in reusable_outputs, f"workflow output {output}")
        require(
            reusable_outputs[output]["value"]
            == f"${{{{ jobs.deploy-site.outputs.{output} }}}}",
            f"workflow output wiring {output}",
        )
        require(
            reusable_job_outputs[output]
            == f"${{{{ steps.deploy-site.outputs.{output} }}}}",
            f"job output wiring {output}",
        )
    reusable_steps = reusable["jobs"]["deploy-site"]["steps"]
    require(
        len(reusable_steps) == 7, "reusable deploy workflow gained an unexpected step"
    )
    require(
        reusable["jobs"]["deploy-site"]["runs-on"]
        == ["self-hosted", "linux", "x64"],
        "deployment runner labels changed",
    )
    # yarn.lock lists the private `platform` workspace, so the build needs the
    # recursive checkout. The token that makes it possible must stay exactly
    # this narrow: minted by the CI Token Provider App for the three
    # repositories the checkout reads, read-only, and never persisted into
    # the working tree where the PR-controlled build steps could read it.
    require(
        reusable_steps[0] == SUBMODULE_TOKEN_STEP,
        "private submodule token scope or credential surface changed",
    )
    require(
        reusable_steps[1] == SUBMODULE_CHECKOUT_STEP,
        "deployment checkout behavior or credential surface changed",
    )
    require(
        all(
            "submodule-token" not in json.dumps(step)
            for step in reusable_steps[2:]
        ),
        "the private submodule token may reach only the checkout step",
    )
    require(
        reusable_steps[2]
        == {
            "name": "Setup Nix",
            "uses": "metacraft-labs/devops-modules/.github/setup-nix@dev",
            "with": {
                "attic-token": "${{ secrets.ATTIC_PULL_TOKEN }}",
                "trusted-public-keys": "${{ vars.ATTIC_TRUSTED_PUBLIC_KEY }}",
                "substituters": "${{ vars.ATTIC_SUBSTITUTER }}",
                "devshell": "default",
            },
        },
        "current-main Attic setup contract changed",
    )
    deploy_index, deploy_step = next(
        (index, step)
        for index, step in enumerate(reusable_steps)
        if step.get("id") == "deploy-site"
    )
    # The host-loader restore must immediately precede the Wrangler action and
    # do nothing else: it only stops the devshell's LD_LIBRARY_PATH from
    # reaching the runner's host Node.
    require(
        deploy_index >= 1
        and reusable_steps[deploy_index - 1]
        == {
            "name": "Restore host loader environment for Actions runtime",
            "if": "${{ always() && runner.os == 'Linux' }}",
            "run": "echo 'LD_LIBRARY_PATH=' >> \"$GITHUB_ENV\"",
        },
        "host loader restore must immediately precede the Wrangler action",
    )
    require(deploy_step["uses"] == WRANGLER_ACTION, "Wrangler action must be immutable")
    require(
        deploy_step.get("if") == "github.event_name != 'pull_request'",
        "pull requests must build the site without deploying it",
    )
    require(
        deploy_step["with"]
        == {
            "apiToken": "${{ secrets.CLOUDFLARE_API_TOKEN }}",
            "accountId": "${{ secrets.CLOUDFLARE_ACCOUNT_ID }}",
            "command": (
                "pages deploy ${{ inputs.dist_path }} "
                "--project-name=${{ inputs.cf_project }} "
                "--branch=${{ inputs.deployment_branch || github.head_ref || github.ref_name }} "
                "--commit-hash=${{ github.sha }}"
            ),
        },
        "Wrangler command or credentials changed",
    )

    future = jobs["record-production-webui-deployment-evidence"]
    require(future["runs-on"] == "ubuntu-latest", "future evidence uses GitHub runner")
    require(future["timeout-minutes"] == "2", "future evidence timeout")
    require(
        future["permissions"] == {"contents": "read"}, "future evidence permissions"
    )
    require(
        future["needs"] == ["deploy-webui"], "future evidence only needs WebUI deploy"
    )
    future_if = future["if"]
    require(future_if == FUTURE_IF, "future evidence guard changed")
    require(len(future["steps"]) == 2, "future evidence has create and upload only")
    future_capture = future["steps"][0]
    require("uses" not in future_capture, "future capture must be local shell")
    require(
        future_capture["env"]
        == {
            "DEPLOYMENT_ID": "${{ needs.deploy-webui.outputs.pages-deployment-id }}",
            "DEPLOYMENT_URL": "${{ needs.deploy-webui.outputs.deployment-url }}",
            "DEPLOYMENT_ALIAS_URL": (
                "${{ needs.deploy-webui.outputs.pages-deployment-alias-url }}"
            ),
            "PAGES_ENVIRONMENT": "${{ needs.deploy-webui.outputs.pages-environment }}",
        },
        "future capture must consume only the deploy job outputs",
    )
    future_run = future_capture["run"]
    require(
        "curl " not in future_run and "wrangler" not in future_run,
        "future evidence must consume outputs without a second request or deploy",
    )
    future_validations = (
        '[[ "$DEPLOYMENT_ID" =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]]',
        '[[ "$DEPLOYMENT_URL" =~ ^https://[0-9a-f]{8}\\.agent-harbor-webui\\.pages\\.dev$ ]]',
        'test "$DEPLOYMENT_ALIAS_URL" = "https://main.agent-harbor-webui.pages.dev"',
        'test "$PAGES_ENVIRONMENT" = production',
        'test "$GITHUB_REPOSITORY" = "agent-harbor/agent-harbor"',
        'test "$GITHUB_WORKFLOW" = "Deploy sites"',
        'test "$GITHUB_EVENT_NAME" = "workflow_dispatch"',
        '[[ "$GITHUB_REF_NAME" =~ ^[A-Za-z0-9._/-]+$ ]]',
        '[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]',
        '[[ "$GITHUB_RUN_ID" =~ ^[1-9][0-9]*$ ]]',
        '[[ "$GITHUB_RUN_ATTEMPT" =~ ^[1-9][0-9]*$ ]]',
    )
    for validation in future_validations:
        require(validation in future_run, f"future validation missing: {validation}")
    require_order(
        future_run,
        [*future_validations, "jq -S -c -n", 'sha256sum "$evidence_json"'],
        "future output validation/canonicalization",
    )
    require(
        'repository: "agent-harbor/agent-harbor"' in future_run, "canonical repository"
    )
    require(
        'workflow: ".github/workflows/deploy-sites.yml"' in future_run,
        "canonical workflow path",
    )
    require(
        "commit_hash: env.GITHUB_SHA" in future_run, "future commit must match run SHA"
    )
    require('sha256sum "$evidence_json"' in future_run, "future canonical digest")
    future_upload = future["steps"][1]
    require(
        future_upload["uses"] == UPLOAD_ARTIFACT,
        "future evidence upload must be pinned",
    )
    require(
        future_upload["with"]
        == {
            "name": "production-webui-pages-evidence-${{ github.run_id }}-attempt-${{ github.run_attempt }}",
            "path": (
                "${{ steps.production-evidence.outputs.evidence-json }}\n"
                "${{ steps.production-evidence.outputs.evidence-sha256-file }}\n"
            ),
            "if-no-files-found": "error",
            "retention-days": "90",
        },
        "future upload may contain canonical JSON and digest only",
    )

    validate_mode_truth_table()


def deployment_record(**overrides: Any) -> dict[str, Any]:
    record: dict[str, Any] = {
        "id": DEPLOYMENT_ID,
        "project_name": "agent-harbor-webui",
        "environment": "production",
        "url": DEPLOYMENT_URL,
        "created_on": "2026-08-27T11:45:09.123456Z",
        "modified_on": "2026-08-27T11:45:31Z",
        "deployment_trigger": {"metadata": {"branch": "main", "commit_hash": HEAD_SHA}},
        "latest_stage": {
            "name": "deploy",
            "status": "success",
            "started_on": "2026-08-27T11:45:10Z",
            "ended_on": "2026-08-27T11:45:30.500Z",
        },
        "aliases": ["RAW_API_BODY_MUST_NEVER_LEAK"],
        "environment_variables": {"RECOVERY_SECRET": "RAW_API_BODY_MUST_NEVER_LEAK"},
        "repository_url": "https://secret.invalid/repository",
        "raw_only_marker": "RAW_API_BODY_MUST_NEVER_LEAK",
    }
    record.update(overrides)
    return record


def api_response(
    records: list[Any] | None = None,
    *,
    result_info: Any | None = None,
) -> dict[str, Any]:
    response_records = records if records is not None else [deployment_record()]
    return {
        "success": True,
        "errors": [],
        "messages": ["RAW_API_BODY_MUST_NEVER_LEAK"],
        "result": response_records,
        "result_info": (
            result_info
            if result_info is not None
            else {
                "page": 1,
                "per_page": 10,
                "count": len(response_records),
                "total_count": len(response_records),
                "total_pages": 1,
            }
        ),
        "raw_top_level_marker": "RAW_API_BODY_MUST_NEVER_LEAK",
    }


def canonical_json(value: dict[str, Any]) -> bytes:
    return (json.dumps(value, sort_keys=True, separators=(",", ":")) + "\n").encode()


def write_executable(path: Path, source: str) -> None:
    path.write_text(source)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


def fake_command_directory(root: Path) -> Path:
    fake_bin = root / "fake-bin"
    fake_bin.mkdir()
    fake_curl = fake_bin / "curl"
    write_executable(
        fake_curl,
        f"""#!{sys.executable}
import json
import os
import shutil
import stat
import sys
from pathlib import Path

args = sys.argv[1:]
expected = [
    "--proto", "=https", "--tlsv1.2", "--silent", "--show-error", "--fail",
    "--connect-timeout", "15", "--max-time", "60", "--request", "GET",
]
if args[:len(expected)] != expected or len(args) != len(expected) + 5:
    print("fake curl rejected unexpected argument shape", file=sys.stderr)
    raise SystemExit(96)
if args[len(expected)] != "--header" or not args[len(expected) + 1].startswith("@"):
    print("fake curl rejected unsafe authentication", file=sys.stderr)
    raise SystemExit(97)
if args[len(expected) + 2] != "--output" or args[-1] != os.environ["EXPECTED_API_URL"]:
    print("fake curl rejected request target or output", file=sys.stderr)
    raise SystemExit(98)
header_path = Path(args[len(expected) + 1][1:])
expected_header = f"Authorization: Bearer {{os.environ['CLOUDFLARE_API_TOKEN']}}\\n"
if header_path.read_text() != expected_header:
    print("fake curl rejected authorization content", file=sys.stderr)
    raise SystemExit(99)
if stat.S_IMODE(header_path.stat().st_mode) & 0o077:
    print("fake curl rejected readable authorization file", file=sys.stderr)
    raise SystemExit(100)
with Path(os.environ["FAKE_CURL_LOG"]).open("a") as handle:
    handle.write(json.dumps({{"method": "GET", "url": args[-1]}}) + "\\n")
if os.environ.get("FAKE_CURL_EXIT", "0") != "0":
    raise SystemExit(int(os.environ["FAKE_CURL_EXIT"]))
shutil.copyfile(os.environ["FAKE_API_RESPONSE"], args[len(expected) + 3])
""",
    )
    for name in (
        "aws",
        "gh",
        "git",
        "nix",
        "npm",
        "npx",
        "terraform",
        "tofu",
        "wget",
        "wrangler",
        "sleep",
    ):
        write_executable(
            fake_bin / name,
            "#!/usr/bin/env bash\n"
            'printf \'%s\\n\' "$0" >>"$FORBIDDEN_COMMAND_LOG"\n'
            "exit 101\n",
        )
    return fake_bin


def read_optional(path: Path) -> bytes:
    return path.read_bytes() if path.exists() else b""


def safe_process_diagnostics(result: subprocess.CompletedProcess[str]) -> str:
    diagnostic = (
        f"rc={result.returncode}; stdout={result.stdout!r}; stderr={result.stderr!r}"
    )
    for sensitive in (
        API_TOKEN,
        ACCOUNT_ID,
        "RAW_API_BODY_MUST_NEVER_LEAK",
        "Authorization: Bearer",
    ):
        diagnostic = diagnostic.replace(sensitive, "[REDACTED]")
    return diagnostic


def parse_timestamp(value: Any) -> datetime | None:
    if not isinstance(value, str) or not re.fullmatch(
        r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?Z",
        value,
    ):
        return None
    try:
        return datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None


def in_original_run_window(value: Any) -> bool:
    parsed = parse_timestamp(value)
    return parsed is not None and datetime(
        2026, 8, 27, 11, 43, 32, tzinfo=UTC
    ) <= parsed <= datetime(2026, 8, 27, 11, 45, 37, tzinfo=UTC)


def nested(record: dict[str, Any], *path: str) -> Any:
    value: Any = record
    for component in path:
        if not isinstance(value, dict):
            return None
        value = value.get(component)
    return value


def string_or_none(value: Any) -> str | None:
    """Mirror the artifact projection without retaining nested API values."""

    return value if isinstance(value, str) else None


def is_candidate(record: dict[str, Any]) -> bool:
    return (
        record.get("url") == DEPLOYMENT_URL
        or nested(record, "deployment_trigger", "metadata", "commit_hash") == HEAD_SHA
    )


def expected_candidate(record: dict[str, Any]) -> dict[str, Any]:
    branch = nested(record, "deployment_trigger", "metadata", "branch")
    commit_hash = nested(record, "deployment_trigger", "metadata", "commit_hash")
    stage_name = nested(record, "latest_stage", "name")
    stage_status = nested(record, "latest_stage", "status")
    stage_started = nested(record, "latest_stage", "started_on")
    stage_ended = nested(record, "latest_stage", "ended_on")
    uuid_valid = bool(
        isinstance(record.get("id"), str)
        and re.fullmatch(
            r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
            record["id"],
        )
    )
    predicates = {
        "candidate_exact_url_or_commit": is_candidate(record),
        "uuid_shape_valid": uuid_valid,
        "project_exact": record.get("project_name") == "agent-harbor-webui",
        "environment_exact": record.get("environment") == "production",
        "branch_exact": branch == "main",
        "commit_exact": commit_hash == HEAD_SHA,
        "url_exact": record.get("url") == DEPLOYMENT_URL,
        "created_timestamp_valid": parse_timestamp(record.get("created_on"))
        is not None,
        "created_in_original_run_window": in_original_run_window(
            record.get("created_on")
        ),
        "modified_timestamp_valid": parse_timestamp(record.get("modified_on"))
        is not None,
        "modified_in_original_run_window": in_original_run_window(
            record.get("modified_on")
        ),
        "stage_name_exact": stage_name == "deploy",
        "stage_status_exact": stage_status == "success",
        "stage_started_timestamp_valid": parse_timestamp(stage_started) is not None,
        "stage_started_in_original_run_window": in_original_run_window(stage_started),
        "stage_ended_timestamp_valid": parse_timestamp(stage_ended) is not None,
        "stage_ended_in_original_run_window": in_original_run_window(stage_ended),
    }
    predicates["exact_target"] = all(
        predicates[name]
        for name in (
            "uuid_shape_valid",
            "project_exact",
            "environment_exact",
            "branch_exact",
            "commit_exact",
            "url_exact",
            "created_in_original_run_window",
            "modified_in_original_run_window",
            "stage_name_exact",
            "stage_status_exact",
            "stage_started_in_original_run_window",
            "stage_ended_in_original_run_window",
        )
    )
    return {
        "id": string_or_none(record.get("id")),
        "project_name": string_or_none(record.get("project_name")),
        "environment": string_or_none(record.get("environment")),
        "branch": string_or_none(branch),
        "commit_hash": string_or_none(commit_hash),
        "url": string_or_none(record.get("url")),
        "created_on": string_or_none(record.get("created_on")),
        "modified_on": string_or_none(record.get("modified_on")),
        "latest_stage": {
            "name": string_or_none(stage_name),
            "status": string_or_none(stage_status),
            "started_on": string_or_none(stage_started),
            "ended_on": string_or_none(stage_ended),
        },
        "predicates": predicates,
    }


DIAGNOSTIC_TOP_KEYS = {
    "schema",
    "disposition",
    "original_deployment",
    "prior_failed_recoveries",
    "recovery_invocation",
    "cloudflare",
}
CANDIDATE_KEYS = {
    "id",
    "project_name",
    "environment",
    "branch",
    "commit_hash",
    "url",
    "created_on",
    "modified_on",
    "latest_stage",
    "predicates",
}
PREDICATE_KEYS = {
    "candidate_exact_url_or_commit",
    "uuid_shape_valid",
    "project_exact",
    "environment_exact",
    "branch_exact",
    "commit_exact",
    "url_exact",
    "created_timestamp_valid",
    "created_in_original_run_window",
    "modified_timestamp_valid",
    "modified_in_original_run_window",
    "stage_name_exact",
    "stage_status_exact",
    "stage_started_timestamp_valid",
    "stage_started_in_original_run_window",
    "stage_ended_timestamp_valid",
    "stage_ended_in_original_run_window",
    "exact_target",
}


def assert_diagnostic(
    case_name: str, diagnostic_path: Path, response: dict[str, Any]
) -> dict[str, Any]:
    raw = diagnostic_path.read_bytes()
    diagnostic = json.loads(raw)
    require(raw == canonical_json(diagnostic), f"{case_name}: diagnostic not canonical")
    require(set(diagnostic) == DIAGNOSTIC_TOP_KEYS, f"{case_name}: diagnostic keys")
    require(
        diagnostic["schema"]
        == "agent-harbor-production-webui-pages-recovery-diagnostic-v1"
        and diagnostic["disposition"] == "diagnostic-not-accepted-evidence",
        f"{case_name}: diagnostic mislabeled as accepted evidence",
    )
    original = diagnostic["original_deployment"]
    require(
        set(original)
        == {
            "repository",
            "workflow",
            "event",
            "ref",
            "head_sha",
            "production_webui",
            "run_id",
            "run_attempt",
            "deploy_job_id",
            "wrangler_branch",
            "wrangler_commit_hash",
            "completion_url",
            "run_started_at",
            "wrangler_completed_at",
            "run_completed_at",
        },
        f"{case_name}: original provenance whitelist changed",
    )
    require(
        original["run_id"] == 33068640725
        and original["deploy_job_id"] == 98504936089
        and original["head_sha"] == HEAD_SHA
        and original["completion_url"] == DEPLOYMENT_URL
        and original["wrangler_completed_at"] == "2026-08-27T11:45:30.7436913Z",
        f"{case_name}: original deployment provenance changed",
    )
    failures = diagnostic["prior_failed_recoveries"]
    require(
        [
            (item["ordinal"], item["run_id"], item["recovery_job_id"])
            for item in failures
        ]
        == [
            (1, 33122806575, 98693646498),
            (2, 33126663362, 98706342915),
            (3, 33129098810, 98714171768),
        ],
        f"{case_name}: failed ordinal provenance changed",
    )
    require(
        failures[2]["head_sha"] == "bf5c522c845983862ea5829f9496dd69b6a57ffc"
        and failures[2]["failure_fact"] == "POST-MATCH-TRANSFORM-VALIDATION-EXIT-1"
        and failures[2]["nullable_safe_match_transform"] == "success"
        and all(item["artifact_produced"] is False for item in failures),
        f"{case_name}: ordinal-3 bounded failure fact changed",
    )
    expected_failed_jobs = {
        "reject_invalid_manual_mode": "skipped",
        "recover_production_webui_evidence": "failure",
        "deploy_docs_site": "skipped",
        "deploy_webui": "skipped",
        "deploy_webui_storybook": "skipped",
        "deploy_website": "skipped",
        "record_production_webui_deployment_evidence": "skipped",
        "comment_deployments": "skipped",
    }
    require(
        failures[0]["failure_fact"] == "HTTP-400"
        and failures[0]["http_status"] == 400
        and failures[1]["failure_fact"] == "JQ-NULL-TIMESTAMP"
        and failures[1]["api_response_received"] is True
        and failures[1]["result_info_validation"] == "success"
        and failures[1]["match_transform_validation"] == "failure"
        and failures[2]["api_response_received"] is True
        and failures[2]["result_info_validation"] == "success"
        and all(item["jobs"] == expected_failed_jobs for item in failures),
        f"{case_name}: failed recovery outcome evidence changed",
    )
    invocation = diagnostic["recovery_invocation"]
    require(
        invocation
        == {
            "ordinal": 4,
            "repository": "agent-harbor/agent-harbor",
            "workflow": ".github/workflows/deploy-sites.yml",
            "event": "workflow_dispatch",
            "ref": "refs/heads/main",
            "ref_name": "main",
            "head_sha": RECOVERY_SHA,
            "run_id": 33071000000,
            "run_attempt": 1,
        },
        f"{case_name}: ordinal-4 invocation provenance changed",
    )
    cloudflare = diagnostic["cloudflare"]
    require(
        set(cloudflare)
        == {
            "query",
            "result_info",
            "candidate_filter",
            "candidates_on_page",
            "exact_target_matches_on_page",
            "candidates",
        },
        f"{case_name}: Cloudflare diagnostic whitelist changed",
    )
    require(
        cloudflare["query"] == {"env": "production", "page": 1, "per_page": 10}
        and cloudflare["candidate_filter"]
        == "exact-deployment-url-or-exact-commit-hash",
        f"{case_name}: diagnostic query/filter changed",
    )
    expected_records = [
        record
        for record in response["result"]
        if isinstance(record, dict) and is_candidate(record)
    ]
    expected_candidates = [expected_candidate(record) for record in expected_records]
    require(
        cloudflare["candidates"] == expected_candidates,
        f"{case_name}: candidate transform/filter changed",
    )
    require(
        cloudflare["candidates_on_page"] == len(expected_candidates) <= 10
        and cloudflare["exact_target_matches_on_page"]
        == sum(
            candidate["predicates"]["exact_target"] for candidate in expected_candidates
        ),
        f"{case_name}: diagnostic cardinality changed",
    )
    for candidate in cloudflare["candidates"]:
        require(set(candidate) == CANDIDATE_KEYS, f"{case_name}: candidate whitelist")
        require(
            set(candidate["latest_stage"])
            == {"name", "status", "started_on", "ended_on"},
            f"{case_name}: latest-stage whitelist",
        )
        require(
            set(candidate["predicates"]) == PREDICATE_KEYS,
            f"{case_name}: predicate whitelist",
        )
        require(
            candidate["predicates"]["candidate_exact_url_or_commit"] is True,
            f"{case_name}: widened candidate reached artifact",
        )
    serialized = raw.decode()
    for forbidden in (
        API_TOKEN,
        ACCOUNT_ID,
        "RAW_API_BODY_MUST_NEVER_LEAK",
        "aliases",
        "environment_variables",
        "repository_url",
        "Authorization: Bearer",
    ):
        require(
            forbidden not in serialized, f"{case_name}: diagnostic leaked {forbidden}"
        )
    return diagnostic


def assert_final_evidence(
    case_name: str,
    evidence_path: Path,
    digest_path: Path,
    diagnostic: dict[str, Any],
    validation_output: Path,
) -> None:
    evidence_bytes = evidence_path.read_bytes()
    evidence = json.loads(evidence_bytes)
    require(
        evidence_bytes == canonical_json(evidence),
        f"{case_name}: evidence not canonical",
    )
    require(
        set(evidence)
        == {
            "schema",
            "github",
            "prior_failed_recoveries",
            "recovery_invocation",
            "cloudflare",
        },
        f"{case_name}: final evidence whitelist changed",
    )
    require(
        evidence["schema"]
        == "agent-harbor-production-webui-pages-deployment-evidence-v1"
        and evidence["github"] == diagnostic["original_deployment"]
        and evidence["prior_failed_recoveries"] == diagnostic["prior_failed_recoveries"]
        and evidence["recovery_invocation"] == diagnostic["recovery_invocation"],
        f"{case_name}: final provenance changed",
    )
    exact = [
        item
        for item in diagnostic["cloudflare"]["candidates"]
        if item["predicates"]["exact_target"]
    ]
    require(len(exact) == 1, f"{case_name}: oracle expected one exact target")
    target = exact[0]
    require(
        evidence["cloudflare"]
        == {
            "query": diagnostic["cloudflare"]["query"],
            "result_info": diagnostic["cloudflare"]["result_info"],
            "target_matches_on_page": 1,
            "deployment_id": target["id"],
            "project_name": target["project_name"],
            "environment": target["environment"],
            "branch": target["branch"],
            "commit_hash": target["commit_hash"],
            "url": target["url"],
            "created_on": target["created_on"],
            "modified_on": target["modified_on"],
            "latest_stage": target["latest_stage"],
        },
        f"{case_name}: final target evidence changed",
    )
    digest = hashlib.sha256(evidence_bytes).hexdigest()
    require(
        digest_path.read_text() == f"{digest}  {evidence_path.name}\n",
        f"{case_name}: final evidence digest mismatch",
    )
    require(
        validation_output.read_text().splitlines()
        == [
            f"deployment-id={DEPLOYMENT_ID}",
            f"evidence-sha256={digest}",
            f"evidence-json={evidence_path}",
            f"evidence-sha256-file={digest_path}",
        ],
        f"{case_name}: validator outputs unsafe or incomplete",
    )


def diagnostic_mutation(
    path: tuple[str | int, ...], replacement: Any
) -> Callable[[dict[str, Any]], None]:
    """Build a post-capture mutation for exercising the validator boundary."""

    def mutate(diagnostic: dict[str, Any]) -> None:
        target: Any = diagnostic
        for component in path[:-1]:
            target = target[component]
        target[path[-1]] = replacement

    return mutate


def run_recovery_case(
    capture_shell: str,
    validation_shell: str,
    case_name: str,
    response: dict[str, Any],
    *,
    capture_succeeds: bool,
    validation_succeeds: bool = False,
    curl_exit: int = 0,
    env_overrides: dict[str, str] | None = None,
    expected_gets: int = 1,
    diagnostic_mutator: Callable[[dict[str, Any]], None] | None = None,
) -> None:
    with tempfile.TemporaryDirectory(prefix=f"ah-pages-recovery-{case_name}-") as tmp:
        root = Path(tmp)
        runner_temp = root / "runner-temp"
        runner_temp.mkdir()
        fake_bin = fake_command_directory(root)
        response_path = root / "api-response.json"
        response_path.write_text(json.dumps(response, separators=(",", ":")))
        capture_output = root / "capture-output"
        validation_output = root / "validation-output"
        github_summary = root / "github-summary"
        curl_log = root / "curl-log"
        forbidden_log = root / "forbidden-commands"
        env = os.environ.copy()
        env.update(
            {
                "PATH": f"{fake_bin}{os.pathsep}{env['PATH']}",
                "RUNNER_TEMP": str(runner_temp),
                "GITHUB_OUTPUT": str(capture_output),
                "GITHUB_STEP_SUMMARY": str(github_summary),
                "CLOUDFLARE_ACCOUNT_ID": ACCOUNT_ID,
                "CLOUDFLARE_API_TOKEN": API_TOKEN,
                "RECOVERY_AUTHORIZATION": AUTHORIZATION,
                "EXPECTED_API_URL": API_URL,
                "FAKE_API_RESPONSE": str(response_path),
                "FAKE_CURL_LOG": str(curl_log),
                "FAKE_CURL_EXIT": str(curl_exit),
                "FORBIDDEN_COMMAND_LOG": str(forbidden_log),
                "GITHUB_REPOSITORY": "agent-harbor/agent-harbor",
                "GITHUB_WORKFLOW": "Deploy sites",
                "GITHUB_EVENT_NAME": "workflow_dispatch",
                "GITHUB_REF": "refs/heads/main",
                "GITHUB_REF_NAME": "main",
                "GITHUB_SHA": RECOVERY_SHA,
                "GITHUB_RUN_ID": "33071000000",
                "GITHUB_RUN_ATTEMPT": "1",
            }
        )
        env.update(env_overrides or {})
        capture_result = subprocess.run(
            ["bash", "-c", capture_shell],
            env=env,
            text=True,
            capture_output=True,
            check=False,
            timeout=10,
        )
        require(
            (capture_result.returncode == 0) == capture_succeeds,
            f"{case_name}: capture exit; {safe_process_diagnostics(capture_result)}",
        )
        calls = curl_log.read_text().splitlines() if curl_log.exists() else []
        require(len(calls) == expected_gets, f"{case_name}: unexpected GET count")
        if expected_gets:
            require(
                all(
                    json.loads(call) == {"method": "GET", "url": API_URL}
                    for call in calls
                ),
                f"{case_name}: request was not the exact read-only Pages GET",
            )
        require(
            not forbidden_log.exists(), f"{case_name}: deploy/write command executed"
        )
        retained = [
            *runner_temp.glob("agent-harbor-pages-response.*.json"),
            *runner_temp.glob("agent-harbor-pages-auth.*.header"),
            *runner_temp.glob("agent-harbor-pages-accepted.*"),
        ]
        require(not retained, f"{case_name}: raw/auth temporary retained: {retained}")
        artifact_dir = runner_temp / "agent-harbor-production-webui-pages-recovery-o4"
        diagnostic_path = (
            artifact_dir / "production-webui-pages-recovery-o4-diagnostic.json"
        )
        evidence_path = (
            artifact_dir
            / "accepted-evidence"
            / "agent-harbor-production-webui-pages-evidence.json"
        )
        digest_path = Path(f"{evidence_path}.sha256")
        diagnostic: dict[str, Any] | None = None
        if capture_succeeds:
            diagnostic = assert_diagnostic(case_name, diagnostic_path, response)
            require(
                capture_output.read_text().splitlines()
                == [f"diagnostic-json={diagnostic_path}"],
                f"{case_name}: unsafe capture outputs",
            )
            if diagnostic_mutator is not None:
                diagnostic_mutator(diagnostic)
                diagnostic_path.write_bytes(canonical_json(diagnostic))
            validation_env = dict(env)
            validation_env["GITHUB_OUTPUT"] = str(validation_output)
            validation_result = subprocess.run(
                ["bash", "-c", validation_shell],
                env=validation_env,
                text=True,
                capture_output=True,
                check=False,
                timeout=10,
            )
            require(
                (validation_result.returncode == 0) == validation_succeeds,
                f"{case_name}: validation exit; "
                f"{safe_process_diagnostics(validation_result)}",
            )
            if validation_succeeds:
                assert_final_evidence(
                    case_name,
                    evidence_path,
                    digest_path,
                    diagnostic,
                    validation_output,
                )
            else:
                require(
                    not evidence_path.exists() and not digest_path.exists(),
                    f"{case_name}: mismatch produced accepted final evidence",
                )
                require(
                    not validation_output.exists()
                    or validation_output.read_bytes() == b"",
                    f"{case_name}: mismatch produced accepted outputs",
                )
        else:
            require(
                not diagnostic_path.exists(),
                f"{case_name}: failed capture left uploadable diagnostic",
            )
            require(
                not evidence_path.exists() and not digest_path.exists(),
                f"{case_name}: failed capture produced final evidence",
            )

        observable = b"\n".join(
            (
                capture_result.stdout.encode(),
                capture_result.stderr.encode(),
                read_optional(capture_output),
                read_optional(validation_output),
                read_optional(github_summary),
                read_optional(curl_log),
                read_optional(diagnostic_path),
                read_optional(evidence_path),
                read_optional(digest_path),
            )
        )
        for forbidden in (
            API_TOKEN.encode(),
            b"RAW_API_BODY_MUST_NEVER_LEAK",
            b"Authorization: Bearer",
        ):
            require(forbidden not in observable, f"{case_name}: secret/raw data leaked")


def recovery_dynamic_suite(workflow_text: str) -> tuple[int, int, int]:
    recovery = load_workflow(workflow_text, "deploy-sites dynamic")["jobs"][
        "recover-production-webui-evidence"
    ]
    capture_shell = recovery["steps"][0]["run"]
    validation_shell = recovery["steps"][1]["run"]
    accepted = 0
    diagnostic_failures = 0
    capture_rejections = 0

    candidate_decoys = [
        deployment_record(
            id="11111111-1111-4111-8111-111111111111",
            project_name="wrong-project",
            deployment_trigger={
                "metadata": {"branch": "main", "commit_hash": "0" * 40}
            },
        ),
        deployment_record(),
        deployment_record(
            id="22222222-2222-4222-8222-222222222222",
            url="https://other.agent-harbor-webui.pages.dev",
            latest_stage={
                "name": "deploy",
                "status": "success",
                "started_on": "2026-08-27T11:45:10Z",
                "ended_on": None,
            },
        ),
        deployment_record(
            id="not-a-candidate",
            url="https://unrelated.pages.dev",
            deployment_trigger={
                "metadata": {"branch": "main", "commit_hash": "1" * 40}
            },
        ),
    ]
    for name, response in (
        ("exact-with-candidate-decoys-before-after", api_response(candidate_decoys)),
        (
            "exact-with-optional-totals-absent",
            api_response(result_info={"page": 1, "per_page": 10, "count": 1}),
        ),
    ):
        run_recovery_case(
            capture_shell,
            validation_shell,
            name,
            response,
            capture_succeeds=True,
            validation_succeeds=True,
        )
        accepted += 1

    mismatch_responses = [
        (
            "target-null-ended-on",
            api_response(
                [
                    deployment_record(
                        latest_stage={
                            "name": "deploy",
                            "status": "success",
                            "started_on": "2026-08-27T11:45:10Z",
                            "ended_on": None,
                        }
                    )
                ]
            ),
        ),
        (
            "target-tuple-mismatch",
            api_response(
                [
                    deployment_record(
                        deployment_trigger={
                            "metadata": {"branch": "dev", "commit_hash": "0" * 40}
                        }
                    )
                ]
            ),
        ),
        (
            "zero-candidates",
            api_response(
                [
                    deployment_record(
                        url="https://unrelated.pages.dev",
                        deployment_trigger={
                            "metadata": {"branch": "main", "commit_hash": "0" * 40}
                        },
                    )
                ]
            ),
        ),
        ("two-exact-targets", api_response([deployment_record(), deployment_record()])),
        ("invalid-target-uuid", api_response([deployment_record(id="not-a-uuid")])),
        (
            "nested-api-values-sanitized",
            api_response(
                [
                    deployment_record(
                        id={"raw_id": "RAW_API_BODY_MUST_NEVER_LEAK"},
                        project_name={"raw_project": "RAW_API_BODY_MUST_NEVER_LEAK"},
                        latest_stage={
                            "name": {"raw_name": "RAW_API_BODY_MUST_NEVER_LEAK"},
                            "status": "success",
                            "started_on": {
                                "raw_started": "RAW_API_BODY_MUST_NEVER_LEAK"
                            },
                            "ended_on": None,
                        },
                    )
                ]
            ),
        ),
    ]
    for name, response in mismatch_responses:
        run_recovery_case(
            capture_shell,
            validation_shell,
            name,
            response,
            capture_succeeds=True,
            validation_succeeds=False,
        )
        diagnostic_failures += 1

    validator_tampers = (
        (
            "validator-rejects-extra-top-level-key",
            diagnostic_mutation(("unexpected",), "injected"),
        ),
        (
            "validator-rejects-original-provenance-tamper",
            diagnostic_mutation(("original_deployment", "run_id"), 33068640726),
        ),
        (
            "validator-rejects-prior-failure-tamper",
            diagnostic_mutation(
                ("prior_failed_recoveries", 2, "failure_fact"), "ZERO-MATCHES"
            ),
        ),
        (
            "validator-rejects-current-invocation-tamper",
            diagnostic_mutation(("recovery_invocation", "head_sha"), "0" * 40),
        ),
        (
            "validator-rejects-query-tamper",
            diagnostic_mutation(("cloudflare", "query", "page"), 2),
        ),
        (
            "validator-rejects-result-info-extra-field",
            diagnostic_mutation(
                ("cloudflare", "result_info", "unreviewed"), "injected"
            ),
        ),
        (
            "validator-rejects-candidate-extra-field",
            diagnostic_mutation(
                ("cloudflare", "candidates", 0, "unreviewed"), "injected"
            ),
        ),
        (
            "validator-rederives-target-instead-of-trusting-predicates",
            diagnostic_mutation(
                ("cloudflare", "candidates", 0, "environment"), "preview"
            ),
        ),
    )
    for name, mutator in validator_tampers:
        run_recovery_case(
            capture_shell,
            validation_shell,
            name,
            api_response(),
            capture_succeeds=True,
            validation_succeeds=False,
            diagnostic_mutator=mutator,
        )
        diagnostic_failures += 1

    malformed_responses = [
        (
            "api-failure",
            {
                "success": False,
                "errors": [{"code": 1000}],
                "messages": [],
                "result": [],
                "result_info": {"page": 1, "per_page": 10, "count": 0},
            },
        ),
        ("result-not-array", api_response() | {"result": {}}),
        ("result-info-not-object", api_response(result_info=[])),
        (
            "result-info-page",
            api_response(result_info={"page": 2, "per_page": 10, "count": 1}),
        ),
        (
            "result-info-count",
            api_response(result_info={"page": 1, "per_page": 10, "count": 2}),
        ),
        (
            "scalar-candidate-schema",
            api_response([1]),
        ),
        (
            "scalar-latest-stage-schema",
            api_response([deployment_record(latest_stage=1)]),
        ),
    ]
    for name, response in malformed_responses:
        run_recovery_case(
            capture_shell,
            validation_shell,
            name,
            response,
            capture_succeeds=False,
        )
        capture_rejections += 1

    run_recovery_case(
        capture_shell,
        validation_shell,
        "http-failure",
        api_response(),
        capture_succeeds=False,
        curl_exit=22,
    )
    capture_rejections += 1

    invalid_invocations = (
        ("empty-authorization", {"RECOVERY_AUTHORIZATION": ""}),
        ("consumed-ordinal-1", {"RECOVERY_AUTHORIZATION": ORDINAL_1_AUTHORIZATION}),
        ("consumed-ordinal-2", {"RECOVERY_AUTHORIZATION": ORDINAL_2_AUTHORIZATION}),
        ("consumed-ordinal-3", {"RECOVERY_AUTHORIZATION": ORDINAL_3_AUTHORIZATION}),
        (
            "arbitrary-authorization",
            {"RECOVERY_AUTHORIZATION": f"{ORDINAL_4_AUTHORIZATION}-MALFORMED"},
        ),
        ("wrong-repository", {"GITHUB_REPOSITORY": "attacker/fork"}),
        ("wrong-workflow", {"GITHUB_WORKFLOW": "Other"}),
        ("wrong-event", {"GITHUB_EVENT_NAME": "pull_request"}),
        (
            "tag-named-main",
            {"GITHUB_REF": "refs/tags/main", "GITHUB_REF_NAME": "main"},
        ),
        ("wrong-branch", {"GITHUB_REF": "refs/heads/dev", "GITHUB_REF_NAME": "dev"}),
        ("wrong-ref-name", {"GITHUB_REF_NAME": "dev"}),
        ("bad-sha", {"GITHUB_SHA": "abc"}),
        ("zero-run", {"GITHUB_RUN_ID": "0"}),
        ("zero-attempt", {"GITHUB_RUN_ATTEMPT": "0"}),
    )
    for name, overrides in invalid_invocations:
        run_recovery_case(
            capture_shell,
            validation_shell,
            name,
            api_response(),
            capture_succeeds=False,
            env_overrides=overrides,
            expected_gets=0,
        )
        capture_rejections += 1

    return accepted, diagnostic_failures, capture_rejections


def recovery_shell_mutation_suite(workflow_text: str) -> int:
    recovery = load_workflow(workflow_text, "deploy-sites shell mutations")["jobs"][
        "recover-production-webui-evidence"
    ]
    capture_shell = recovery["steps"][0]["run"]
    validation_shell = recovery["steps"][1]["run"]
    exact = api_response()
    mismatch = api_response(
        [
            deployment_record(
                latest_stage={
                    "name": "deploy",
                    "status": "success",
                    "started_on": "2026-08-27T11:45:10Z",
                    "ended_on": None,
                }
            )
        ]
    )
    two_exact = api_response([deployment_record(), deployment_record()])
    invalid_uuid = api_response([deployment_record(id="not-a-uuid")])
    full_ref = 'test "$GITHUB_REF" = "refs/heads/main"'
    uuid_regex = (
        'test("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")'
    )
    require(
        capture_shell.count(uuid_regex) == 2,
        "capture must prove the UUID in its predicate and exact target",
    )
    uuid_weakened_capture = capture_shell.replace(uuid_regex, "length > 0")
    require(
        validation_shell.count(uuid_regex) == 2,
        "validator must prove the UUID independently and at final admission",
    )
    uuid_weakened_validation = validation_shell.replace(uuid_regex, "length > 0")
    validation_start = validation_shell.index("jq -e '\n")
    validation_end = validation_shell.index("\n\naccepted_staged=", validation_start)
    bypassed_validation = (
        validation_shell[:validation_start]
        + "jq -e 'true' \"$diagnostic_json\" >/dev/null"
        + validation_shell[validation_end:]
    )
    mutations: list[tuple[str, str, str, dict[str, Any], dict[str, Any]]] = [
        (
            "consumed-ordinal-1",
            replace_once(
                capture_shell,
                f'test "$RECOVERY_AUTHORIZATION" = "{AUTHORIZATION}"',
                f'test "$RECOVERY_AUTHORIZATION" = "{ORDINAL_1_AUTHORIZATION}"',
            ),
            validation_shell,
            exact,
            {
                "capture_succeeds": False,
                "env_overrides": {"RECOVERY_AUTHORIZATION": ORDINAL_1_AUTHORIZATION},
                "expected_gets": 0,
            },
        ),
        (
            "consumed-ordinal-2",
            replace_once(
                capture_shell,
                f'test "$RECOVERY_AUTHORIZATION" = "{AUTHORIZATION}"',
                f'test "$RECOVERY_AUTHORIZATION" = "{ORDINAL_2_AUTHORIZATION}"',
            ),
            validation_shell,
            exact,
            {
                "capture_succeeds": False,
                "env_overrides": {"RECOVERY_AUTHORIZATION": ORDINAL_2_AUTHORIZATION},
                "expected_gets": 0,
            },
        ),
        (
            "consumed-ordinal-3",
            replace_once(
                capture_shell,
                f'test "$RECOVERY_AUTHORIZATION" = "{AUTHORIZATION}"',
                f'test "$RECOVERY_AUTHORIZATION" = "{ORDINAL_3_AUTHORIZATION}"',
            ),
            validation_shell,
            exact,
            {
                "capture_succeeds": False,
                "env_overrides": {"RECOVERY_AUTHORIZATION": ORDINAL_3_AUTHORIZATION},
                "expected_gets": 0,
            },
        ),
        (
            "full-ref-removed",
            replace_once(capture_shell, f"{full_ref}\n", ""),
            validation_shell,
            exact,
            {
                "capture_succeeds": False,
                "env_overrides": {
                    "GITHUB_REF": "refs/tags/main",
                    "GITHUB_REF_NAME": "main",
                },
                "expected_gets": 0,
            },
        ),
        (
            "query-page",
            replace_once(
                capture_shell,
                "deployments?env=production&page=1&per_page=10",
                "deployments?env=production&page=2&per_page=10",
            ),
            validation_shell,
            exact,
            {"capture_succeeds": True, "validation_succeeds": True},
        ),
        (
            "candidate-filter-removed",
            replace_once(
                capture_shell,
                "    select(\n"
                '      .url == "https://3431b4d9.agent-harbor-webui.pages.dev" or\n'
                '      .deployment_trigger.metadata.commit_hash == "f0e8adc90262ffea87f5b1e27321dede2f42d5c6"\n'
                "    ) |\n",
                "",
            ),
            validation_shell,
            api_response(
                [
                    deployment_record(),
                    deployment_record(
                        id="unrelated",
                        url="https://unrelated.pages.dev",
                        deployment_trigger={
                            "metadata": {"branch": "main", "commit_hash": "0" * 40}
                        },
                    ),
                ]
            ),
            {"capture_succeeds": True, "validation_succeeds": True},
        ),
        (
            "validator-bypassed-produces-final-on-mismatch",
            capture_shell,
            bypassed_validation,
            mismatch,
            {"capture_succeeds": True, "validation_succeeds": False},
        ),
        (
            "validator-uniqueness-weakened",
            capture_shell,
            replace_once(
                replace_once(
                    validation_shell,
                    "($validated | length) == 1 and",
                    "($validated | length) >= 1 and",
                ),
                ".cloudflare.exact_target_matches_on_page == 1 and",
                ".cloudflare.exact_target_matches_on_page >= 1 and",
            ),
            two_exact,
            {"capture_succeeds": True, "validation_succeeds": False},
        ),
        (
            "validator-uuid-weakened",
            uuid_weakened_capture,
            uuid_weakened_validation,
            invalid_uuid,
            {"capture_succeeds": True, "validation_succeeds": False},
        ),
        (
            "retry",
            replace_once(
                capture_shell,
                "  --request GET \\\n",
                "  --retry 3 \\\n  --request GET \\\n",
            ),
            validation_shell,
            exact,
            {"capture_succeeds": True, "validation_succeeds": True},
        ),
        (
            "redirect",
            replace_once(
                capture_shell,
                "  --request GET \\\n",
                "  --location \\\n  --request GET \\\n",
            ),
            validation_shell,
            exact,
            {"capture_succeeds": True, "validation_succeeds": True},
        ),
        (
            "sleep",
            replace_once(
                capture_shell, "curl --proto '=https'", "sleep 1\ncurl --proto '=https'"
            ),
            validation_shell,
            exact,
            {"capture_succeeds": True, "validation_succeeds": True},
        ),
        (
            "second-request",
            replace_once(
                capture_shell,
                "curl --proto '=https'",
                "curl --proto '=https'\ncurl --proto '=https'",
            ),
            validation_shell,
            exact,
            {"capture_succeeds": True, "validation_succeeds": True},
        ),
        (
            "deploy-command",
            replace_once(
                capture_shell,
                "curl --proto '=https'",
                "wrangler pages deploy forbidden\ncurl --proto '=https'",
            ),
            validation_shell,
            exact,
            {"capture_succeeds": True, "validation_succeeds": True},
        ),
        (
            "ordinal-3-provenance",
            replace_once(
                capture_shell,
                "      run_id: 33129098810,",
                "      run_id: 33129098811,",
            ),
            validation_shell,
            exact,
            {"capture_succeeds": True, "validation_succeeds": True},
        ),
        (
            "digest-weakened",
            capture_shell,
            replace_once(
                validation_shell,
                'evidence_digest="$(sha256sum "$staged_evidence" | cut -d \' \' -f 1)"',
                'evidence_digest="not-a-digest"',
            ),
            exact,
            {"capture_succeeds": True, "validation_succeeds": True},
        ),
    ]
    rejected = 0
    for name, mutated_capture, mutated_validation, response, options in mutations:
        try:
            run_recovery_case(
                mutated_capture,
                mutated_validation,
                f"shell-mutation-{name}",
                response,
                **options,
            )
        except ContractError:
            rejected += 1
            continue
        raise ContractError(f"dynamic recovery shell mutation was accepted: {name}")
    return rejected


def expected_future_evidence(env: dict[str, str]) -> dict[str, Any]:
    return {
        "schema": "agent-harbor-production-webui-pages-deployment-evidence-v1",
        "github": {
            "repository": "agent-harbor/agent-harbor",
            "workflow": ".github/workflows/deploy-sites.yml",
            "event": "workflow_dispatch",
            "ref": env["GITHUB_REF_NAME"],
            "head_sha": env["GITHUB_SHA"],
            "production_webui": True,
            "run_id": int(env["GITHUB_RUN_ID"]),
            "run_attempt": int(env["GITHUB_RUN_ATTEMPT"]),
        },
        "cloudflare": {
            "deployment_id": env["DEPLOYMENT_ID"],
            "project_name": "agent-harbor-webui",
            "environment": "production",
            "branch": "main",
            "commit_hash": env["GITHUB_SHA"],
            "url": env["DEPLOYMENT_URL"],
            "alias_url": env["DEPLOYMENT_ALIAS_URL"] or None,
        },
    }


def run_future_case(
    shell_block: str,
    case_name: str,
    overrides: dict[str, str],
    *,
    succeeds: bool,
) -> None:
    with tempfile.TemporaryDirectory(prefix=f"ah-pages-future-{case_name}-") as tmp:
        root = Path(tmp)
        runner_temp = root / "runner-temp"
        runner_temp.mkdir()
        fake_bin = fake_command_directory(root)
        forbidden_log = root / "forbidden-commands"
        github_output = root / "github-output"
        github_summary = root / "github-summary"
        env = os.environ.copy()
        env.update(
            {
                "PATH": f"{fake_bin}{os.pathsep}{env['PATH']}",
                "RUNNER_TEMP": str(runner_temp),
                "GITHUB_OUTPUT": str(github_output),
                "GITHUB_STEP_SUMMARY": str(github_summary),
                "DEPLOYMENT_ID": DEPLOYMENT_ID,
                "DEPLOYMENT_URL": DEPLOYMENT_URL,
                "DEPLOYMENT_ALIAS_URL": ALIAS_URL,
                "PAGES_ENVIRONMENT": "production",
                "GITHUB_REPOSITORY": "agent-harbor/agent-harbor",
                "GITHUB_WORKFLOW": "Deploy sites",
                "GITHUB_EVENT_NAME": "workflow_dispatch",
                "GITHUB_REF_NAME": "codex/future-production-webui",
                "GITHUB_SHA": "1234567890abcdef1234567890abcdef12345678",
                "GITHUB_RUN_ID": "33070000000",
                "GITHUB_RUN_ATTEMPT": "1",
                "FORBIDDEN_COMMAND_LOG": str(forbidden_log),
            }
        )
        env.update(overrides)
        result = subprocess.run(
            ["bash", "-c", shell_block],
            env=env,
            text=True,
            capture_output=True,
            check=False,
            timeout=10,
        )
        require(
            (result.returncode == 0) == succeeds,
            f"future {case_name}: unexpected exit; {safe_process_diagnostics(result)}",
        )
        require(
            not forbidden_log.exists(),
            f"future {case_name}: network/deploy command ran",
        )
        evidence_path = (
            runner_temp / "agent-harbor-production-webui-pages-evidence.json"
        )
        digest_path = Path(f"{evidence_path}.sha256")
        if succeeds:
            expected_bytes = canonical_json(expected_future_evidence(env))
            require(
                evidence_path.read_bytes() == expected_bytes,
                f"future {case_name}: JSON",
            )
            digest = hashlib.sha256(expected_bytes).hexdigest()
            require(
                digest_path.read_text() == f"{digest}  {evidence_path.name}\n",
                f"future {case_name}: digest",
            )
        else:
            require(
                not evidence_path.exists(),
                f"future {case_name}: invalid evidence retained",
            )
            require(
                not digest_path.exists(), f"future {case_name}: invalid digest retained"
            )


def future_dynamic_suite(workflow_text: str) -> tuple[int, int]:
    workflow = load_workflow(workflow_text, "deploy-sites future dynamic")
    shell_block = workflow["jobs"]["record-production-webui-deployment-evidence"][
        "steps"
    ][0]["run"]
    run_future_case(shell_block, "valid-alias", {}, succeeds=True)
    run_future_case(
        shell_block, "valid-no-alias", {"DEPLOYMENT_ALIAS_URL": ""}, succeeds=True
    )
    invalid = (
        ("empty-id", {"DEPLOYMENT_ID": ""}),
        ("invalid-id", {"DEPLOYMENT_ID": "6ba1b8b7"}),
        ("empty-url", {"DEPLOYMENT_URL": ""}),
        ("wrong-url-project", {"DEPLOYMENT_URL": "https://3431b4d9.other.pages.dev"}),
        ("non-immutable-url", {"DEPLOYMENT_URL": ALIAS_URL}),
        ("wrong-environment", {"PAGES_ENVIRONMENT": "preview"}),
        (
            "wrong-alias",
            {"DEPLOYMENT_ALIAS_URL": "https://dev.agent-harbor-webui.pages.dev"},
        ),
        ("wrong-repository", {"GITHUB_REPOSITORY": "attacker/fork"}),
        ("wrong-workflow", {"GITHUB_WORKFLOW": "Other"}),
        ("wrong-event", {"GITHUB_EVENT_NAME": "pull_request"}),
        ("empty-ref", {"GITHUB_REF_NAME": ""}),
        ("unsafe-ref", {"GITHUB_REF_NAME": "main\nforged=true"}),
        ("invalid-sha", {"GITHUB_SHA": "abc"}),
        ("zero-run", {"GITHUB_RUN_ID": "0"}),
        ("nonnumeric-run", {"GITHUB_RUN_ID": "one"}),
        ("zero-attempt", {"GITHUB_RUN_ATTEMPT": "0"}),
    )
    for name, overrides in invalid:
        run_future_case(shell_block, name, overrides, succeeds=False)
    return 2, len(invalid)


def replace_once(text: str, old: str, new: str) -> str:
    count = text.count(old)
    require(count == 1, f"mutation source is not unique ({count}): {old!r}")
    return text.replace(old, new, 1)


def mutation_suite(workflow_text: str, reusable_text: str) -> int:
    mutations: list[tuple[str, str, str]] = []

    def workflow_mutation(name: str, old: str, new: str) -> None:
        mutations.append((name, replace_once(workflow_text, old, new), reusable_text))

    def workflow_mutation_count(
        name: str, old: str, new: str, expected_count: int
    ) -> None:
        require(
            workflow_text.count(old) == expected_count,
            f"mutation source count changed: {name}",
        )
        mutations.append((name, workflow_text.replace(old, new), reusable_text))

    def reusable_mutation(name: str, old: str, new: str) -> None:
        mutations.append((name, workflow_text, replace_once(reusable_text, old, new)))

    workflow_mutation(
        "reject-recovery-closure-removed",
        "          (inputs.recover_production_webui_evidence ||\n",
        "          (false ||\n",
    )
    workflow_mutation(
        "reject-nonempty-authorization-removed",
        "           inputs.recovery_authorization != '') }}",
        "           false) }}",
    )
    workflow_mutation(
        "historical-recovery-reenabled",
        "    if: ${{ false }}\n    runs-on: ubuntu-latest\n    timeout-minutes: 5",
        "    if: ${{ inputs.recover_production_webui_evidence }}\n"
        "    runs-on: ubuntu-latest\n    timeout-minutes: 5",
    )
    workflow_mutation(
        "reuse-consumed-ordinal-3-authorization",
        f'          test "$RECOVERY_AUTHORIZATION" = "{AUTHORIZATION}"',
        f'          test "$RECOVERY_AUTHORIZATION" = "{ORDINAL_3_AUTHORIZATION}"',
    )
    workflow_mutation(
        "remove-raw-cleanup",
        '            rm -f -- "$raw_response" "$auth_header" "$staged_diagnostic"',
        "            true # raw response retained",
    )
    ref_gates = (
        '          test "$GITHUB_REF" = "refs/heads/main"\n'
        '          test "$GITHUB_REF_NAME" = "main"\n'
    )
    delayed_ref_gates = replace_once(workflow_text, ref_gates, "")
    delayed_ref_gates = replace_once(
        delayed_ref_gates,
        '          [[ "$CLOUDFLARE_ACCOUNT_ID" =~ ^[0-9a-f]{32}$ ]]\n',
        '          [[ "$CLOUDFLARE_ACCOUNT_ID" =~ ^[0-9a-f]{32}$ ]]\n' + ref_gates,
    )
    mutations.append(
        ("main-gates-after-secret-boundary", delayed_ref_gates, reusable_text)
    )
    workflow_mutation(
        "query-preview-environment",
        "deployments?env=production&page=1&per_page=10",
        "deployments?env=preview&page=1&per_page=10",
    )
    workflow_mutation(
        "query-second-page",
        "deployments?env=production&page=1&per_page=10",
        "deployments?env=production&page=2&per_page=10",
    )
    workflow_mutation(
        "query-unbounded-page",
        "deployments?env=production&page=1&per_page=10",
        "deployments?env=production&page=1&per_page=100",
    )
    workflow_mutation(
        "follow-redirect",
        "            --request GET \\\n",
        "            --location \\\n            --request GET \\\n",
    )
    workflow_mutation(
        "retry-request",
        "            --request GET \\\n",
        "            --retry 3 \\\n            --request GET \\\n",
    )
    workflow_mutation(
        "write-request",
        "            --request GET \\\n",
        "            --request POST \\\n",
    )
    workflow_mutation(
        "second-network-request",
        "          curl --proto '=https'",
        "          curl --proto '=https'\n          curl --proto '=https'",
    )
    workflow_mutation(
        "sleep-around-request",
        "          curl --proto '=https'",
        "          sleep 2\n          curl --proto '=https'",
    )
    workflow_mutation(
        "ignore-request-failure",
        '            --output "$raw_response" \\\n',
        '            --output "$raw_response" \\\n            || true \\\n',
    )
    workflow_mutation(
        "broad-selector-catch",
        "              sanitized_candidate\n",
        "              try sanitized_candidate catch {}\n",
    )
    workflow_mutation("api-success-weakened", ".success == true", ".success != false")
    workflow_mutation(
        "result-array-weakened",
        '(.result | type == "array")',
        "(.result != null)",
    )
    workflow_mutation_count(
        "result-info-page-weakened",
        ".result_info.page == 1",
        ".result_info.page >= 1",
        2,
    )
    workflow_mutation(
        "result-info-count-weakened",
        ".result_info.count == (.result | length)",
        ".result_info.count >= (.result | length)",
    )
    workflow_mutation(
        "jq16-direct-object-comparison-parentheses-removed",
        'project_exact: (.project_name == "agent-harbor-webui")',
        'project_exact: .project_name == "agent-harbor-webui"',
    )
    workflow_mutation(
        "jq16-type-object-comparison-parentheses-removed",
        'created_timestamp_valid: (($created_epoch | type) == "number")',
        'created_timestamp_valid: ($created_epoch | type) == "number"',
    )
    selector = (
        "              select(\n"
        '                .url == "https://3431b4d9.agent-harbor-webui.pages.dev" or\n'
        "                .deployment_trigger.metadata.commit_hash == "
        '"f0e8adc90262ffea87f5b1e27321dede2f42d5c6"\n'
        "              ) |\n"
    )
    workflow_mutation("candidate-filter-removed", selector, "")
    workflow_mutation(
        "candidate-filter-widened",
        selector,
        "              select(true) |\n",
    )
    workflow_mutation(
        "copy-cloudflare-aliases",
        "                candidates: $candidates\n",
        "                aliases: .result[0].aliases,\n"
        "                candidates: $candidates\n",
    )
    workflow_mutation(
        "copy-cloudflare-account-id",
        "                candidates: $candidates\n",
        "                account_id: env.CLOUDFLARE_ACCOUNT_ID,\n"
        "                candidates: $candidates\n",
    )
    workflow_mutation(
        "diagnostic-publication-not-atomic",
        '          mv -- "$staged_diagnostic" "$diagnostic_json"',
        '          cp -- "$staged_diagnostic" "$diagnostic_json"',
    )
    workflow_mutation(
        "diagnostic-schema-weakened",
        'schema: "agent-harbor-production-webui-pages-recovery-diagnostic-v1"',
        'schema: "untrusted-diagnostic"',
    )
    workflow_mutation(
        "diagnostic-claims-acceptance",
        'disposition: "diagnostic-not-accepted-evidence"',
        'disposition: "accepted-production-evidence"',
    )
    workflow_mutation(
        "ordinal-1-http-fact-tampered",
        '                  failure_fact: "HTTP-400"',
        '                  failure_fact: "HTTP-200"',
    )
    workflow_mutation(
        "ordinal-2-run-tampered",
        "                  run_id: 33126663362",
        "                  run_id: 33126663363",
    )
    workflow_mutation(
        "ordinal-3-run-tampered",
        "                  run_id: 33129098810",
        "                  run_id: 33129098811",
    )
    workflow_mutation(
        "ordinal-3-job-tampered",
        "                  recovery_job_id: 98714171768",
        "                  recovery_job_id: 98714171769",
    )
    workflow_mutation(
        "ordinal-3-head-tampered",
        '                  head_sha: "bf5c522c845983862ea5829f9496dd69b6a57ffc"',
        f'                  head_sha: "{RECOVERY_SHA}"',
    )
    workflow_mutation(
        "ordinal-3-fact-tampered",
        '                  failure_fact: "POST-MATCH-TRANSFORM-VALIDATION-EXIT-1"',
        '                  failure_fact: "ZERO-MATCHES"',
    )
    workflow_mutation(
        "ordinal-3-transform-outcome-tampered",
        '                  nullable_safe_match_transform: "success"',
        '                  nullable_safe_match_transform: "failure"',
    )
    workflow_mutation(
        "ordinal-3-artifact-claimed",
        '                  nullable_safe_match_transform: "success",\n'
        "                  artifact_produced: false",
        '                  nullable_safe_match_transform: "success",\n'
        "                  artifact_produced: true",
    )
    workflow_mutation(
        "ordinal-4-run-tampered",
        "# run_id=33132329757; run_attempt=1; recovery_job_id=98724470330",
        "# run_id=33132329758; run_attempt=1; recovery_job_id=98724470330",
    )
    workflow_mutation(
        "ordinal-4-parser-failure-tampered",
        "# capture_failure_fact=JQ-OBJECT-VALUE-COMPARISON-PARSER-EXIT-3",
        "# capture_failure_fact=ZERO-MATCHES",
    )
    workflow_mutation(
        "ordinal-4-compile-error-count-tampered",
        "# capture=failure; jq_compile_errors=11",
        "# capture=failure; jq_compile_errors=10",
    )
    workflow_mutation(
        "ordinal-4-artifact-claimed",
        "# validator=skipped; upload=skipped; artifact_produced=false",
        "# validator=skipped; upload=skipped; artifact_produced=true",
    )
    workflow_mutation(
        "current-ordinal-tampered",
        "              recovery_invocation: {\n                ordinal: 4,",
        "              recovery_invocation: {\n                ordinal: 3,",
    )
    workflow_mutation(
        "original-run-tampered",
        "                run_id: 33068640725",
        "                run_id: 33068640726",
    )
    workflow_mutation(
        "original-job-tampered",
        "                deploy_job_id: 98504936089",
        "                deploy_job_id: 98504936090",
    )
    workflow_mutation(
        "wrangler-completion-time-tampered",
        '                wrangler_completed_at: "2026-08-27T11:45:30.7436913Z"',
        '                wrangler_completed_at: "2026-08-27T11:45:31Z"',
    )
    for name, old, new, expected_count in (
        (
            "exact-project-weakened",
            '          .project_name == "agent-harbor-webui" and',
            '          .project_name != "" and',
            2,
        ),
        (
            "exact-environment-weakened",
            '          .environment == "production" and',
            '          .environment != "" and',
            2,
        ),
        (
            "exact-branch-weakened",
            '          .deployment_trigger.metadata.branch == "main" and',
            '          .deployment_trigger.metadata.branch != "" and',
            1,
        ),
        (
            "exact-commit-weakened",
            "          .deployment_trigger.metadata.commit_hash == "
            '"f0e8adc90262ffea87f5b1e27321dede2f42d5c6" and',
            '          .deployment_trigger.metadata.commit_hash != "" and',
            1,
        ),
        (
            "exact-url-weakened",
            '          .url == "https://3431b4d9.agent-harbor-webui.pages.dev" and',
            '          (.url | startswith("https://")) and',
            2,
        ),
        (
            "exact-stage-weakened",
            '          .latest_stage.status == "success" and',
            '          .latest_stage.status != "failure" and',
            2,
        ),
        (
            "exact-ended-time-weakened",
            "          ($stage_ended_epoch | in_original_run_window)",
            "          true",
            1,
        ),
    ):
        workflow_mutation_count(name, old, new, expected_count)
    workflow_mutation(
        "validator-cardinality-weakened",
        "            .cloudflare.exact_target_matches_on_page == 1 and",
        "            .cloudflare.exact_target_matches_on_page >= 1 and",
    )
    workflow_mutation(
        "validator-made-nonblocking",
        "        id: validate\n        shell: bash",
        "        id: validate\n        continue-on-error: true\n        shell: bash",
    )
    workflow_mutation(
        "validator-error-ignored",
        '          \' "$diagnostic_json" >/dev/null\n',
        '          \' "$diagnostic_json" >/dev/null || true\n',
    )
    workflow_mutation(
        "final-evidence-schema-removed",
        "            [.cloudflare.candidates[] | select(.predicates.exact_target)] as $matches |\n"
        "            {\n"
        '              schema: "agent-harbor-production-webui-pages-deployment-evidence-v1"',
        "            [.cloudflare.candidates[] | select(.predicates.exact_target)] as $matches |\n"
        "            {\n"
        '              schema: "diagnostic-only"',
    )
    workflow_mutation(
        "final-digest-weakened",
        '          \' "$diagnostic_json" >"$staged_evidence"\n\n'
        '          evidence_digest="$(sha256sum "$staged_evidence" | cut -d \' \' -f 1)"',
        '          \' "$diagnostic_json" >"$staged_evidence"\n\n'
        '          evidence_digest="unverified"',
    )
    workflow_mutation(
        "always-upload-removed",
        "        if: ${{ always() && steps.capture.outcome == 'success' }}\n",
        "",
    )
    workflow_mutation(
        "always-upload-weakened",
        "        if: ${{ always() && steps.capture.outcome == 'success' }}",
        "        if: ${{ success() }}",
    )
    validation_step_marker = (
        "      - name: Validate exact target and produce final evidence\n"
    )
    upload_step_marker = (
        "      - name: Upload sanitized recovery diagnostic and accepted evidence\n"
    )
    validation_step_start = workflow_text.index(validation_step_marker)
    upload_step_start = workflow_text.index(upload_step_marker)
    upload_step_end = workflow_text.index("\n\n  # Job 1:", upload_step_start)
    reordered_upload = (
        workflow_text[:validation_step_start]
        + workflow_text[upload_step_start:upload_step_end]
        + "\n"
        + workflow_text[validation_step_start:upload_step_start]
        + workflow_text[upload_step_end:]
    )
    mutations.append(
        ("always-upload-reordered-before-validator", reordered_upload, reusable_text)
    )
    workflow_mutation(
        "upload-raw-temp-root",
        "          path: ${{ runner.temp }}/agent-harbor-production-webui-pages-recovery-o4/",
        "          path: ${{ runner.temp }}/",
    )
    workflow_mutation(
        "reuse-ordinal-3-artifact-name",
        "production-webui-pages-diagnostic-deploy-run-33068640725-attempt-1-recovery-o4",
        "production-webui-pages-evidence-deploy-run-33068640725-attempt-1-recovery-o3",
    )
    workflow_mutation(
        "unpinned-recovery-upload",
        "      - name: Upload sanitized recovery diagnostic and accepted evidence\n"
        f"        if: ${{{{ always() && steps.capture.outcome == 'success' }}}}\n"
        f"        uses: {UPLOAD_ARTIFACT}",
        "      - name: Upload sanitized recovery diagnostic and accepted evidence\n"
        "        if: ${{ always() && steps.capture.outcome == 'success' }}\n"
        "        uses: actions/upload-artifact@v4",
    )
    workflow_mutation(
        "short-artifact-retention",
        "          retention-days: 90\n\n  # Job 1:",
        "          retention-days: 1\n\n  # Job 1:",
    )
    workflow_mutation(
        "self-hosted-recovery",
        "    runs-on: ubuntu-latest\n    timeout-minutes: 5\n"
        "    permissions:\n      contents: read\n    outputs:",
        "    runs-on: self-hosted\n    timeout-minutes: 5\n"
        "    permissions:\n      contents: read\n    outputs:",
    )
    workflow_mutation(
        "broad-recovery-permissions",
        "    permissions:\n      contents: read\n    outputs:",
        "    permissions: write-all\n    outputs:",
    )
    workflow_mutation(
        "capture-output-trusted-as-final",
        "      deployment-id: ${{ steps.validate.outputs.deployment-id }}",
        "      deployment-id: ${{ steps.capture.outputs.deployment-id }}",
    )
    workflow_mutation(
        "add-recovery-checkout",
        "    steps:\n      - name: Capture sanitized Cloudflare Pages diagnostic",
        "    steps:\n      - uses: actions/checkout@v5\n"
        "      - name: Capture sanitized Cloudflare Pages diagnostic",
    )

    workflow_mutation(
        "allow-recovery-to-deploy-webui",
        "          (!inputs.recover_production_webui_evidence &&\n"
        "           inputs.recovery_authorization == '') }}",
        "          inputs.recover_production_webui_evidence }}",
    )
    workflow_mutation(
        "future-recorder-not-production-only",
        "          inputs.production_webui &&\n"
        "          !inputs.recover_production_webui_evidence &&",
        "          !inputs.recover_production_webui_evidence &&",
    )
    workflow_mutation(
        "future-evidence-digest-weakened",
        '            }\' >"$evidence_json"\n\n'
        '          evidence_digest="$(sha256sum "$evidence_json" | cut -d \' \' -f 1)"\n'
        "          printf '%s  %s\\n' \"$evidence_digest\"",
        '            }\' >"$evidence_json"\n\n'
        '          evidence_digest="unverified"\n'
        "          printf '%s  %s\\n' \"$evidence_digest\"",
    )
    reusable_mutation(
        "future-deploy-commit-unbound",
        " --commit-hash=${{ github.sha }}",
        "",
    )
    reusable_mutation(
        "unpinned-wrangler",
        f"uses: {WRANGLER_ACTION}",
        "uses: cloudflare/wrangler-action@v3",
    )
    reusable_mutation(
        "weaken-attic-key",
        "trusted-public-keys: ${{ vars.ATTIC_TRUSTED_PUBLIC_KEY }}",
        "trusted-public-keys: ${{ vars.TRUSTED_PUBLIC_KEYS }}",
    )
    reusable_mutation(
        "persist-submodule-token",
        "          persist-credentials: false\n",
        "          persist-credentials: true\n",
    )
    reusable_mutation(
        "writable-submodule-token",
        "          permission-contents: read\n",
        "          permission-contents: write\n",
    )
    reusable_mutation(
        "submodule-token-for-extra-repository",
        "            platform\n",
        "            platform\n            infra\n",
    )
    reusable_mutation(
        "installation-wide-submodule-token",
        "          repositories: |\n"
        "            agent-harbor\n"
        "            agent-harbor-public\n"
        "            platform\n",
        "",
    )
    reusable_mutation(
        "submodule-token-leaks-into-build",
        "          NEXT_PUBLIC_GA_ID: ${{ secrets.NEXT_PUBLIC_GA_ID }}\n",
        "          NEXT_PUBLIC_GA_ID: ${{ secrets.NEXT_PUBLIC_GA_ID }}\n"
        "          GH_TOKEN: ${{ steps.submodule-token.outputs.token }}\n",
    )
    reusable_mutation(
        "platform-submodule-dropped",
        "          submodules: recursive\n",
        "          submodules: false\n",
    )
    reusable_mutation(
        "restore-long-lived-cachix-secret",
        "      NEXT_PUBLIC_WORKER_URL:\n        required: true\n",
        "      CACHIX_AUTH_TOKEN:\n        required: true\n"
        "      NEXT_PUBLIC_WORKER_URL:\n        required: true\n",
    )

    rejected = 0
    for name, mutated_workflow, mutated_reusable in mutations:
        try:
            validate(mutated_workflow, mutated_reusable)
        except (ContractError, KeyError, StopIteration, TypeError):
            rejected += 1
            continue
        raise ContractError(f"negative mutation was accepted: {name}")
    return rejected


def main() -> int:
    if len(sys.argv) != 3:
        print(
            f"usage: {sys.argv[0]} DEPLOY_SITES REUSABLE_DEPLOY_SITE", file=sys.stderr
        )
        return 2
    workflow_text = Path(sys.argv[1]).read_text()
    reusable_text = Path(sys.argv[2]).read_text()
    validate_jq_parser_compatibility_contract()
    validate_test_wrapper()
    validate(workflow_text, reusable_text)
    rejected = mutation_suite(workflow_text, reusable_text)
    recovery_accepted, recovery_diagnostic, recovery_rejected = recovery_dynamic_suite(
        workflow_text
    )
    recovery_shell_mutations = recovery_shell_mutation_suite(workflow_text)
    future_positive, future_negative = future_dynamic_suite(workflow_text)
    print(
        "strict Pages evidence contract passed; "
        f"{rejected} semantic mutations rejected; "
        f"recovery shell {recovery_accepted} accepted/"
        f"{recovery_diagnostic} diagnostic-only/"
        f"{recovery_rejected} rejected; "
        f"{recovery_shell_mutations} executed shell mutations rejected; "
        f"future recorder {future_positive} positive/{future_negative} negative"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
