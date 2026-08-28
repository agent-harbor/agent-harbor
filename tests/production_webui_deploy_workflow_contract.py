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
AUTHORIZATION = (
    "AHPR-MV03-RECOVER-O3-AFTER-FAILED-RUN-33126663362-ATTEMPT-1-"
    "JOB-98706342915-HEAD-3FF288BE8CB1139A1343E04B8013856BAC87D05F-"
    "JQ-NULL-TIMESTAMP-DEPLOY-RUN-33068640725-ATTEMPT-1-JOB-98504936089-"
    "HEAD-F0E8ADC90262FFEA87F5B1E27321DEDE2F42D5C6"
)
CONSUMED_AUTHORIZATIONS = (ORDINAL_1_AUTHORIZATION, ORDINAL_2_AUTHORIZATION)
UPLOAD_ARTIFACT = "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02"
WRANGLER_ACTION = "cloudflare/wrangler-action@9acf94ace14e7dc412b076f2c5c20b8ce93c79cd"
REJECT_IF = f"""${{{{ github.event_name == 'workflow_dispatch' &&
    ((inputs.production_webui && inputs.recover_production_webui_evidence) ||
     (inputs.recover_production_webui_evidence && github.ref != 'refs/heads/main') ||
     (inputs.recover_production_webui_evidence && github.ref_name != 'main') ||
     (inputs.recover_production_webui_evidence && inputs.recovery_authorization != '{AUTHORIZATION}') ||
     (!inputs.recover_production_webui_evidence && inputs.recovery_authorization != '')) }}}}"""
RECOVERY_IF = f"""${{{{ github.event_name == 'workflow_dispatch' &&
    !inputs.production_webui &&
    inputs.recover_production_webui_evidence &&
    github.ref == 'refs/heads/main' &&
    github.ref_name == 'main' &&
    inputs.recovery_authorization == '{AUTHORIZATION}' }}}}"""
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
ACCOUNT_ID = "0123456789abcdef0123456789abcdef"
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


def load_workflow(text: str, context: str) -> dict:
    try:
        value = yaml.load(text, Loader=yaml.BaseLoader)
    except yaml.YAMLError as error:
        raise ContractError(f"{context}: invalid YAML: {error}") from error
    require(isinstance(value, dict), f"{context}: workflow must be a mapping")
    return value


def validate_test_wrapper() -> None:
    wrapper = (
        Path(__file__).with_name("production-webui-deploy-workflow-test").read_text()
    )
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
    """Prove the exact locked guards have one active mode for every dispatch."""

    authorizations = (
        "",
        AUTHORIZATION,
        ORDINAL_1_AUTHORIZATION,
        ORDINAL_2_AUTHORIZATION,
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
                    reject = (
                        (production and recovery)
                        or (recovery and full_ref != "refs/heads/main")
                        or (recovery and ref_name != "main")
                        or (recovery and authorization != AUTHORIZATION)
                        or (not recovery and authorization != "")
                    )
                    recover = (
                        not production
                        and recovery
                        and full_ref == "refs/heads/main"
                        and ref_name == "main"
                        and authorization == AUTHORIZATION
                    )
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
                    valid_recovery = (
                        not production
                        and recovery
                        and full_ref == "refs/heads/main"
                        and ref_name == "main"
                        and authorization == AUTHORIZATION
                    )
                    valid_modes = sum((valid_normal, valid_production, valid_recovery))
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
                    elif valid_recovery:
                        require(
                            recover
                            and not deploy_webui
                            and not deploy_non_production
                            and not record,
                            "recovery dispatch is not read-only",
                        )
                    else:
                        raise ContractError("unclassified dispatch mode did not reject")

                    if authorization in CONSUMED_AUTHORIZATIONS:
                        require(
                            reject and not recover, "consumed recovery authorization"
                        )

    for event_name in ("pull_request", "workflow_run"):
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
        all(token not in workflow_text for token in CONSUMED_AUTHORIZATIONS),
        "consumed recovery authorizations must not remain executable",
    )

    triggers = workflow.get("on", {})
    require(
        set(triggers) == {"pull_request", "workflow_dispatch", "workflow_run"},
        "existing PR, dispatch, and workflow-run triggers must remain enabled",
    )
    require(triggers["pull_request"] == {"branches": ["main"]}, "PR trigger changed")
    require(
        triggers["workflow_run"]
        == {"workflows": ["CI"], "types": ["completed"], "branches": ["main", "**"]},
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
        inputs["recovery_authorization"]["default"] == "",
        "recovery authorization must default empty",
    )
    require(
        inputs["recovery_authorization"]["type"] == "string"
        and inputs["recovery_authorization"]["required"] == "false",
        "authorization must be an optional string",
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
    require(reject_job["runs-on"] == "ubuntu-latest", "reject job runner")
    require(reject_job["timeout-minutes"] == "1", "reject job timeout")
    require(reject_job["permissions"] == {"contents": "read"}, "reject permissions")
    require(len(reject_job["steps"]) == 1, "reject job must have one local step")
    require(
        reject_job["steps"][0]["run"].rstrip().endswith("exit 1"),
        "invalid manual mode must produce a failing job",
    )

    recovery = jobs["recover-production-webui-evidence"]
    recovery_if = recovery["if"]
    require(recovery_if == RECOVERY_IF, "recovery mode guard changed")
    require(recovery["runs-on"] == "ubuntu-latest", "recovery must use GitHub runner")
    require(recovery["timeout-minutes"] == "5", "recovery timeout must stay short")
    require(recovery["permissions"] == {"contents": "read"}, "recovery permissions")
    require(
        len(recovery["steps"]) == 2, "recovery has exactly capture and upload steps"
    )

    capture = recovery["steps"][0]
    require("uses" not in capture, "capture cannot invoke another action")
    require(capture["id"] == "capture", "capture output identity")
    require(
        capture["env"]
        == {
            "CLOUDFLARE_ACCOUNT_ID": "${{ secrets.CLOUDFLARE_ACCOUNT_ID }}",
            "CLOUDFLARE_API_TOKEN": "${{ secrets.CLOUDFLARE_API_TOKEN }}",
            "RECOVERY_AUTHORIZATION": "${{ inputs.recovery_authorization }}",
        },
        "recovery may receive only existing Cloudflare credentials and its authorization",
    )
    run = capture["run"]
    require(
        "actions/checkout" not in workflow_text,
        "evidence workflow may not add checkout",
    )
    require(
        "self-hosted" not in run and "self-hosted" not in str(recovery["runs-on"]),
        "evidence recovery may not use a self-hosted runner",
    )
    require(run.count("curl ") == 1, "exactly one Pages API request is allowed")
    require(run.count("--request GET") == 1, "the one request must explicitly be GET")
    require(
        not re.search(r"--request\s+(POST|PUT|PATCH|DELETE)", run), "write HTTP method"
    )
    require(
        run.count("https://api.cloudflare.com/") == 1, "one fixed Cloudflare endpoint"
    )
    require(
        "pages/projects/agent-harbor-webui/"
        'deployments?env=production&page=1&per_page=10"' in run,
        "fixed production project endpoint",
    )
    require(
        "https://developers.cloudflare.com/api/resources/pages/subresources/"
        "projects/subresources/deployments/methods/list/" in run,
        "bounded Pages query must retain its official API citation",
    )
    require(
        "Authorization: Bearer %s" in run and '--header "@${auth_header}"' in run,
        "authenticated request must use a protected header file",
    )
    require(
        "${{ secrets." not in run, "secrets must not be interpolated into the script"
    )
    require("set -x" not in run, "credentials must not be traced")
    require(not re.search(r"\b(sleep|retry)\b", run, re.IGNORECASE), "no retry masking")
    require(
        run.count("try ") == 1 and not re.search(r"\btry\s*\(?\s*select\b", run),
        "only the narrow timestamp conversion may suppress an expected shape error",
    )
    require(
        not re.search(
            r"^\s*(?:aws|gh|git|nix|npm|npx|tofu|terraform|wget|wrangler)\b",
            run,
            re.MULTILINE,
        ),
        "recovery may not invoke another network, cloud, or deploy command",
    )
    require(
        "continue-on-error" not in workflow_text and "|| true" not in run,
        "evidence failures cannot be ignored",
    )
    require("trap cleanup EXIT" in run, "raw evidence cleanup must be unconditional")
    require(
        'rm -f -- "$raw_response" "$matched_response" "$auth_header"' in run,
        "raw response, match, and auth header must be removed",
    )
    require(
        "$raw_response"
        not in "\n".join(
            str(value) for value in recovery["steps"][1].get("with", {}).values()
        ),
        "raw API response may not be uploaded",
    )
    require(
        '[[ "$CLOUDFLARE_ACCOUNT_ID" =~ ^[0-9a-f]{32}$ ]]' in run,
        "account ID must not control the request target",
    )
    require(
        "[[ \"$CLOUDFLARE_API_TOKEN\" != *$'\\r'* ]]" in run
        and "[[ \"$CLOUDFLARE_API_TOKEN\" != *$'\\n'* ]]" in run,
        "token must not inject a second header",
    )
    require("--connect-timeout 15" in run and "--max-time 60" in run, "bounded GET")
    require("--location" not in run and "--retry" not in run, "no redirect or retry")
    for validation in (
        f'test "$RECOVERY_AUTHORIZATION" = "{AUTHORIZATION}"',
        'test "$GITHUB_REPOSITORY" = "agent-harbor/agent-harbor"',
        'test "$GITHUB_WORKFLOW" = "Deploy sites"',
        'test "$GITHUB_EVENT_NAME" = "workflow_dispatch"',
        'test "$GITHUB_REF" = "refs/heads/main"',
        'test "$GITHUB_REF_NAME" = "main"',
        '[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]',
        '[[ "$GITHUB_RUN_ID" =~ ^[1-9][0-9]*$ ]]',
        '[[ "$GITHUB_RUN_ATTEMPT" =~ ^[1-9][0-9]*$ ]]',
    ):
        require(
            validation in run, f"recovery invocation validation missing: {validation}"
        )
    require_order(
        run,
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
            "curl --proto '=https'",
            "--request GET",
            ".success == true",
        ],
        "recovery validation/request",
    )

    ordered_capture = [
        ".success == true",
        '(.errors | type == "array" and length == 0)',
        '(.messages | type == "array")',
        '(.result | type == "array")',
        '(.result_info | type == "object")',
        ".result_info.page == 1",
        ".result_info.per_page == 10",
        '(.result_info.count | type == "number")',
        "(.result_info.count | floor) == .result_info.count",
        ".result_info.count >= 1",
        ".result_info.count <= 10",
        ".result_info.count == (.result | length)",
        '(.result_info | has("total_count")) == false',
        '(.result_info.total_count | type == "number")',
        "(.result_info.total_count | floor) == .result_info.total_count",
        ".result_info.total_count >= .result_info.count",
        '(.result_info | has("total_pages")) == false',
        '(.result_info.total_pages | type == "number")',
        "(.result_info.total_pages | floor) == .result_info.total_pages",
        ".result_info.total_pages >= 1",
        "def timestamp:",
        'if type != "string" then null',
        'elif (test("^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\\\\.[0-9]+)?Z$") | not) then null',
        'else (try (sub("\\\\.[0-9]+Z$"; "Z") | fromdateiso8601) catch null)',
        "end;",
        "(.created_on | timestamp) as $created_on",
        "(.modified_on | timestamp) as $modified_on",
        "(.latest_stage.started_on | timestamp) as $stage_started_on",
        "(.latest_stage.ended_on | timestamp) as $stage_ended_on",
        '.project_name == "agent-harbor-webui"',
        '.environment == "production"',
        '.deployment_trigger.metadata.branch == "main"',
        '.deployment_trigger.metadata.commit_hash == "f0e8adc90262ffea87f5b1e27321dede2f42d5c6"',
        '.url == "https://3431b4d9.agent-harbor-webui.pages.dev"',
        '($created_on | type == "number")',
        '$created_on >= ("2026-08-27T11:43:32Z" | timestamp)',
        '$created_on <= ("2026-08-27T11:45:37Z" | timestamp)',
        '($modified_on | type == "number")',
        '$modified_on >= ("2026-08-27T11:43:32Z" | timestamp)',
        '$modified_on <= ("2026-08-27T11:45:37Z" | timestamp)',
        '.latest_stage.name == "deploy"',
        '.latest_stage.status == "success"',
        '($stage_started_on | type == "number")',
        '$stage_started_on >= ("2026-08-27T11:43:32Z" | timestamp)',
        '$stage_started_on <= ("2026-08-27T11:45:37Z" | timestamp)',
        '($stage_ended_on | type == "number")',
        '$stage_ended_on >= ("2026-08-27T11:43:32Z" | timestamp)',
        '$stage_ended_on <= ("2026-08-27T11:45:37Z" | timestamp)',
        'test "$(jq \'.matches | length\' "$matched_response")" -eq 1',
        'test("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")',
        'schema: "agent-harbor-production-webui-pages-deployment-evidence-v1"',
        'repository: "agent-harbor/agent-harbor"',
        'workflow: ".github/workflows/deploy-sites.yml"',
        'ref: "codex/mv03-compat-durable-drafts"',
        'head_sha: "f0e8adc90262ffea87f5b1e27321dede2f42d5c6"',
        "run_id: 33068640725",
        "run_attempt: 1",
        "deploy_job_id: 98504936089",
        'run_started_at: "2026-08-27T11:43:32Z"',
        'run_completed_at: "2026-08-27T11:45:37Z"',
        "prior_failed_recoveries:",
        "ordinal: 1",
        'repository: "agent-harbor/agent-harbor"',
        'workflow: ".github/workflows/deploy-sites.yml"',
        'event: "workflow_dispatch"',
        'ref: "main"',
        'head_sha: "658e663389fe1eec79d3d92840f618608190461f"',
        "run_id: 33122806575",
        "run_attempt: 1",
        "recovery_job_id: 98693646498",
        'conclusion: "failure"',
        'failure_fact: "HTTP-400"',
        "http_status: 400",
        "artifact_produced: false",
        'reject_invalid_manual_mode: "skipped"',
        'recover_production_webui_evidence: "failure"',
        'deploy_docs_site: "skipped"',
        'deploy_webui: "skipped"',
        'deploy_webui_storybook: "skipped"',
        'deploy_website: "skipped"',
        'record_production_webui_deployment_evidence: "skipped"',
        'comment_deployments: "skipped"',
        "ordinal: 2",
        'repository: "agent-harbor/agent-harbor"',
        'workflow: ".github/workflows/deploy-sites.yml"',
        'event: "workflow_dispatch"',
        'ref: "main"',
        'head_sha: "3ff288be8cb1139a1343e04b8013856bac87d05f"',
        "run_id: 33126663362",
        "run_attempt: 1",
        "recovery_job_id: 98706342915",
        'conclusion: "failure"',
        'failure_fact: "JQ-NULL-TIMESTAMP"',
        "api_response_received: true",
        'result_info_validation: "success"',
        'match_filter_validation: "failure"',
        "artifact_produced: false",
        'reject_invalid_manual_mode: "skipped"',
        'recover_production_webui_evidence: "failure"',
        'deploy_docs_site: "skipped"',
        'deploy_webui: "skipped"',
        'deploy_webui_storybook: "skipped"',
        'deploy_website: "skipped"',
        'record_production_webui_deployment_evidence: "skipped"',
        'comment_deployments: "skipped"',
        "recovery_invocation:",
        "ordinal: 3",
        "ref: env.GITHUB_REF",
        "ref_name: env.GITHUB_REF_NAME",
        "head_sha: env.GITHUB_SHA",
        "run_id: (env.GITHUB_RUN_ID | tonumber)",
        "run_attempt: (env.GITHUB_RUN_ATTEMPT | tonumber)",
        "query:",
        'env: "production"',
        "page: 1",
        "per_page: 10",
        "result_info:",
        "page: .result_info.page",
        "per_page: .result_info.per_page",
        "count: .result_info.count",
        '(if (.result_info | has("total_count")) then',
        "{total_count: .result_info.total_count}",
        '(if (.result_info | has("total_pages")) then',
        "{total_pages: .result_info.total_pages}",
        "target_matches_on_page: (.matches | length)",
        "deployment_id: .matches[0].id",
        "project_name: .matches[0].project_name",
        "environment: .matches[0].environment",
        "branch: .matches[0].deployment_trigger.metadata.branch",
        "commit_hash: .matches[0].deployment_trigger.metadata.commit_hash",
        "url: .matches[0].url",
        'sha256sum "$evidence_json"',
        "printf 'deployment-id=%s\\n'",
        "printf 'evidence-sha256=%s\\n'",
    ]
    require_order(run, ordered_capture, "recovery filter/canonicalization")

    recovered_upload = recovery["steps"][1]
    require(
        recovered_upload["uses"] == UPLOAD_ARTIFACT, "recovery upload must be pinned"
    )
    require(
        recovered_upload["with"]
        == {
            "name": (
                "production-webui-pages-evidence-deploy-run-33068640725-"
                "attempt-1-recovery-o3"
            ),
            "path": (
                "${{ steps.capture.outputs.evidence-json }}\n"
                "${{ steps.capture.outputs.evidence-sha256-file }}\n"
            ),
            "if-no-files-found": "error",
            "retention-days": "90",
        },
        "only canonical JSON and digest may be uploaded",
    )

    require(jobs["deploy-webui"]["if"] == DEPLOY_GUARD, "WebUI evidence skip guard")
    for job_name in ("deploy-docs-site", "deploy-webui-storybook", "deploy-website"):
        require(
            jobs[job_name]["if"] == NON_PRODUCTION_DEPLOY_GUARD,
            f"{job_name} evidence skip guard",
        )

    common_secrets = {
        "CLOUDFLARE_API_TOKEN": "${{ secrets.CLOUDFLARE_API_TOKEN }}",
        "CLOUDFLARE_ACCOUNT_ID": "${{ secrets.CLOUDFLARE_ACCOUNT_ID }}",
        "NEXT_PUBLIC_WORKER_URL": "${{ secrets.NEXT_PUBLIC_WORKER_URL }}",
        "NEXT_PUBLIC_API_KEY": "${{ secrets.NEXT_PUBLIC_API_KEY }}",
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

    comment = jobs["comment-deployments"]
    require(comment["runs-on"] == "ubuntu-latest", "PR comment runner changed")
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
            "CLOUDFLARE_API_TOKEN": {"required": "true"},
            "CLOUDFLARE_ACCOUNT_ID": {"required": "true"},
            "NEXT_PUBLIC_WORKER_URL": {"required": "true"},
            "NEXT_PUBLIC_API_KEY": {"required": "true"},
            "NEXT_PUBLIC_GA_ID": {"required": "false"},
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
        len(reusable_steps) == 5, "reusable deploy workflow gained an unexpected step"
    )
    require(
        reusable["jobs"]["deploy-site"]["runs-on"]
        == ["self-hosted", "nixos", "x86-64-v3", "bare-metal"],
        "deployment runner labels changed",
    )
    require(
        reusable_steps[0] == {"uses": "actions/checkout@v5"},
        "deployment checkout behavior or credential surface changed",
    )
    require(
        reusable_steps[1]
        == {
            "name": "Setup Nix",
            "uses": "metacraft-labs/nixos-modules/.github/setup-nix@main",
            "with": {
                "trusted-public-keys": "${{ vars.ATTIC_TRUSTED_PUBLIC_KEY }}",
                "substituters": "${{ vars.ATTIC_SUBSTITUTER }}",
                "devshell": "default",
            },
        },
        "current-main Attic setup contract changed",
    )
    deploy_step = next(
        step for step in reusable_steps if step.get("id") == "deploy-site"
    )
    require(deploy_step["uses"] == WRANGLER_ACTION, "Wrangler action must be immutable")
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
        "deployment_trigger": {
            "metadata": {
                "branch": "main",
                "commit_hash": HEAD_SHA,
            }
        },
        "latest_stage": {
            "name": "deploy",
            "status": "success",
            "started_on": "2026-08-27T11:45:10Z",
            "ended_on": "2026-08-27T11:45:30.500Z",
        },
        "raw_only_marker": "RAW_API_BODY_MUST_NEVER_LEAK",
    }
    for key, value in overrides.items():
        record[key] = value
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
        "result_info": result_info
        if result_info is not None
        else {
            "page": 1,
            "per_page": 10,
            "count": len(response_records),
            "total_count": len(response_records),
            "total_pages": 1,
        },
    }


def expected_recovery_evidence(response: dict[str, Any]) -> dict[str, Any]:
    record = next(
        candidate
        for candidate in response["result"]
        if isinstance(candidate, dict) and candidate.get("id") == DEPLOYMENT_ID
    )
    result_info = response["result_info"]
    sanitized_result_info = {
        "page": result_info["page"],
        "per_page": result_info["per_page"],
        "count": result_info["count"],
    }
    for optional_total in ("total_count", "total_pages"):
        if optional_total in result_info:
            sanitized_result_info[optional_total] = result_info[optional_total]
    return {
        "schema": "agent-harbor-production-webui-pages-deployment-evidence-v1",
        "github": {
            "repository": "agent-harbor/agent-harbor",
            "workflow": ".github/workflows/deploy-sites.yml",
            "event": "workflow_dispatch",
            "ref": "codex/mv03-compat-durable-drafts",
            "head_sha": HEAD_SHA,
            "production_webui": True,
            "run_id": 33068640725,
            "run_attempt": 1,
            "deploy_job_id": 98504936089,
            "run_started_at": "2026-08-27T11:43:32Z",
            "run_completed_at": "2026-08-27T11:45:37Z",
        },
        "prior_failed_recoveries": [
            {
                "ordinal": 1,
                "repository": "agent-harbor/agent-harbor",
                "workflow": ".github/workflows/deploy-sites.yml",
                "event": "workflow_dispatch",
                "ref": "main",
                "head_sha": "658e663389fe1eec79d3d92840f618608190461f",
                "run_id": 33122806575,
                "run_attempt": 1,
                "recovery_job_id": 98693646498,
                "conclusion": "failure",
                "failure_fact": "HTTP-400",
                "http_status": 400,
                "artifact_produced": False,
                "jobs": {
                    "reject_invalid_manual_mode": "skipped",
                    "recover_production_webui_evidence": "failure",
                    "deploy_docs_site": "skipped",
                    "deploy_webui": "skipped",
                    "deploy_webui_storybook": "skipped",
                    "deploy_website": "skipped",
                    "record_production_webui_deployment_evidence": "skipped",
                    "comment_deployments": "skipped",
                },
            },
            {
                "ordinal": 2,
                "repository": "agent-harbor/agent-harbor",
                "workflow": ".github/workflows/deploy-sites.yml",
                "event": "workflow_dispatch",
                "ref": "main",
                "head_sha": "3ff288be8cb1139a1343e04b8013856bac87d05f",
                "run_id": 33126663362,
                "run_attempt": 1,
                "recovery_job_id": 98706342915,
                "conclusion": "failure",
                "failure_fact": "JQ-NULL-TIMESTAMP",
                "api_response_received": True,
                "result_info_validation": "success",
                "match_filter_validation": "failure",
                "artifact_produced": False,
                "jobs": {
                    "reject_invalid_manual_mode": "skipped",
                    "recover_production_webui_evidence": "failure",
                    "deploy_docs_site": "skipped",
                    "deploy_webui": "skipped",
                    "deploy_webui_storybook": "skipped",
                    "deploy_website": "skipped",
                    "record_production_webui_deployment_evidence": "skipped",
                    "comment_deployments": "skipped",
                },
            },
        ],
        "recovery_invocation": {
            "ordinal": 3,
            "repository": "agent-harbor/agent-harbor",
            "workflow": ".github/workflows/deploy-sites.yml",
            "event": "workflow_dispatch",
            "ref": "refs/heads/main",
            "ref_name": "main",
            "head_sha": RECOVERY_SHA,
            "run_id": 33071000000,
            "run_attempt": 1,
        },
        "cloudflare": {
            "query": {"env": "production", "page": 1, "per_page": 10},
            "result_info": sanitized_result_info,
            "target_matches_on_page": 1,
            "deployment_id": record["id"],
            "project_name": record["project_name"],
            "environment": record["environment"],
            "branch": record["deployment_trigger"]["metadata"]["branch"],
            "commit_hash": record["deployment_trigger"]["metadata"]["commit_hash"],
            "url": record["url"],
            "created_on": record["created_on"],
            "modified_on": record["modified_on"],
            "latest_stage": {
                "name": record["latest_stage"]["name"],
                "status": record["latest_stage"]["status"],
                "started_on": record["latest_stage"]["started_on"],
                "ended_on": record["latest_stage"]["ended_on"],
            },
        },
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
        "RAW_API_BODY_MUST_NEVER_LEAK",
        "Authorization: Bearer",
    ):
        diagnostic = diagnostic.replace(sensitive, "[REDACTED]")
    return diagnostic


def assert_no_sensitive_retention(
    *,
    case_name: str,
    result: subprocess.CompletedProcess[str],
    runner_temp: Path,
    github_output: Path,
    github_summary: Path,
    curl_log: Path,
) -> None:
    retained = [
        *runner_temp.glob("agent-harbor-pages-response.*.json"),
        *runner_temp.glob("agent-harbor-pages-match.*.json"),
        *runner_temp.glob("agent-harbor-pages-auth.*.header"),
    ]
    require(not retained, f"{case_name}: raw/auth temporary file retained: {retained}")
    observable = b"\n".join(
        (
            result.stdout.encode(),
            result.stderr.encode(),
            read_optional(github_output),
            read_optional(github_summary),
            read_optional(curl_log),
            read_optional(
                runner_temp / "agent-harbor-production-webui-pages-evidence.json"
            ),
            read_optional(
                runner_temp / "agent-harbor-production-webui-pages-evidence.json.sha256"
            ),
        )
    )
    for forbidden in (
        API_TOKEN.encode(),
        b"RAW_API_BODY_MUST_NEVER_LEAK",
        b"Authorization: Bearer",
    ):
        require(
            forbidden not in observable, f"{case_name}: sensitive raw/auth data leaked"
        )


def run_recovery_case(
    shell_block: str,
    case_name: str,
    response: dict[str, Any],
    *,
    succeeds: bool,
    curl_exit: int = 0,
    env_overrides: dict[str, str] | None = None,
    expected_gets: int = 1,
) -> None:
    with tempfile.TemporaryDirectory(prefix=f"ah-pages-recovery-{case_name}-") as tmp:
        root = Path(tmp)
        runner_temp = root / "runner-temp"
        runner_temp.mkdir()
        fake_bin = fake_command_directory(root)
        response_path = root / "api-response.json"
        response_path.write_text(json.dumps(response, separators=(",", ":")))
        github_output = root / "github-output"
        github_summary = root / "github-summary"
        curl_log = root / "curl-log"
        forbidden_log = root / "forbidden-commands"
        env = os.environ.copy()
        env.update(
            {
                "PATH": f"{fake_bin}{os.pathsep}{env['PATH']}",
                "RUNNER_TEMP": str(runner_temp),
                "GITHUB_OUTPUT": str(github_output),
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
            f"{case_name}: unexpected exit; {safe_process_diagnostics(result)}",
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
        assert_no_sensitive_retention(
            case_name=case_name,
            result=result,
            runner_temp=runner_temp,
            github_output=github_output,
            github_summary=github_summary,
            curl_log=curl_log,
        )

        evidence_path = (
            runner_temp / "agent-harbor-production-webui-pages-evidence.json"
        )
        digest_path = Path(f"{evidence_path}.sha256")
        if succeeds:
            expected_bytes = canonical_json(expected_recovery_evidence(response))
            require(
                evidence_path.read_bytes() == expected_bytes,
                f"{case_name}: noncanonical JSON",
            )
            digest = hashlib.sha256(expected_bytes).hexdigest()
            require(
                digest_path.read_text() == f"{digest}  {evidence_path.name}\n",
                f"{case_name}: digest file mismatch",
            )
            outputs = github_output.read_text().splitlines()
            require(
                outputs
                == [
                    f"deployment-id={DEPLOYMENT_ID}",
                    f"evidence-sha256={digest}",
                    f"evidence-json={evidence_path}",
                    f"evidence-sha256-file={digest_path}",
                ],
                f"{case_name}: unsafe or missing GitHub outputs",
            )
        else:
            require(
                not evidence_path.exists(),
                f"{case_name}: failed recovery retained evidence",
            )
            require(
                not digest_path.exists(),
                f"{case_name}: failed recovery retained digest",
            )


def recovery_dynamic_suite(workflow_text: str) -> tuple[int, int]:
    workflow = load_workflow(workflow_text, "deploy-sites dynamic")
    shell_block = workflow["jobs"]["recover-production-webui-evidence"]["steps"][0][
        "run"
    ]
    positive_count = 0
    run_recovery_case(
        shell_block,
        "positive-filtered-totals",
        api_response(
            result_info={
                "page": 1,
                "per_page": 10,
                "count": 1,
                "total_count": 21,
                "total_pages": 1,
            }
        ),
        succeeds=True,
    )
    positive_count += 1
    run_recovery_case(
        shell_block,
        "positive-optional-totals-absent",
        api_response(result_info={"page": 1, "per_page": 10, "count": 1}),
        succeeds=True,
    )
    positive_count += 1

    def timestamp_shape_record(value: Any, *, record_id: str) -> dict[str, Any]:
        record = deployment_record(id=record_id)
        for path in timestamp_fields.values():
            target: Any = record
            for component in path[:-1]:
                target = target[component]
            target[path[-1]] = value
        return record

    timestamp_fields = {
        "created": ("created_on",),
        "modified": ("modified_on",),
        "stage-started": ("latest_stage", "started_on"),
        "stage-ended": ("latest_stage", "ended_on"),
    }
    for shape_name, value in (
        ("null", None),
        ("number", 1787831100),
        ("boolean", False),
        ("object", {"timestamp": "2026-08-27T11:45:09Z"}),
        ("array", ["2026-08-27T11:45:09Z"]),
        ("malformed", "not-a-timestamp"),
        ("invalid-calendar", "2026-99-99T99:99:99Z"),
    ):
        timestamp_decoys = [
            timestamp_shape_record(value, record_id=f"decoy-{shape_name}-before"),
            deployment_record(),
            timestamp_shape_record(value, record_id=f"decoy-{shape_name}-after"),
        ]
        run_recovery_case(
            shell_block,
            f"positive-{shape_name}-timestamp-decoys-before-and-after",
            api_response(timestamp_decoys),
            succeeds=True,
        )
        positive_count += 1

    run_recovery_case(
        shell_block,
        "positive-null-nested-decoys-before-and-after",
        api_response(
            [
                deployment_record(
                    id="decoy-null-latest-stage-before", latest_stage=None
                ),
                deployment_record(
                    id="decoy-null-deployment-trigger-before", deployment_trigger=None
                ),
                deployment_record(),
                deployment_record(
                    id="decoy-null-deployment-trigger-after", deployment_trigger=None
                ),
                deployment_record(
                    id="decoy-null-latest-stage-after", latest_stage=None
                ),
            ]
        ),
        succeeds=True,
    )
    positive_count += 1

    negative_responses: list[tuple[str, dict[str, Any]]] = []

    def altered(name: str, path: tuple[str, ...], value: Any) -> None:
        response = api_response()
        target: Any = response["result"][0]
        for component in path[:-1]:
            target = target[component]
        target[path[-1]] = value
        negative_responses.append((name, response))

    def missing(name: str, path: tuple[str, ...]) -> None:
        response = api_response()
        target: Any = response["result"][0]
        for component in path[:-1]:
            target = target[component]
        del target[path[-1]]
        negative_responses.append((name, response))

    negative_responses.extend(
        (
            (
                "api-failure",
                {
                    "success": False,
                    "errors": [{"code": 1000}],
                    "messages": [],
                    "result": [],
                },
            ),
            (
                "result-not-array",
                {"success": True, "errors": [], "messages": [], "result": {}},
            ),
            (
                "errors-not-empty",
                {"success": True, "errors": [{}], "messages": [], "result": []},
            ),
            (
                "messages-not-array",
                api_response() | {"messages": {}},
            ),
            (
                "missing-result-info",
                {
                    "success": True,
                    "errors": [],
                    "messages": [],
                    "result": [deployment_record()],
                },
            ),
            (
                "result-info-not-object",
                api_response(result_info=[]),
            ),
            (
                "missing-result-count",
                api_response(result_info={"page": 1, "per_page": 10}),
            ),
            (
                "wrong-result-page",
                api_response(
                    result_info={
                        "page": 2,
                        "per_page": 10,
                        "count": 1,
                        "total_count": 11,
                        "total_pages": 2,
                    }
                ),
            ),
            (
                "wrong-result-per-page",
                api_response(
                    result_info={
                        "page": 1,
                        "per_page": 25,
                        "count": 1,
                        "total_count": 1,
                        "total_pages": 1,
                    }
                ),
            ),
            (
                "result-count-mismatch",
                api_response(
                    result_info={
                        "page": 1,
                        "per_page": 10,
                        "count": 2,
                        "total_count": 2,
                        "total_pages": 1,
                    }
                ),
            ),
            (
                "result-count-fractional",
                api_response(
                    result_info={
                        "page": 1,
                        "per_page": 10,
                        "count": 1.5,
                        "total_count": 2,
                        "total_pages": 1,
                    }
                ),
            ),
            (
                "result-total-count-too-small",
                api_response(
                    result_info={
                        "page": 1,
                        "per_page": 10,
                        "count": 1,
                        "total_count": 0,
                        "total_pages": 0,
                    }
                ),
            ),
            (
                "result-total-count-fractional",
                api_response(
                    result_info={
                        "page": 1,
                        "per_page": 10,
                        "count": 1,
                        "total_count": 1.5,
                        "total_pages": 1,
                    }
                ),
            ),
            (
                "result-total-count-not-number",
                api_response(
                    result_info={
                        "page": 1,
                        "per_page": 10,
                        "count": 1,
                        "total_count": "1",
                        "total_pages": 1,
                    }
                ),
            ),
            (
                "result-total-pages-not-number",
                api_response(
                    result_info={
                        "page": 1,
                        "per_page": 10,
                        "count": 1,
                        "total_count": 1,
                        "total_pages": "1",
                    }
                ),
            ),
            (
                "result-total-pages-fractional",
                api_response(
                    result_info={
                        "page": 1,
                        "per_page": 10,
                        "count": 1,
                        "total_count": 1,
                        "total_pages": 1.5,
                    }
                ),
            ),
            (
                "result-total-pages-zero",
                api_response(
                    result_info={
                        "page": 1,
                        "per_page": 10,
                        "count": 1,
                        "total_count": 1,
                        "total_pages": 0,
                    }
                ),
            ),
            (
                "zero-exact-matches",
                api_response([deployment_record(project_name="other")]),
            ),
            (
                "two-exact-matches",
                api_response([deployment_record(), deployment_record()]),
            ),
            (
                "numeric-latest-stage-schema-error",
                api_response(
                    [
                        deployment_record(id="schema-error", latest_stage=1),
                        deployment_record(),
                    ]
                ),
            ),
            (
                "numeric-deployment-trigger-schema-error",
                api_response(
                    [
                        deployment_record(id="schema-error", deployment_trigger=1),
                        deployment_record(),
                    ]
                ),
            ),
        )
    )
    altered("wrong-project", ("project_name",), "agent-harbor")
    altered("wrong-environment", ("environment",), "preview")
    altered("wrong-branch", ("deployment_trigger", "metadata", "branch"), "dev")
    altered("wrong-commit", ("deployment_trigger", "metadata", "commit_hash"), "0" * 40)
    altered("wrong-url", ("url",), "https://other.agent-harbor-webui.pages.dev")
    altered("wrong-stage-name", ("latest_stage", "name"), "build")
    altered("wrong-stage-status", ("latest_stage", "status"), "failure")
    altered("null-target-latest-stage", ("latest_stage",), None)
    altered("null-target-deployment-trigger", ("deployment_trigger",), None)
    for field_name, path in timestamp_fields.items():
        missing(f"{field_name}-missing", path)
        for shape_name, value in (
            ("null", None),
            ("number", 1787831100),
            ("boolean", False),
            ("object", {"timestamp": "2026-08-27T11:45:09Z"}),
            ("array", ["2026-08-27T11:45:09Z"]),
            ("malformed", "not-a-timestamp"),
            ("invalid-calendar", "2026-99-99T99:99:99Z"),
            ("before-run", "2026-08-27T11:43:31Z"),
            ("after-run", "2026-08-27T11:45:38Z"),
        ):
            altered(f"{field_name}-{shape_name}", path, value)
    altered("invalid-uuid", ("id",), "6ba1b8b7")

    for name, response in negative_responses:
        run_recovery_case(shell_block, name, response, succeeds=False)
    run_recovery_case(
        shell_block,
        "http-failure",
        api_response(),
        succeeds=False,
        curl_exit=22,
    )
    invalid_invocations = (
        ("empty-recovery-authorization", {"RECOVERY_AUTHORIZATION": ""}),
        (
            "consumed-ordinal-1-authorization",
            {"RECOVERY_AUTHORIZATION": ORDINAL_1_AUTHORIZATION},
        ),
        (
            "consumed-ordinal-2-authorization",
            {"RECOVERY_AUTHORIZATION": ORDINAL_2_AUTHORIZATION},
        ),
        (
            "malformed-ordinal-3-authorization",
            {"RECOVERY_AUTHORIZATION": f"{AUTHORIZATION}-MALFORMED"},
        ),
        ("wrong-recovery-repository", {"GITHUB_REPOSITORY": "attacker/fork"}),
        ("wrong-recovery-workflow", {"GITHUB_WORKFLOW": "Other"}),
        ("wrong-recovery-event", {"GITHUB_EVENT_NAME": "pull_request"}),
        (
            "tag-named-main-recovery-ref",
            {"GITHUB_REF": "refs/tags/main", "GITHUB_REF_NAME": "main"},
        ),
        (
            "wrong-heads-recovery-ref",
            {"GITHUB_REF": "refs/heads/dev", "GITHUB_REF_NAME": "dev"},
        ),
        ("wrong-recovery-ref-name", {"GITHUB_REF_NAME": "dev"}),
        ("invalid-recovery-sha", {"GITHUB_SHA": "abc"}),
        ("zero-recovery-run", {"GITHUB_RUN_ID": "0"}),
        ("zero-recovery-attempt", {"GITHUB_RUN_ATTEMPT": "0"}),
    )
    for name, overrides in invalid_invocations:
        run_recovery_case(
            shell_block,
            name,
            api_response(),
            succeeds=False,
            env_overrides=overrides,
            expected_gets=0,
        )
    return positive_count, len(negative_responses) + 1 + len(invalid_invocations)


def recovery_shell_mutation_suite(workflow_text: str) -> int:
    """Execute weakened recovery shells and prove the dynamic oracle rejects them."""

    shell_block = load_workflow(workflow_text, "deploy-sites shell mutations")["jobs"][
        "recover-production-webui-evidence"
    ]["steps"][0]["run"]
    exact_match_validation = (
        'test "$(jq \'.matches | length\' "$matched_response")" -eq 1'
    )
    reordered_exact_match_shell = replace_once(
        shell_block, f"{exact_match_validation}\n", ""
    )
    reordered_exact_match_shell = replace_once(
        reordered_exact_match_shell,
        '\' "$matched_response" >"$evidence_json"\n',
        f'\' "$matched_response" >"$evidence_json"\n{exact_match_validation}\n',
    )
    full_ref_validation = 'test "$GITHUB_REF" = "refs/heads/main"'
    reordered_full_ref_shell = replace_once(shell_block, f"{full_ref_validation}\n", "")
    recovery_url_line = (
        '"https://api.cloudflare.com/client/v4/accounts/'
        "${CLOUDFLARE_ACCOUNT_ID}/pages/projects/agent-harbor-webui/"
        'deployments?env=production&page=1&per_page=10"\n'
    )
    reordered_full_ref_shell = replace_once(
        reordered_full_ref_shell,
        recovery_url_line,
        f"{recovery_url_line}{full_ref_validation}\n",
    )
    timestamp_decoy_response = api_response(
        [
            deployment_record(id="decoy-null", created_on=None),
            deployment_record(
                id="decoy-invalid-calendar", modified_on="2026-99-99T99:99:99Z"
            ),
            deployment_record(),
            deployment_record(
                id="decoy-object-stage",
                latest_stage={
                    "name": "deploy",
                    "status": "success",
                    "started_on": {"timestamp": "2026-08-27T11:45:10Z"},
                    "ended_on": "2026-08-27T11:45:30Z",
                },
            ),
        ]
    )
    mutations: list[tuple[str, str, dict[str, Any], dict[str, Any]]] = [
        (
            "consumed-ordinal-1-authorization",
            replace_once(
                shell_block,
                f'test "$RECOVERY_AUTHORIZATION" = "{AUTHORIZATION}"',
                f'test "$RECOVERY_AUTHORIZATION" = "{ORDINAL_1_AUTHORIZATION}"',
            ),
            api_response(),
            {
                "succeeds": False,
                "env_overrides": {"RECOVERY_AUTHORIZATION": ORDINAL_1_AUTHORIZATION},
                "expected_gets": 0,
            },
        ),
        (
            "consumed-ordinal-2-authorization",
            replace_once(
                shell_block,
                f'test "$RECOVERY_AUTHORIZATION" = "{AUTHORIZATION}"',
                f'test "$RECOVERY_AUTHORIZATION" = "{ORDINAL_2_AUTHORIZATION}"',
            ),
            api_response(),
            {
                "succeeds": False,
                "env_overrides": {"RECOVERY_AUTHORIZATION": ORDINAL_2_AUTHORIZATION},
                "expected_gets": 0,
            },
        ),
        (
            "full-ref-check-removed",
            replace_once(shell_block, f"{full_ref_validation}\n", ""),
            api_response(),
            {
                "succeeds": False,
                "env_overrides": {
                    "GITHUB_REF": "refs/tags/main",
                    "GITHUB_REF_NAME": "main",
                },
                "expected_gets": 0,
            },
        ),
        (
            "full-ref-check-weakened",
            replace_once(
                shell_block,
                full_ref_validation,
                '[[ "$GITHUB_REF" == refs/*/main ]]',
            ),
            api_response(),
            {
                "succeeds": False,
                "env_overrides": {
                    "GITHUB_REF": "refs/tags/main",
                    "GITHUB_REF_NAME": "main",
                },
                "expected_gets": 0,
            },
        ),
        (
            "full-ref-check-reordered-after-request",
            reordered_full_ref_shell,
            api_response(),
            {
                "succeeds": False,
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
                shell_block,
                "deployments?env=production&page=1&per_page=10",
                "deployments?env=production&page=2&per_page=10",
            ),
            api_response(),
            {"succeeds": True},
        ),
        (
            "query-page-size",
            replace_once(
                shell_block,
                "deployments?env=production&page=1&per_page=10",
                "deployments?env=production&page=1&per_page=100",
            ),
            api_response(),
            {"succeeds": True},
        ),
        (
            "result-info-page",
            replace_once(
                shell_block,
                ".result_info.page == 1",
                ".result_info.page >= 1",
            ),
            api_response(
                result_info={
                    "page": 2,
                    "per_page": 10,
                    "count": 1,
                    "total_count": 11,
                    "total_pages": 2,
                }
            ),
            {"succeeds": False},
        ),
        (
            "result-info-per-page",
            replace_once(
                shell_block,
                ".result_info.per_page == 10",
                ".result_info.per_page >= 1",
            ),
            api_response(
                result_info={
                    "page": 1,
                    "per_page": 25,
                    "count": 1,
                    "total_count": 1,
                    "total_pages": 1,
                }
            ),
            {"succeeds": False},
        ),
        (
            "result-info-count",
            replace_once(
                shell_block,
                ".result_info.count == (.result | length)",
                ".result_info.count >= (.result | length)",
            ),
            api_response(
                result_info={
                    "page": 1,
                    "per_page": 10,
                    "count": 2,
                    "total_count": 2,
                    "total_pages": 1,
                }
            ),
            {"succeeds": False},
        ),
        (
            "ordinal-2-failed-run-provenance",
            replace_once(
                shell_block,
                "      run_id: 33126663362",
                "      run_id: 33126663363",
            ),
            api_response(),
            {"succeeds": True},
        ),
        (
            "failed-recoveries-provenance-removal",
            replace_once(
                shell_block,
                "    prior_failed_recoveries: [",
                "    unrelated_failed_recoveries: [",
            ),
            api_response(),
            {"succeeds": True},
        ),
        (
            "ordinal-1-failed-run-provenance-http-status",
            replace_once(
                shell_block,
                "      http_status: 400",
                "      http_status: 200",
            ),
            api_response(),
            {"succeeds": True},
        ),
        (
            "ordinal-2-failed-run-provenance-job",
            replace_once(
                shell_block,
                "      recovery_job_id: 98706342915",
                "      recovery_job_id: 98706342916",
            ),
            api_response(),
            {"succeeds": True},
        ),
        (
            "ordinal-2-failed-run-provenance-fact",
            replace_once(
                shell_block,
                '      failure_fact: "JQ-NULL-TIMESTAMP"',
                '      failure_fact: "UNVERIFIED"',
            ),
            api_response(),
            {"succeeds": True},
        ),
        (
            "ordinal-2-match-filter-outcome",
            replace_once(
                shell_block,
                '      match_filter_validation: "failure"',
                '      match_filter_validation: "success"',
            ),
            api_response(),
            {"succeeds": True},
        ),
        (
            "timestamp-type-guard-removed",
            replace_once(
                shell_block,
                '    if type != "string" then null',
                "    if false then null",
            ),
            timestamp_decoy_response,
            {"succeeds": True},
        ),
        (
            "timestamp-type-guard-weakened",
            replace_once(
                shell_block,
                '    if type != "string" then null',
                '    if type != "string" then .',
            ),
            api_response([deployment_record(created_on=1787831109)]),
            {"succeeds": False},
        ),
        (
            "timestamp-conversion-catch-removed",
            replace_once(
                shell_block,
                '    else (try (sub("\\\\.[0-9]+Z$"; "Z") | fromdateiso8601) catch null)',
                '    else (sub("\\\\.[0-9]+Z$"; "Z") | fromdateiso8601)',
            ),
            timestamp_decoy_response,
            {"succeeds": True},
        ),
        (
            "exact-match-validation-reordered-after-evidence",
            reordered_exact_match_shell,
            api_response([deployment_record(), deployment_record()]),
            {"succeeds": False},
        ),
        (
            "retry",
            replace_once(
                shell_block,
                "  --request GET \\\n",
                "  --retry 3 \\\n  --request GET \\\n",
            ),
            api_response(),
            {"succeeds": True},
        ),
        (
            "redirect",
            replace_once(
                shell_block,
                "  --request GET \\\n",
                "  --location \\\n  --request GET \\\n",
            ),
            api_response(),
            {"succeeds": True},
        ),
        (
            "sleep",
            replace_once(
                shell_block,
                "curl --proto '=https'",
                "sleep 1\ncurl --proto '=https'",
            ),
            api_response(),
            {"succeeds": True},
        ),
        (
            "deploy-command",
            replace_once(
                shell_block,
                "curl --proto '=https'",
                "wrangler pages deploy forbidden\ncurl --proto '=https'",
            ),
            api_response(),
            {"succeeds": True},
        ),
    ]

    rejected = 0
    for name, mutated_shell, response, case_options in mutations:
        try:
            run_recovery_case(
                mutated_shell,
                f"shell-mutation-{name}",
                response,
                **case_options,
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

    def reusable_mutation(name: str, old: str, new: str) -> None:
        mutations.append((name, workflow_text, replace_once(reusable_text, old, new)))

    workflow_mutation(
        "accept-both-modes", "          !inputs.production_webui &&\n", ""
    )
    workflow_mutation(
        "recover-from-non-main-ref", "          github.ref_name == 'main' &&\n", ""
    )
    workflow_mutation(
        "admit-recovery-from-tag-named-main",
        "          github.ref == 'refs/heads/main' &&\n",
        "",
    )
    workflow_mutation(
        "weaken-recovery-full-ref-admission",
        "          github.ref == 'refs/heads/main' &&",
        "          github.ref_name == 'main' &&",
    )
    workflow_mutation(
        "do-not-reject-nonexact-recovery-ref",
        "           (inputs.recover_production_webui_evidence && "
        "github.ref != 'refs/heads/main') ||\n",
        "",
    )
    workflow_mutation("weaken-authorization", f"== '{AUTHORIZATION}'", "!= ''")
    workflow_mutation(
        "reuse-consumed-ordinal-1-authorization",
        f"inputs.recovery_authorization == '{AUTHORIZATION}'",
        f"inputs.recovery_authorization == '{ORDINAL_1_AUTHORIZATION}'",
    )
    workflow_mutation(
        "reuse-consumed-ordinal-2-authorization",
        f"inputs.recovery_authorization == '{AUTHORIZATION}'",
        f"inputs.recovery_authorization == '{ORDINAL_2_AUTHORIZATION}'",
    )
    workflow_mutation(
        "remove-shell-authorization-defense",
        f'          test "$RECOVERY_AUTHORIZATION" = "{AUTHORIZATION}"',
        '          test -n "$RECOVERY_AUTHORIZATION"',
    )
    workflow_mutation(
        "remove-invalid-mode-failure", "          exit 1", "          exit 0"
    )
    webui_guard_source = (
        "  deploy-webui:\n"
        "    name: Deploy WebUI\n"
        "    if: >-\n"
        "      ${{ github.event_name != 'workflow_dispatch' ||\n"
        "          (!inputs.recover_production_webui_evidence &&\n"
        "           inputs.recovery_authorization == '') }}"
    )
    workflow_mutation(
        "evidence-does-not-skip-webui",
        webui_guard_source,
        "  deploy-webui:\n    name: Deploy WebUI\n    if: ${{ true }}",
    )
    for name, job_name, display_name in (
        ("evidence-does-not-skip-docs", "deploy-docs-site", "Deploy Docs site"),
        (
            "evidence-does-not-skip-storybook",
            "deploy-webui-storybook",
            "Deploy WebUI Storybook",
        ),
        ("evidence-does-not-skip-website", "deploy-website", "Deploy Website"),
    ):
        guarded_job = (
            f"  {job_name}:\n"
            f"    name: {display_name}\n"
            "    if: >-\n"
            "      ${{ github.event_name != 'workflow_dispatch' ||\n"
            "          (!inputs.production_webui &&\n"
            "           !inputs.recover_production_webui_evidence &&\n"
            "           inputs.recovery_authorization == '') }}"
        )
        weakened_job = (
            f"  {job_name}:\n    name: {display_name}\n    if: ${{{{ true }}}}"
        )
        workflow_mutation(name, guarded_job, weakened_job)
    workflow_mutation(
        "weaken-production-build",
        "inputs.production_webui && 'just webui-build-csr'",
        "inputs.production_webui && 'just webui-build'",
    )
    workflow_mutation(
        "weaken-production-dist",
        "inputs.production_webui && 'webui/app/dist/client'",
        "inputs.production_webui && 'webui/app/dist'",
    )
    workflow_mutation(
        "remove-production-pages-branch",
        "deployment_branch: ${{ inputs.production_webui && 'main' || '' }}",
        "deployment_branch: ''",
    )
    workflow_mutation("post-request", "--request GET", "--request POST")
    workflow_mutation(
        "multiple-network-calls",
        "          curl --proto",
        "          curl --version\n          curl --proto",
    )
    workflow_mutation(
        "arbitrary-account-path",
        '          [[ "$CLOUDFLARE_ACCOUNT_ID" =~ ^[0-9a-f]{32}$ ]]',
        '          test -n "$CLOUDFLARE_ACCOUNT_ID"',
    )
    workflow_mutation(
        "header-newline-injection",
        "          [[ \"$CLOUDFLARE_API_TOKEN\" != *$'\\n'* ]]",
        "          true # token newlines allowed",
    )
    workflow_mutation(
        "unbounded-request",
        "            --max-time 60 \\\n",
        "",
    )
    workflow_mutation(
        "follow-redirects",
        "            --request GET \\\n",
        "            --location \\\n            --request GET \\\n",
    )
    workflow_mutation(
        "preview-query",
        "deployments?env=production&page=1&per_page=10",
        "deployments?env=preview&page=1&per_page=10",
    )
    workflow_mutation(
        "wrong-result-page-query",
        "deployments?env=production&page=1&per_page=10",
        "deployments?env=production&page=2&per_page=10",
    )
    workflow_mutation(
        "unsupported-result-page-size",
        "deployments?env=production&page=1&per_page=10",
        "deployments?env=production&page=1&per_page=100",
    )
    workflow_mutation(
        "unbounded-result-page",
        "deployments?env=production&page=1&per_page=10",
        "deployments?env=production",
    )
    workflow_mutation(
        "broaden-project", 'project_name == "agent-harbor-webui"', 'project_name != ""'
    )
    workflow_mutation(
        "broaden-environment", '.environment == "production"', '.environment != ""'
    )
    workflow_mutation(
        "broaden-branch",
        '.deployment_trigger.metadata.branch == "main"',
        '.deployment_trigger.metadata.branch != ""',
    )
    workflow_mutation(
        "broaden-commit",
        '.deployment_trigger.metadata.commit_hash == "f0e8adc90262ffea87f5b1e27321dede2f42d5c6"',
        '.deployment_trigger.metadata.commit_hash != ""',
    )
    workflow_mutation(
        "broaden-url",
        '.url == "https://3431b4d9.agent-harbor-webui.pages.dev"',
        '.url != ""',
    )
    workflow_mutation(
        "remove-start-bound",
        '$created_on >= ("2026-08-27T11:43:32Z" | timestamp)',
        "true",
    )
    workflow_mutation(
        "remove-end-bound",
        '$created_on <= ("2026-08-27T11:45:37Z" | timestamp)',
        "true",
    )
    workflow_mutation(
        "remove-timestamp-type-guard",
        '              if type != "string" then null\n',
        "",
    )
    workflow_mutation(
        "weaken-timestamp-type-guard",
        '              if type != "string" then null',
        '              if type != "string" then .',
    )
    workflow_mutation(
        "remove-timestamp-shape-guard",
        '              elif (test("^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\\\\.[0-9]+)?Z$") | not) then null\n',
        "",
    )
    workflow_mutation(
        "broaden-timestamp-shape-guard",
        'test("^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\\\\.[0-9]+)?Z$")',
        'test("Z$")',
    )
    workflow_mutation(
        "remove-narrow-timestamp-conversion-catch",
        'else (try (sub("\\\\.[0-9]+Z$"; "Z") | fromdateiso8601) catch null)',
        'else (sub("\\\\.[0-9]+Z$"; "Z") | fromdateiso8601)',
    )
    workflow_mutation(
        "broad-selector-error-catch",
        "              matches: [.result[] | select(\n",
        "              matches: [.result[] | try select(\n",
    )
    workflow_mutation(
        "remove-complete-timestamp-guard",
        "            def timestamp:\n"
        '              if type != "string" then null\n'
        '              elif (test("^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\\\\.[0-9]+)?Z$") | not) then null\n'
        '              else (try (sub("\\\\.[0-9]+Z$"; "Z") | fromdateiso8601) catch null)\n'
        "              end;\n",
        "",
    )
    timestamp_guard = (
        "            def timestamp:\n"
        '              if type != "string" then null\n'
        '              elif (test("^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\\\\.[0-9]+)?Z$") | not) then null\n'
        '              else (try (sub("\\\\.[0-9]+Z$"; "Z") | fromdateiso8601) catch null)\n'
        "              end;\n"
    )
    reordered_timestamp_guard = replace_once(workflow_text, timestamp_guard, "")
    reordered_timestamp_guard = replace_once(
        reordered_timestamp_guard,
        '                .url == "https://3431b4d9.agent-harbor-webui.pages.dev" and\n',
        '                .url == "https://3431b4d9.agent-harbor-webui.pages.dev" and\n'
        + timestamp_guard,
    )
    mutations.append(
        (
            "reorder-timestamp-guard-after-target-tuple",
            reordered_timestamp_guard,
            reusable_text,
        )
    )
    workflow_mutation(
        "remove-created-timestamp-number-proof",
        '                ($created_on | type == "number") and\n',
        "",
    )
    workflow_mutation(
        "weaken-created-timestamp-number-proof",
        '($created_on | type == "number")',
        "($created_on != null)",
    )
    workflow_mutation(
        "weaken-latest-stage",
        '.latest_stage.status == "success"',
        '.latest_stage.status != "failure"',
    )
    workflow_mutation(
        "nonempty-id-only",
        'test("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")',
        "length > 0",
    )
    workflow_mutation(
        "remove-exactly-one",
        'test "$(jq \'.matches | length\' "$matched_response")" -eq 1',
        'test "$(jq \'.matches | length\' "$matched_response")" -ge 1',
    )
    workflow_mutation(
        "upload-raw-response",
        "${{ steps.capture.outputs.evidence-json }}",
        "$raw_response",
    )
    workflow_mutation(
        "add-checkout",
        "    steps:\n      - name: Capture",
        "    steps:\n      - uses: actions/checkout@v5\n      - name: Capture",
    )
    workflow_mutation(
        "self-hosted-recovery",
        "    runs-on: ubuntu-latest\n    timeout-minutes: 5",
        "    runs-on: self-hosted\n    timeout-minutes: 5",
    )
    workflow_mutation(
        "broad-permissions",
        "    permissions:\n      contents: read\n    outputs:",
        "    permissions: write-all\n    outputs:",
    )
    workflow_mutation(
        "secret-interpolation",
        'test -n "$CLOUDFLARE_API_TOKEN"',
        'test -n "${{ secrets.CLOUDFLARE_API_TOKEN }}"',
    )
    workflow_mutation(
        "unpinned-recovery-upload",
        "      - name: Upload sanitized recovered deployment evidence\n"
        f"        uses: {UPLOAD_ARTIFACT}",
        "      - name: Upload sanitized recovered deployment evidence\n"
        "        uses: actions/upload-artifact@v4",
    )
    workflow_mutation("remove-api-success", ".success == true", ".success != false")
    workflow_mutation(
        "accept-api-errors",
        '(.errors | type == "array" and length == 0)',
        '(.errors | type == "array")',
    )
    workflow_mutation(
        "accept-nonarray-api-messages",
        '(.messages | type == "array")',
        "(.messages != null)",
    )
    workflow_mutation(
        "accept-nonarray-result",
        '(.result | type == "array")',
        "(.result != null)",
    )
    workflow_mutation(
        "accept-missing-result-info",
        '(.result_info | type == "object")',
        "(.result_info != null)",
    )
    workflow_mutation(
        "accept-wrong-result-info-page",
        ".result_info.page == 1",
        ".result_info.page >= 1",
    )
    workflow_mutation(
        "accept-wrong-result-info-per-page",
        ".result_info.per_page == 10",
        ".result_info.per_page >= 1",
    )
    workflow_mutation(
        "accept-inconsistent-result-info-count",
        ".result_info.count == (.result | length)",
        ".result_info.count >= (.result | length)",
    )
    workflow_mutation(
        "accept-impossible-result-info-total-count",
        ".result_info.total_count >= .result_info.count",
        ".result_info.total_count >= 0",
    )
    workflow_mutation(
        "accept-impossible-result-info-total-pages",
        ".result_info.total_pages >= 1",
        ".result_info.total_pages >= 0",
    )
    workflow_mutation(
        "omit-sanitized-target-page-proof",
        "                target_matches_on_page: (.matches | length),\n",
        "",
    )
    workflow_mutation(
        "remove-cleanup", "          trap cleanup EXIT", "          true # no cleanup"
    )
    workflow_mutation(
        "retry-network",
        "            --request GET \\\n",
        "            --retry 3 \\\n            --request GET \\\n",
    )
    workflow_mutation(
        "sleep-before-read",
        "          jq -e '\n            .success == true",
        "          sleep 2\n          jq -e '\n            .success == true",
    )
    workflow_mutation(
        "ignore-curl-failure",
        '            --output "$raw_response" \\\n',
        '            --output "$raw_response" \\\n            || true \\\n',
    )
    workflow_mutation(
        "remove-canonical-hash",
        'evidence_digest="$(sha256sum "$evidence_json" | cut -d \' \' -f 1)"\n'
        '          printf \'%s  %s\\n\' "$evidence_digest" "$(basename "$evidence_json")" >"$evidence_sha256"\n'
        "          deployment_id=",
        'evidence_digest="$(printf %s "$evidence_json" | cut -d \' \' -f 1)"\n'
        '          printf \'%s  %s\\n\' "$evidence_digest" "$(basename "$evidence_json")" >"$evidence_sha256"\n'
        "          deployment_id=",
    )
    workflow_mutation(
        "reorder-count-after-canonical",
        '          test "$(jq \'.matches | length\' "$matched_response")" -eq 1\n',
        "",
    )
    workflow_mutation(
        "broaden-recovery-source-ref",
        '          test "$GITHUB_REF_NAME" = "main"',
        '          test -n "$GITHUB_REF_NAME"',
    )
    workflow_mutation(
        "remove-recovery-full-ref-defense",
        '          test "$GITHUB_REF" = "refs/heads/main"\n',
        "",
    )
    workflow_mutation(
        "weaken-recovery-full-ref-defense",
        '          test "$GITHUB_REF" = "refs/heads/main"',
        '          [[ "$GITHUB_REF" == refs/*/main ]]',
    )
    workflow_mutation(
        "reorder-recovery-full-ref-defense-after-ref-name",
        '          test "$GITHUB_REF" = "refs/heads/main"\n'
        '          test "$GITHUB_REF_NAME" = "main"',
        '          test "$GITHUB_REF_NAME" = "main"\n'
        '          test "$GITHUB_REF" = "refs/heads/main"',
    )
    recovery_ref_checks = (
        '          test "$GITHUB_REF" = "refs/heads/main"\n'
        '          test "$GITHUB_REF_NAME" = "main"\n'
    )
    delayed_recovery_ref_checks = replace_once(workflow_text, recovery_ref_checks, "")
    delayed_recovery_ref_checks = replace_once(
        delayed_recovery_ref_checks,
        "          [[ \"$CLOUDFLARE_API_TOKEN\" != *$'\\n'* ]]\n",
        "          [[ \"$CLOUDFLARE_API_TOKEN\" != *$'\\n'* ]]\n" + recovery_ref_checks,
    )
    mutations.append(
        (
            "reorder-recovery-ref-gates-after-secret-validation",
            delayed_recovery_ref_checks,
            reusable_text,
        )
    )
    workflow_mutation(
        "malformed-recovery-source-sha",
        '          test "$GITHUB_REF_NAME" = "main"\n'
        '          [[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]\n'
        '          [[ "$GITHUB_RUN_ID" =~ ^[1-9][0-9]*$ ]]',
        '          test "$GITHUB_REF_NAME" = "main"\n'
        '          test -n "$GITHUB_SHA"\n'
        '          [[ "$GITHUB_RUN_ID" =~ ^[1-9][0-9]*$ ]]',
    )
    workflow_mutation(
        "omit-current-recovery-provenance",
        "              recovery_invocation: {",
        "              unrelated: {",
    )
    workflow_mutation(
        "omit-prior-failed-recovery-provenance",
        "              prior_failed_recoveries: [",
        "              unrelated_failed_recoveries: [",
    )
    workflow_mutation(
        "tamper-prior-failed-recovery-head",
        '                  head_sha: "658e663389fe1eec79d3d92840f618608190461f"',
        f'                  head_sha: "{RECOVERY_SHA}"',
    )
    workflow_mutation(
        "tamper-prior-failed-recovery-run",
        "                  run_id: 33122806575",
        "                  run_id: 33122806576",
    )
    workflow_mutation(
        "tamper-prior-failed-recovery-job",
        "                  recovery_job_id: 98693646498",
        "                  recovery_job_id: 98693646499",
    )
    workflow_mutation(
        "tamper-ordinal-1-failed-recovery-conclusion",
        "                  recovery_job_id: 98693646498,\n"
        '                  conclusion: "failure",',
        "                  recovery_job_id: 98693646498,\n"
        '                  conclusion: "success",',
    )
    workflow_mutation(
        "tamper-prior-failed-recovery-http-status",
        "                  http_status: 400",
        "                  http_status: 200",
    )
    workflow_mutation(
        "reorder-ordinal-1-failed-recovery-fact-and-http-status",
        '                  failure_fact: "HTTP-400",\n'
        "                  http_status: 400,",
        "                  http_status: 400,\n"
        '                  failure_fact: "HTTP-400",',
    )
    workflow_mutation(
        "claim-ordinal-1-failed-recovery-artifact",
        "                  http_status: 400,\n"
        "                  artifact_produced: false",
        "                  http_status: 400,\n"
        "                  artifact_produced: true",
    )
    workflow_mutation(
        "tamper-ordinal-2-failed-recovery-head",
        '                  head_sha: "3ff288be8cb1139a1343e04b8013856bac87d05f"',
        f'                  head_sha: "{RECOVERY_SHA}"',
    )
    workflow_mutation(
        "tamper-ordinal-2-failed-recovery-run",
        "                  run_id: 33126663362",
        "                  run_id: 33126663363",
    )
    workflow_mutation(
        "tamper-ordinal-2-failed-recovery-job",
        "                  recovery_job_id: 98706342915",
        "                  recovery_job_id: 98706342916",
    )
    workflow_mutation(
        "tamper-ordinal-2-failed-recovery-conclusion",
        "                  recovery_job_id: 98706342915,\n"
        '                  conclusion: "failure",',
        "                  recovery_job_id: 98706342915,\n"
        '                  conclusion: "success",',
    )
    workflow_mutation(
        "tamper-ordinal-2-failed-recovery-fact",
        '                  failure_fact: "JQ-NULL-TIMESTAMP"',
        '                  failure_fact: "UNVERIFIED"',
    )
    workflow_mutation(
        "claim-ordinal-2-failed-recovery-no-response",
        "                  api_response_received: true",
        "                  api_response_received: false",
    )
    workflow_mutation(
        "tamper-ordinal-2-result-info-outcome",
        '                  result_info_validation: "success"',
        '                  result_info_validation: "failure"',
    )
    workflow_mutation(
        "tamper-ordinal-2-match-filter-outcome",
        '                  match_filter_validation: "failure"',
        '                  match_filter_validation: "success"',
    )
    workflow_mutation(
        "claim-ordinal-2-failed-recovery-artifact",
        '                  result_info_validation: "success",\n'
        '                  match_filter_validation: "failure",\n'
        "                  artifact_produced: false",
        '                  result_info_validation: "success",\n'
        '                  match_filter_validation: "failure",\n'
        "                  artifact_produced: true",
    )
    workflow_mutation(
        "claim-ordinal-2-failed-recovery-deployed-webui",
        '                  result_info_validation: "success",\n'
        '                  match_filter_validation: "failure",\n'
        "                  artifact_produced: false,\n"
        "                  jobs: {\n"
        '                    reject_invalid_manual_mode: "skipped",\n'
        '                    recover_production_webui_evidence: "failure",\n'
        '                    deploy_docs_site: "skipped",\n'
        '                    deploy_webui: "skipped",',
        '                  result_info_validation: "success",\n'
        '                  match_filter_validation: "failure",\n'
        "                  artifact_produced: false,\n"
        "                  jobs: {\n"
        '                    reject_invalid_manual_mode: "skipped",\n'
        '                    recover_production_webui_evidence: "failure",\n'
        '                    deploy_docs_site: "skipped",\n'
        '                    deploy_webui: "success",',
    )
    workflow_mutation(
        "tamper-current-recovery-ordinal",
        "              recovery_invocation: {\n                ordinal: 3,",
        "              recovery_invocation: {\n                ordinal: 2,",
    )
    workflow_mutation(
        "reuse-ordinal-2-artifact-name",
        "attempt-1-recovery-o3",
        "attempt-1-recovery-o2",
    )
    workflow_mutation(
        "future-empty-deployment-id",
        '          [[ "$DEPLOYMENT_ID" =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]]',
        '          test -n "$DEPLOYMENT_ID"',
    )
    workflow_mutation(
        "future-arbitrary-deployment-url",
        '          [[ "$DEPLOYMENT_URL" =~ ^https://[0-9a-f]{8}\\.agent-harbor-webui\\.pages\\.dev$ ]]',
        '          [[ "$DEPLOYMENT_URL" =~ ^https:// ]]',
    )
    workflow_mutation(
        "future-arbitrary-alias",
        '            test "$DEPLOYMENT_ALIAS_URL" = "https://main.agent-harbor-webui.pages.dev"',
        '            test -n "$DEPLOYMENT_ALIAS_URL"',
    )
    workflow_mutation(
        "future-preview-environment",
        '          test "$PAGES_ENVIRONMENT" = production',
        '          test -n "$PAGES_ENVIRONMENT"',
    )
    workflow_mutation(
        "future-unpinned-repository",
        '                repository: "agent-harbor/agent-harbor",\n'
        '                workflow: ".github/workflows/deploy-sites.yml",\n'
        '                event: "workflow_dispatch",\n'
        "                ref: env.GITHUB_REF_NAME,",
        "                repository: env.GITHUB_REPOSITORY,\n"
        '                workflow: ".github/workflows/deploy-sites.yml",\n'
        '                event: "workflow_dispatch",\n'
        "                ref: env.GITHUB_REF_NAME,",
    )
    reusable_mutation(
        "remove-future-deployment-id",
        "      pages-deployment-id: ${{ steps.deploy-site.outputs.pages-deployment-id }}\n",
        "",
    )
    reusable_mutation(
        "remove-future-environment",
        "      pages-environment: ${{ steps.deploy-site.outputs.pages-environment }}\n",
        "",
    )
    reusable_mutation(
        "unpinned-wrangler",
        f"uses: {WRANGLER_ACTION}",
        "uses: cloudflare/wrangler-action@v3",
    )
    reusable_mutation(
        "restore-cachix-credential",
        "      NEXT_PUBLIC_WORKER_URL:\n        required: true\n",
        "      CACHIX_AUTH_TOKEN:\n        required: true\n"
        "      NEXT_PUBLIC_WORKER_URL:\n        required: true\n",
    )
    reusable_mutation(
        "weaken-attic-trusted-key",
        "trusted-public-keys: ${{ vars.ATTIC_TRUSTED_PUBLIC_KEY }}",
        "trusted-public-keys: ${{ vars.TRUSTED_PUBLIC_KEYS }}",
    )
    reusable_mutation(
        "weaken-attic-substituter",
        "substituters: ${{ vars.ATTIC_SUBSTITUTER }}",
        "substituters: ${{ vars.SUBSTITUTERS }}",
    )
    reusable_mutation(
        "checkout-with-unreviewed-credentials",
        "      - uses: actions/checkout@v5\n",
        "      - uses: actions/checkout@v5\n"
        "        with:\n"
        "          token: ${{ secrets.UNREVIEWED_TOKEN }}\n",
    )
    reusable_mutation(
        "drop-deploy-commit-binding",
        " --commit-hash=${{ github.sha }}",
        "",
    )
    workflow_mutation(
        "ignore-evidence-error",
        "        id: capture\n",
        "        id: capture\n        continue-on-error: true\n",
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
    validate_test_wrapper()
    validate(workflow_text, reusable_text)
    rejected = mutation_suite(workflow_text, reusable_text)
    recovery_positive, recovery_negative = recovery_dynamic_suite(workflow_text)
    recovery_shell_mutations = recovery_shell_mutation_suite(workflow_text)
    future_positive, future_negative = future_dynamic_suite(workflow_text)
    print(
        "strict Pages evidence contract passed; "
        f"{rejected} semantic mutations rejected; "
        f"recovery shell {recovery_positive} positive/{recovery_negative} negative; "
        f"{recovery_shell_mutations} executed shell mutations rejected; "
        f"future recorder {future_positive} positive/{future_negative} negative"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
