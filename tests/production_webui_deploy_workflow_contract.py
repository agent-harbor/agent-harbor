#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Strict offline contract for production WebUI publication and evidence."""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

import yaml


UPLOAD_ARTIFACT = "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02"
PRODUCTION_IF = """${{ github.event_name == 'workflow_dispatch' &&
    inputs.production_webui == true &&
    needs.deploy-webui.result == 'success' }}"""
HEAD_SHA = "7a52515ede175de56277e38bc9b60da3836effb9"
DEPLOYMENT_ID = "6ba1b8b7-2a7e-4c36-ae55-19bbce778d91"
DEPLOYMENT_URL = "https://3431b4d9.agent-harbor-webui.pages.dev"
ALIAS_URL = "https://main.agent-harbor-webui.pages.dev"


class ContractError(AssertionError):
    """A workflow or executable guard no longer meets the release contract."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def normalized(value: str) -> str:
    return " ".join(value.split())


def require_order(text: str, fragments: list[str], context: str) -> None:
    position = -1
    for fragment in fragments:
        next_position = text.find(fragment, position + 1)
        require(next_position >= 0, f"{context}: missing {fragment!r}")
        require(next_position > position, f"{context}: reordered {fragment!r}")
        position = next_position


def load_workflow(text: str, context: str) -> dict[str, Any]:
    try:
        value = yaml.load(text, Loader=yaml.BaseLoader)
    except yaml.YAMLError as error:
        raise ContractError(f"{context}: invalid YAML: {error}") from error
    require(isinstance(value, dict), f"{context}: workflow must be a mapping")
    return value


def validate_wrapper() -> None:
    wrapper = Path(__file__).with_name("production-webui-deploy-workflow-test").read_text()
    require("set -euo pipefail" in wrapper, "test wrapper must fail closed")
    require(
        'mktemp "${log_dir}/production-webui-deploy-workflow.XXXXXX.log"'
        in wrapper,
        "test wrapper must retain a unique full log",
    )
    require(
        '"$workflow" "$reusable" &&\n    actionlint' in wrapper,
        "actionlint must not mask a failed executable contract",
    )
    require("|| fail" in wrapper, "test wrapper must surface its failure log")


def expected_call_secrets(include_ga: bool) -> dict[str, str]:
    result = {
        "CLOUDFLARE_API_TOKEN": "${{ secrets.CLOUDFLARE_API_TOKEN }}",
        "CLOUDFLARE_ACCOUNT_ID": "${{ secrets.CLOUDFLARE_ACCOUNT_ID }}",
        "CACHIX_AUTH_TOKEN": "${{ secrets.CACHIX_AUTH_TOKEN }}",
        "NEXT_PUBLIC_WORKER_URL": "${{ secrets.NEXT_PUBLIC_WORKER_URL }}",
        "NEXT_PUBLIC_API_KEY": "${{ secrets.NEXT_PUBLIC_API_KEY }}",
    }
    if include_ga:
        result["NEXT_PUBLIC_GA_ID"] = "${{ secrets.NEXT_PUBLIC_GA_ID }}"
    return result


def validate(workflow_text: str, reusable_text: str) -> None:
    workflow = load_workflow(workflow_text, "deploy-sites")
    reusable = load_workflow(reusable_text, "reusable-deploy-site")

    triggers = workflow.get("on", {})
    require(
        set(triggers) == {"pull_request", "workflow_dispatch", "workflow_run"},
        "existing deploy triggers changed",
    )
    require(triggers["pull_request"] == {"branches": ["main"]}, "PR trigger")
    require(
        triggers["workflow_run"]
        == {"workflows": ["CI"], "types": ["completed"], "branches": ["main", "**"]},
        "workflow-run trigger",
    )
    dispatch_inputs = triggers["workflow_dispatch"]["inputs"]
    require(
        dispatch_inputs
        == {
            "production_webui": {
                "description": "Deploy only WebUI to the Cloudflare Pages production branch",
                "required": "true",
                "type": "boolean",
                "default": "false",
            }
        },
        "manual mode must remain one explicit, closed boolean",
    )

    forbidden = (
        "recover_production_webui_evidence",
        "recovery_authorization",
        "recover-production-webui-evidence",
        "api.cloudflare.com/client/v4",
    )
    for fragment in forbidden:
        require(fragment not in workflow_text, f"historical recovery returned: {fragment}")
    require(
        re.search(r"\b[1-9][0-9]{8,}\b", workflow_text) is None,
        "workflow may not bind evidence to a historical numeric run or job ID",
    )

    jobs = workflow["jobs"]
    require(
        set(jobs)
        == {
            "deploy-docs-site",
            "deploy-webui",
            "deploy-webui-storybook",
            "deploy-website",
            "record-production-webui-deployment-evidence",
            "comment-deployments",
        },
        "deployment workflow job surface changed",
    )

    standard_jobs = {
        "deploy-docs-site": (
            "${{ !inputs.production_webui }}",
            {
                "label": "Docs site",
                "cf_project": "agent-harbor-docs",
                "build_command": "yarn workspace @agent-harbor/docs.agent-harbor.com build",
                "dist_path": "apps/docs.agent-harbor.com/out",
            },
            False,
        ),
        "deploy-webui-storybook": (
            "${{ !inputs.production_webui }}",
            {
                "label": "WebUI Storybook",
                "cf_project": "agent-harbor-webui-storybook",
                "build_command": "yarn workspace ah-webui-ssr-sidecar run build:storybook",
                "dist_path": "webui/app/storybook-static",
            },
            False,
        ),
        "deploy-website": (
            "${{ !inputs.production_webui }}",
            {
                "label": "Website",
                "cf_project": "agent-harbor",
                "build_command": "just website-build",
                "dist_path": "apps/agent-harbor.com/out",
            },
            True,
        ),
    }
    for job_name, (guard, inputs, include_ga) in standard_jobs.items():
        job = jobs[job_name]
        require(job["if"] == guard, f"{job_name}: production exclusion changed")
        require(
            job["uses"] == "./.github/workflows/reusable-deploy-site.yml",
            f"{job_name}: reusable workflow changed",
        )
        require(job["with"] == inputs, f"{job_name}: behavior changed")
        require(job["permissions"] == {"contents": "read"}, f"{job_name}: permissions")
        require(
            job["secrets"] == expected_call_secrets(include_ga),
            f"{job_name}: secret surface changed",
        )

    webui = jobs["deploy-webui"]
    require("if" not in webui, "WebUI deployment may not be silently disabled")
    require(
        webui["uses"] == "./.github/workflows/reusable-deploy-site.yml",
        "WebUI must use the same deploy owner",
    )
    require(
        webui["with"]
        == {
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
        "production CSR/non-production SSR split changed",
    )
    require(webui["permissions"] == {"contents": "read"}, "WebUI permissions")
    require(webui["secrets"] == expected_call_secrets(False), "WebUI secrets")

    evidence = jobs["record-production-webui-deployment-evidence"]
    require(
        normalized(evidence["if"]) == normalized(PRODUCTION_IF),
        "evidence guard must bind dispatch, true input, and successful deploy",
    )
    require(evidence["needs"] == ["deploy-webui"], "evidence dependency")
    require(evidence["runs-on"] == "ubuntu-latest", "evidence runner")
    require(evidence["timeout-minutes"] == "2", "evidence timeout")
    require(evidence["permissions"] == {"contents": "read"}, "evidence permissions")
    require(len(evidence["steps"]) == 2, "evidence must only create and upload")

    capture, upload = evidence["steps"]
    require("uses" not in capture, "evidence creation must be local shell")
    require(capture["id"] == "production-evidence", "evidence step identity")
    require(
        capture["env"]
        == {
            "DEPLOYMENT_ID": "${{ needs.deploy-webui.outputs.pages-deployment-id }}",
            "DEPLOYMENT_URL": "${{ needs.deploy-webui.outputs.deployment-url }}",
            "DEPLOYMENT_ALIAS_URL": "${{ needs.deploy-webui.outputs.pages-deployment-alias-url }}",
            "PAGES_ENVIRONMENT": "${{ needs.deploy-webui.outputs.pages-environment }}",
            "PAGES_PROJECT": "${{ needs.deploy-webui.outputs.pages-project }}",
            "DEPLOYMENT_BRANCH": "${{ needs.deploy-webui.outputs.pages-deployment-branch }}",
            "DEPLOYMENT_COMMIT": "${{ needs.deploy-webui.outputs.pages-deployment-commit }}",
            "PRODUCTION_WEBUI": "${{ inputs.production_webui }}",
        },
        "evidence must consume only sanitized deployment outputs and explicit input",
    )
    evidence_run = capture["run"]
    require("curl " not in evidence_run and "wrangler" not in evidence_run, "second query/deploy")
    require("${{ secrets." not in evidence_run, "evidence may not consume secrets")
    require("set -x" not in evidence_run, "evidence may not trace values")
    require(
        not re.search(r"\b(sleep|retry)\b", evidence_run, re.IGNORECASE),
        "evidence may not mask failures",
    )
    validations = [
        'test "$GITHUB_REPOSITORY" = "agent-harbor/agent-harbor"',
        'test "$GITHUB_WORKFLOW" = "Deploy sites"',
        'test "$GITHUB_EVENT_NAME" = "workflow_dispatch"',
        'test "$GITHUB_REF" = "refs/heads/${GITHUB_REF_NAME}"',
        'test "$GITHUB_WORKFLOW_REF" = "${GITHUB_REPOSITORY}/.github/workflows/deploy-sites.yml@${GITHUB_REF}"',
        '[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]',
        '[[ "$GITHUB_RUN_ID" =~ ^[1-9][0-9]*$ ]]',
        '[[ "$GITHUB_RUN_ATTEMPT" =~ ^[1-9][0-9]*$ ]]',
        'test "$PRODUCTION_WEBUI" = "true"',
        '[[ "$DEPLOYMENT_ID" =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]]',
        '[[ "$DEPLOYMENT_URL" =~ ^https://[0-9a-f]{8}\\.agent-harbor-webui\\.pages\\.dev$ ]]',
        'test "$DEPLOYMENT_ALIAS_URL" = "https://main.agent-harbor-webui.pages.dev"',
        'test "$PAGES_PROJECT" = "agent-harbor-webui"',
        'test "$PAGES_ENVIRONMENT" = "production"',
        'test "$DEPLOYMENT_BRANCH" = "main"',
        'test "$DEPLOYMENT_COMMIT" = "$GITHUB_SHA"',
    ]
    for validation in validations:
        require(validation in evidence_run, f"evidence validation missing: {validation}")
    require_order(
        evidence_run,
        [*validations, "jq -S -c -n", 'sha256sum "$evidence_json"'],
        "validation/canonicalization",
    )
    for binding in (
        'schema: "agent-harbor-production-webui-pages-deployment-evidence-v1"',
        "repository: $repository",
        "workflow: $workflow",
        "event: $event",
        "ref_name: $ref_name",
        "head_sha: $head_sha",
        "production_webui: true",
        "run_id: $run_id",
        "run_attempt: $run_attempt",
        "deployment_id: $deployment_id",
        "project_name: $project_name",
        "environment: $environment",
        "branch: $branch",
        "commit_hash: $commit_hash",
        "url: $url",
        "alias_url:",
    ):
        require(binding in evidence_run, f"canonical evidence binding missing: {binding}")
    require(upload["uses"] == UPLOAD_ARTIFACT, "artifact action must be immutable")
    require(
        upload["with"]
        == {
            "name": "production-webui-pages-evidence-${{ github.run_id }}-attempt-${{ github.run_attempt }}",
            "path": (
                "${{ steps.production-evidence.outputs.evidence-json }}\n"
                "${{ steps.production-evidence.outputs.evidence-sha256-file }}\n"
            ),
            "if-no-files-found": "error",
            "retention-days": "90",
        },
        "artifact identity, immutability, or retention changed",
    )

    reusable_triggers = reusable.get("on", {})
    require(set(reusable_triggers) == {"workflow_call"}, "reusable trigger changed")
    call = reusable_triggers["workflow_call"]
    require(
        set(call["inputs"])
        == {"label", "cf_project", "build_command", "dist_path", "deployment_branch"},
        "reusable input surface changed",
    )
    require(
        call["inputs"]["deployment_branch"]
        == {
            "description": "Optional Cloudflare Pages branch override for an explicitly reviewed production dispatch",
            "type": "string",
            "required": "false",
            "default": "",
        },
        "branch override contract changed",
    )
    require(
        call["secrets"]
        == {
            "CLOUDFLARE_API_TOKEN": {"required": "true"},
            "CLOUDFLARE_ACCOUNT_ID": {"required": "true"},
            "CACHIX_AUTH_TOKEN": {"required": "true"},
            "NEXT_PUBLIC_WORKER_URL": {"required": "true"},
            "NEXT_PUBLIC_API_KEY": {"required": "true"},
            "NEXT_PUBLIC_GA_ID": {"required": "false"},
        },
        "reusable secret surface widened",
    )
    expected_outputs = {
        "deployment-url": "deployment-url",
        "pages-deployment-id": "pages-deployment-id",
        "pages-deployment-alias-url": "pages-deployment-alias-url",
        "pages-environment": "pages-environment",
        "pages-project": "pages-project",
        "pages-deployment-branch": "pages-deployment-branch",
        "pages-deployment-commit": "pages-deployment-commit",
    }
    require(set(call["outputs"]) == set(expected_outputs), "reusable outputs changed")
    for name, job_output in expected_outputs.items():
        require(
            call["outputs"][name]["value"]
            == f"${{{{ jobs.deploy-site.outputs.{job_output} }}}}",
            f"workflow output is not owned by sanitized result: {name}",
        )

    deploy_job = reusable["jobs"]["deploy-site"]
    require(set(reusable["jobs"]) == {"deploy-site"}, "reusable job surface changed")
    require(
        deploy_job["runs-on"] == ["self-hosted", "nixos", "x86-64-v3", "bare-metal"],
        "deployment runner labels changed",
    )
    require(deploy_job["timeout-minutes"] == "10", "deployment timeout")
    require("permissions" not in deploy_job, "reusable permissions widened")
    require(
        deploy_job["outputs"]
        == {
            name: f"${{{{ steps.deploy-site.outputs.{job_output} }}}}"
            for name, job_output in expected_outputs.items()
        },
        "job outputs must come only from the fail-closed parser",
    )
    require(len(deploy_job["steps"]) == 5, "deploy step topology changed")
    checkout, setup, install, build, deploy = deploy_job["steps"]
    require(checkout == {"uses": "actions/checkout@v5"}, "checkout changed")
    require(
        setup["uses"] == "metacraft-labs/nixos-modules/.github/setup-nix@main",
        "shared Nix setup owner changed",
    )
    require(install["run"] == "yarn install", "dependency install changed")
    require(build["run"] == "${{ inputs.build_command }}", "build owner changed")
    require(deploy["id"] == "deploy-site" and "uses" not in deploy, "parser owner")
    require(
        deploy["env"]
        == {
            "CLOUDFLARE_API_TOKEN": "${{ secrets.CLOUDFLARE_API_TOKEN }}",
            "CLOUDFLARE_ACCOUNT_ID": "${{ secrets.CLOUDFLARE_ACCOUNT_ID }}",
            "DIST_PATH": "${{ inputs.dist_path }}",
            "CF_PROJECT": "${{ inputs.cf_project }}",
            "DEPLOYMENT_BRANCH": "${{ inputs.deployment_branch || github.head_ref || github.ref_name }}",
            "DEPLOYMENT_COMMIT": "${{ github.sha }}",
        },
        "deploy environment or credential surface changed",
    )
    deploy_run = deploy["run"]
    require("curl " not in deploy_run, "deployment result may not be queried again")
    require("set -x" not in deploy_run, "deployment credentials may not be traced")
    require(
        not re.search(r"\b(sleep|retry)\b", deploy_run, re.IGNORECASE),
        "deployment parser may not mask failures",
    )
    require(
        not re.search(r"^\s*(for|while|until)\b", deploy_run, re.MULTILINE),
        "deployment command may not be repeated by a shell loop",
    )
    require(deploy_run.count("yarn dlx wrangler@3.90.0 pages deploy") == 1, "one pinned deploy")
    require(deploy_run.count("WRANGLER_OUTPUT_FILE_PATH") == 1, "one exact JSONL result")
    require(
        "wrangler-session" in deploy_run
        and "pages-deploy-detailed" in deploy_run
        and "pages-deploy" in deploy_run
        and "length != 3" in deploy_run
        and "($sessions | length) != 1" in deploy_run
        and "($brief | length) != 1" in deploy_run
        and "($detailed | length) != 1" in deploy_run,
        "Wrangler JSON must contain one exact session and mutually consistent result pair",
    )
    require_order(
        deploy_run,
        [
            "trap cleanup EXIT",
            'export WRANGLER_OUTPUT_FILE_PATH="$raw_result"',
            "yarn dlx wrangler@3.90.0 pages deploy",
            'test -s "$raw_result"',
            "jq -e -S -c -s",
            'deployment_id="$(jq -er',
            '[[ "$deployment_id" =~',
            "printf 'deployment-url=%s\\n'",
        ],
        "deployment/parse/sanitize",
    )
    for relationship in (
        '$session.wrangler_version != "3.90.0"',
        '$session.command_line_args != [',
        '$deployment.pages_project != $project',
        '$deployment.environment != $environment',
        '$deployment.production_branch != "main"',
        '$deployment.deployment_trigger.metadata.commit_hash != $commit',
        '$brief[0].deployment_id != $deployment.deployment_id',
        '$brief[0].url != $deployment.url',
    ):
        require(relationship in deploy_run, f"result relationship missing: {relationship}")
    for sanitized_validation in (
        '[[ "$deployment_id" =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]]',
        '[[ "$deployment_url" =~ ^https://[0-9a-f]{8}\\.${CF_PROJECT}\\.pages\\.dev$ ]]',
        '[[ "$deployment_alias_url" =~ ^https://[a-z0-9-]+\\.${CF_PROJECT}\\.pages\\.dev$ ]]',
        'test "$pages_environment" = "$expected_environment"',
        'test "$pages_project" = "$CF_PROJECT"',
        'test "$pages_branch" = main',
        'test "$pages_commit" = "$DEPLOYMENT_COMMIT"',
    ):
        require(
            sanitized_validation in deploy_run,
            f"sanitized result validation missing: {sanitized_validation}",
        )
    require(
        "cloudflare/wrangler-action" not in reusable_text,
        "unchecked action outputs may not bypass the JSON parser",
    )
    require("continue-on-error" not in workflow_text + reusable_text, "ignored failure")


def pages_records(**overrides: Any) -> str:
    detailed: dict[str, Any] = {
        "version": 1,
        "type": "pages-deploy-detailed",
        "pages_project": "agent-harbor-webui",
        "deployment_id": DEPLOYMENT_ID,
        "url": DEPLOYMENT_URL,
        "alias": ALIAS_URL,
        "environment": "production",
        "production_branch": "main",
        "deployment_trigger": {"metadata": {"commit_hash": HEAD_SHA}},
        "timestamp": "2026-08-29T05:00:00.000Z",
    }
    detailed.update(overrides)
    brief = {
        "version": 1,
        "type": "pages-deploy",
        "pages_project": detailed["pages_project"],
        "deployment_id": detailed["deployment_id"],
        "url": detailed["url"],
        "timestamp": "2026-08-29T05:00:00.000Z",
    }
    session = {
        "version": 1,
        "type": "wrangler-session",
        "wrangler_version": "3.90.0",
        "command_line_args": [
            "pages",
            "deploy",
            "DIST_PATH_PLACEHOLDER",
            "--project-name=agent-harbor-webui",
            "--branch=main",
            f"--commit-hash={HEAD_SHA}",
        ],
        "log_file_path": "/tmp/sanitized.log",
    }
    return "\n".join(json.dumps(value, separators=(",", ":")) for value in (session, brief, detailed))


def run_deploy_case(
    shell_block: str,
    case_name: str,
    result: str,
    *,
    env_overrides: dict[str, str] | None = None,
    succeeds: bool,
    expected_invocations: int = 1,
) -> None:
    with tempfile.TemporaryDirectory(prefix=f"ah-pages-parser-{case_name}-") as tmp:
        root = Path(tmp)
        fake_bin = root / "bin"
        fake_bin.mkdir()
        dist = root / "dist"
        dist.mkdir()
        invocation = root / "invocation"
        invocation_count = root / "invocation-count"
        yarn = fake_bin / "yarn"
        yarn.write_text(
            "#!/usr/bin/env bash\n"
            "set -euo pipefail\n"
            "printf 'invoked\\n' >>\"$FAKE_WRANGLER_INVOCATION_COUNT\"\n"
            "printf '%s\\n' \"$@\" >\"$FAKE_WRANGLER_INVOCATION\"\n"
            "printf '%s\\n' \"$FAKE_WRANGLER_RESULT\" >>\"$WRANGLER_OUTPUT_FILE_PATH\"\n"
        )
        yarn.chmod(0o755)
        github_output = root / "github-output"
        env = {
            **os.environ,
            "PATH": f"{fake_bin}:{os.environ['PATH']}",
            "RUNNER_TEMP": tmp,
            "GITHUB_OUTPUT": str(github_output),
            "CLOUDFLARE_API_TOKEN": "TEST_TOKEN_MUST_NOT_APPEAR",
            "CLOUDFLARE_ACCOUNT_ID": "0123456789abcdef0123456789abcdef",
            "DIST_PATH": str(dist),
            "CF_PROJECT": "agent-harbor-webui",
            "DEPLOYMENT_BRANCH": "main",
            "DEPLOYMENT_COMMIT": HEAD_SHA,
            "FAKE_WRANGLER_RESULT": result,
            "FAKE_WRANGLER_INVOCATION": str(invocation),
            "FAKE_WRANGLER_INVOCATION_COUNT": str(invocation_count),
        }
        env.update(env_overrides or {})
        result = result.replace("DIST_PATH_PLACEHOLDER", str(dist)).replace(
            "--branch=main", f"--branch={env['DEPLOYMENT_BRANCH']}"
        )
        env["FAKE_WRANGLER_RESULT"] = result
        process = subprocess.run(
            ["bash", "-c", shell_block],
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        require(
            (process.returncode == 0) == succeeds,
            f"deploy parser {case_name}: unexpected {process.returncode}: {process.stderr[-500:]}",
        )
        actual_invocations = (
            len(invocation_count.read_text().splitlines())
            if invocation_count.exists()
            else 0
        )
        require(
            actual_invocations == expected_invocations,
            f"deploy parser {case_name}: expected {expected_invocations} Wrangler invocation, got {actual_invocations}",
        )
        leftovers = list(root.glob("wrangler-pages-*.json*"))
        require(not leftovers, f"deploy parser {case_name}: raw result retained")
        if succeeds:
            args = invocation.read_text().splitlines()
            expected_branch = env["DEPLOYMENT_BRANCH"]
            require(
                args
                == [
                    "dlx",
                    "wrangler@3.90.0",
                    "pages",
                    "deploy",
                    str(dist),
                    "--project-name=agent-harbor-webui",
                    f"--branch={expected_branch}",
                    f"--commit-hash={HEAD_SHA}",
                ],
                f"deploy parser {case_name}: command changed",
            )
            output = dict(
                line.split("=", 1)
                for line in github_output.read_text().splitlines()
                if "=" in line
            )
            expected_result = json.loads(result.splitlines()[-1])
            require(
                output
                == {
                    "deployment-url": expected_result["url"],
                    "pages-deployment-id": expected_result["deployment_id"],
                    "pages-deployment-alias-url": expected_result["alias"],
                    "pages-environment": expected_result["environment"],
                    "pages-project": expected_result["pages_project"],
                    "pages-deployment-branch": expected_branch,
                    "pages-deployment-commit": HEAD_SHA,
                },
                f"deploy parser {case_name}: unsanitized outputs",
            )
        else:
            require(
                not github_output.exists() or not github_output.read_text(),
                f"deploy parser {case_name}: invalid result published outputs",
            )


def deploy_dynamic_suite(reusable_text: str) -> tuple[int, int]:
    reusable = load_workflow(reusable_text, "reusable dynamic")
    shell_block = reusable["jobs"]["deploy-site"]["steps"][-1]["run"]
    valid = pages_records()
    run_deploy_case(shell_block, "valid-production", valid, succeeds=True)
    run_deploy_case(
        shell_block,
        "valid-production-without-alias",
        pages_records(alias=""),
        succeeds=True,
    )

    preview = pages_records(
        url="https://deadbeef.agent-harbor-webui.pages.dev",
        alias="https://feature-one.agent-harbor-webui.pages.dev",
        environment="preview",
    )
    run_deploy_case(
        shell_block,
        "valid-preview",
        preview,
        env_overrides={"DEPLOYMENT_BRANCH": "feature-one"},
        succeeds=True,
    )

    negative: list[tuple[str, str, dict[str, str]]] = [
        ("malformed-json", valid + "\n{", {}),
        (
            "unexpected-extra-record",
            valid + "\n" + json.dumps({"version": 1, "type": "unexpected"}),
            {},
        ),
        (
            "duplicate-session",
            valid.splitlines()[0] + "\n" + valid,
            {},
        ),
        (
            "wrong-wrangler-version",
            valid.replace('"wrangler_version":"3.90.0"', '"wrangler_version":"3.91.0"'),
            {},
        ),
        (
            "wrong-command-line",
            valid.replace('"--branch=main"', '"--branch=preview"'),
            {},
        ),
        ("missing-detailed", valid.rsplit("\n", 1)[0], {}),
        ("duplicate-detailed", valid + "\n" + valid.rsplit("\n", 1)[1], {}),
        ("bad-id", pages_records(deployment_id="not-a-uuid"), {}),
        ("bad-url", pages_records(url="http://3431b4d9.example.test"), {}),
        (
            "multiline-url",
            pages_records(url=DEPLOYMENT_URL + "\nforged-output=value"),
            {},
        ),
        ("bad-alias", pages_records(alias="https://evil.example"), {}),
        (
            "multiline-alias",
            pages_records(alias=ALIAS_URL + "\nforged-output=value"),
            {},
        ),
        ("wrong-environment", pages_records(environment="preview"), {}),
        ("wrong-project", pages_records(pages_project="other-project"), {}),
        ("wrong-production-branch", pages_records(production_branch="dev"), {}),
        (
            "wrong-commit",
            pages_records(deployment_trigger={"metadata": {"commit_hash": "0" * 40}}),
            {},
        ),
        ("missing-commit", pages_records(deployment_trigger={"metadata": {}}), {}),
        ("invalid-request-branch", valid, {"DEPLOYMENT_BRANCH": "../main"}),
        (
            "multiline-request-branch",
            valid,
            {"DEPLOYMENT_BRANCH": "main\nforged-output=value"},
        ),
        ("invalid-request-sha", valid, {"DEPLOYMENT_COMMIT": "0" * 39}),
    ]
    for name, result, overrides in negative:
        run_deploy_case(
            shell_block,
            name,
            result,
            env_overrides=overrides,
            succeeds=False,
            expected_invocations=(0 if "request-" in name else 1),
        )
    return 3, len(negative)


def expected_evidence(alias_url: str) -> dict[str, Any]:
    return {
        "schema": "agent-harbor-production-webui-pages-deployment-evidence-v1",
        "github": {
            "repository": "agent-harbor/agent-harbor",
            "workflow": ".github/workflows/deploy-sites.yml",
            "event": "workflow_dispatch",
            "ref_name": "codex/mv03-compat-static-csr-20260829",
            "head_sha": HEAD_SHA,
            "production_webui": True,
            "run_id": 33240000000,
            "run_attempt": 1,
        },
        "cloudflare": {
            "deployment_id": DEPLOYMENT_ID,
            "project_name": "agent-harbor-webui",
            "environment": "production",
            "branch": "main",
            "commit_hash": HEAD_SHA,
            "url": DEPLOYMENT_URL,
            "alias_url": alias_url or None,
        },
    }


def run_evidence_case(
    shell_block: str,
    case_name: str,
    overrides: dict[str, str],
    *,
    succeeds: bool,
) -> None:
    with tempfile.TemporaryDirectory(prefix=f"ah-pages-evidence-{case_name}-") as tmp:
        root = Path(tmp)
        github_output = root / "github-output"
        ref_name = "codex/mv03-compat-static-csr-20260829"
        env = {
            **os.environ,
            "RUNNER_TEMP": tmp,
            "GITHUB_OUTPUT": str(github_output),
            "GITHUB_REPOSITORY": "agent-harbor/agent-harbor",
            "GITHUB_WORKFLOW": "Deploy sites",
            "GITHUB_EVENT_NAME": "workflow_dispatch",
            "GITHUB_REF_NAME": ref_name,
            "GITHUB_REF": f"refs/heads/{ref_name}",
            "GITHUB_WORKFLOW_REF": (
                "agent-harbor/agent-harbor/.github/workflows/deploy-sites.yml@"
                f"refs/heads/{ref_name}"
            ),
            "GITHUB_SHA": HEAD_SHA,
            "GITHUB_RUN_ID": "33240000000",
            "GITHUB_RUN_ATTEMPT": "1",
            "PRODUCTION_WEBUI": "true",
            "DEPLOYMENT_ID": DEPLOYMENT_ID,
            "DEPLOYMENT_URL": DEPLOYMENT_URL,
            "DEPLOYMENT_ALIAS_URL": ALIAS_URL,
            "PAGES_ENVIRONMENT": "production",
            "PAGES_PROJECT": "agent-harbor-webui",
            "DEPLOYMENT_BRANCH": "main",
            "DEPLOYMENT_COMMIT": HEAD_SHA,
        }
        env.update(overrides)
        process = subprocess.run(
            ["bash", "-c", shell_block],
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        require(
            (process.returncode == 0) == succeeds,
            f"evidence {case_name}: unexpected {process.returncode}: {process.stderr[-500:]}",
        )
        evidence = root / "agent-harbor-production-webui-pages-evidence.json"
        digest_file = Path(str(evidence) + ".sha256")
        if succeeds:
            expected_bytes = (
                json.dumps(
                    expected_evidence(env["DEPLOYMENT_ALIAS_URL"]),
                    sort_keys=True,
                    separators=(",", ":"),
                )
                + "\n"
            ).encode()
            require(evidence.read_bytes() == expected_bytes, f"evidence {case_name}: JSON")
            digest = hashlib.sha256(expected_bytes).hexdigest()
            require(
                digest_file.read_text() == f"{digest}  {evidence.name}\n",
                f"evidence {case_name}: checksum",
            )
            outputs = dict(
                line.split("=", 1) for line in github_output.read_text().splitlines()
            )
            require(outputs["evidence-sha256"] == digest, "digest output")
            require(outputs["evidence-json"] == str(evidence), "JSON path output")
            require(
                outputs["evidence-sha256-file"] == str(digest_file),
                "digest path output",
            )
        else:
            require(not evidence.exists(), f"evidence {case_name}: invalid JSON retained")
            require(not digest_file.exists(), f"evidence {case_name}: invalid digest retained")
            require(not github_output.exists(), f"evidence {case_name}: invalid outputs")


def evidence_dynamic_suite(workflow_text: str) -> tuple[int, int]:
    workflow = load_workflow(workflow_text, "evidence dynamic")
    shell_block = workflow["jobs"]["record-production-webui-deployment-evidence"]["steps"][0]["run"]
    run_evidence_case(shell_block, "valid-alias", {}, succeeds=True)
    run_evidence_case(
        shell_block,
        "valid-no-alias",
        {"DEPLOYMENT_ALIAS_URL": ""},
        succeeds=True,
    )
    negative = [
        ("repository", {"GITHUB_REPOSITORY": "other/repo"}),
        ("workflow-name", {"GITHUB_WORKFLOW": "Other"}),
        ("event", {"GITHUB_EVENT_NAME": "workflow_run"}),
        ("ref-name", {"GITHUB_REF_NAME": "../main"}),
        ("ref", {"GITHUB_REF": "refs/tags/main"}),
        ("workflow-ref", {"GITHUB_WORKFLOW_REF": "other/workflow.yml@refs/heads/main"}),
        ("head-sha", {"GITHUB_SHA": "0" * 39}),
        ("run-id", {"GITHUB_RUN_ID": "033240000000"}),
        ("run-attempt", {"GITHUB_RUN_ATTEMPT": "0"}),
        ("input", {"PRODUCTION_WEBUI": "false"}),
        ("deployment-id", {"DEPLOYMENT_ID": "not-a-uuid"}),
        ("deployment-url", {"DEPLOYMENT_URL": "https://evil.example"}),
        (
            "multiline-deployment-url",
            {"DEPLOYMENT_URL": DEPLOYMENT_URL + "\nforged-output=value"},
        ),
        ("alias-url", {"DEPLOYMENT_ALIAS_URL": "https://evil.example"}),
        (
            "multiline-alias-url",
            {"DEPLOYMENT_ALIAS_URL": ALIAS_URL + "\nforged-output=value"},
        ),
        ("project", {"PAGES_PROJECT": "other-project"}),
        ("environment", {"PAGES_ENVIRONMENT": "preview"}),
        ("branch", {"DEPLOYMENT_BRANCH": "dev"}),
        ("commit", {"DEPLOYMENT_COMMIT": "0" * 40}),
    ]
    for name, overrides in negative:
        run_evidence_case(shell_block, name, overrides, succeeds=False)
    return 2, len(negative)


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
        "ssr-production-build",
        "build_command: ${{ inputs.production_webui && 'just webui-build-csr' || 'just webui-build' }}",
        "build_command: just webui-build",
    )
    workflow_mutation(
        "ssr-production-dist",
        "dist_path: ${{ inputs.production_webui && 'webui/app/dist/client' || 'webui/app/dist' }}",
        "dist_path: webui/app/dist",
    )
    workflow_mutation(
        "remove-main-branch",
        "deployment_branch: ${{ inputs.production_webui && 'main' || '' }}",
        "deployment_branch: ''",
    )
    workflow_mutation(
        "evidence-on-workflow-run",
        "github.event_name == 'workflow_dispatch'",
        "github.event_name != 'pull_request'",
    )
    workflow_mutation(
        "evidence-on-non-production",
        "inputs.production_webui == true",
        "inputs.production_webui == false",
    )
    workflow_mutation(
        "evidence-on-failed-deploy",
        "needs.deploy-webui.result == 'success'",
        "needs.deploy-webui.result != 'cancelled'",
    )
    workflow_mutation(
        "mutable-ref-binding",
        'test "$GITHUB_REF" = "refs/heads/${GITHUB_REF_NAME}"',
        'test -n "$GITHUB_REF"',
    )
    workflow_mutation(
        "missing-sha-shape",
        '[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]',
        'test -n "$GITHUB_SHA"',
    )
    workflow_mutation(
        "missing-run-id-shape",
        '[[ "$GITHUB_RUN_ID" =~ ^[1-9][0-9]*$ ]]',
        'test -n "$GITHUB_RUN_ID"',
    )
    workflow_mutation(
        "missing-run-attempt-shape",
        '[[ "$GITHUB_RUN_ATTEMPT" =~ ^[1-9][0-9]*$ ]]',
        'test -n "$GITHUB_RUN_ATTEMPT"',
    )
    workflow_mutation(
        "unbound-production-input",
        'test "$PRODUCTION_WEBUI" = "true"',
        'test -n "$PRODUCTION_WEBUI"',
    )
    workflow_mutation(
        "malformed-deployment-id-accepted",
        '[[ "$DEPLOYMENT_ID" =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]]',
        'test -n "$DEPLOYMENT_ID"',
    )
    workflow_mutation(
        "malformed-deployment-url-accepted",
        '[[ "$DEPLOYMENT_URL" =~ ^https://[0-9a-f]{8}\\.agent-harbor-webui\\.pages\\.dev$ ]]',
        'test -n "$DEPLOYMENT_URL"',
    )
    workflow_mutation(
        "malformed-alias-accepted",
        'test "$DEPLOYMENT_ALIAS_URL" = "https://main.agent-harbor-webui.pages.dev"',
        'test -n "$DEPLOYMENT_ALIAS_URL"',
    )
    workflow_mutation(
        "preview-evidence",
        'test "$PAGES_ENVIRONMENT" = "production"',
        'test -n "$PAGES_ENVIRONMENT"',
    )
    workflow_mutation(
        "unbound-branch",
        'test "$DEPLOYMENT_BRANCH" = "main"',
        'test -n "$DEPLOYMENT_BRANCH"',
    )
    workflow_mutation(
        "unbound-commit",
        'test "$DEPLOYMENT_COMMIT" = "$GITHUB_SHA"',
        'test -n "$DEPLOYMENT_COMMIT"',
    )
    workflow_mutation(
        "evidence-permission-write",
        "    permissions:\n      contents: read\n    steps:\n      - name: Create sanitized production deployment evidence",
        "    permissions:\n      contents: write\n    steps:\n      - name: Create sanitized production deployment evidence",
    )
    workflow_mutation(
        "non-canonical-json",
        "          jq -S -c -n \\\n",
        "          jq -c -n \\\n",
    )
    workflow_mutation(
        "missing-sha256",
        'sha256sum "$evidence_json"',
        'md5sum "$evidence_json"',
    )
    workflow_mutation(
        "mutable-artifact-action",
        UPLOAD_ARTIFACT,
        "actions/upload-artifact@v4",
    )
    workflow_mutation("artifact-missing-error", "if-no-files-found: error", "if-no-files-found: warn")
    workflow_mutation("artifact-short-retention", "retention-days: 90", "retention-days: 1")
    workflow_mutation(
        "artifact-collides-on-rerun",
        "production-webui-pages-evidence-${{ github.run_id }}-attempt-${{ github.run_attempt }}",
        "production-webui-pages-evidence-${{ github.run_id }}",
    )
    workflow_mutation(
        "historical-recovery-input",
        "      production_webui:\n",
        "      recover_production_webui_evidence: true\n      production_webui:\n",
    )
    reusable_mutation(
        "secret-widening",
        "      NEXT_PUBLIC_GA_ID:\n        required: false\n",
        "      NEXT_PUBLIC_GA_ID:\n        required: false\n      HISTORICAL_TOKEN:\n        required: false\n",
    )
    reusable_mutation(
        "permission-widening",
        "    timeout-minutes: 10\n    outputs:\n",
        "    timeout-minutes: 10\n    permissions:\n      contents: write\n    outputs:\n",
    )
    reusable_mutation(
        "unpinned-wrangler",
        "yarn dlx wrangler@3.90.0 pages deploy",
        "yarn dlx wrangler@latest pages deploy",
    )
    reusable_mutation(
        "repeat-wrangler-deploy",
        r'''          yarn dlx wrangler@3.90.0 pages deploy "$DIST_PATH" \
            --project-name="$CF_PROJECT" \
            --branch="$DEPLOYMENT_BRANCH" \
            --commit-hash="$DEPLOYMENT_COMMIT"''',
        r'''          for attempt in 1 2; do
            yarn dlx wrangler@3.90.0 pages deploy "$DIST_PATH" \
              --project-name="$CF_PROJECT" \
              --branch="$DEPLOYMENT_BRANCH" \
              --commit-hash="$DEPLOYMENT_COMMIT"
          done''',
    )
    reusable_mutation(
        "remove-json-result-path",
        '          export WRANGLER_OUTPUT_FILE_PATH="$raw_result"\n',
        "",
    )
    reusable_mutation(
        "accept-multiple-detailed-results",
        "($detailed | length) != 1",
        "($detailed | length) < 1",
    )
    reusable_mutation(
        "accept-unexpected-jsonl-records",
        "length != 3",
        "length < 3",
    )
    reusable_mutation(
        "unbound-wrangler-version",
        '$session.wrangler_version != "3.90.0"',
        "$session.wrangler_version == null",
    )
    reusable_mutation(
        "unbound-wrangler-command",
        "$session.command_line_args != [",
        "$session.command_line_args == null and [",
    )
    reusable_mutation(
        "unbound-result-project",
        "$deployment.pages_project != $project",
        "$deployment.pages_project == null",
    )
    reusable_mutation(
        "unbound-result-environment",
        "$deployment.environment != $environment",
        "$deployment.environment == null",
    )
    reusable_mutation(
        "unbound-result-branch",
        '$deployment.production_branch != "main"',
        "$deployment.production_branch == null",
    )
    reusable_mutation(
        "unbound-result-commit",
        "$deployment.deployment_trigger.metadata.commit_hash != $commit",
        "$deployment.deployment_trigger.metadata.commit_hash == null",
    )
    reusable_mutation(
        "arbitrary-result-url",
        '[[ "$deployment_url" =~ ^https://[0-9a-f]{8}\\.${CF_PROJECT}\\.pages\\.dev$ ]]',
        'test -n "$deployment_url"',
    )
    reusable_mutation(
        "remove-output-id",
        "      pages-deployment-id: ${{ steps.deploy-site.outputs.pages-deployment-id }}\n",
        "",
    )

    for name, mutated_workflow, mutated_reusable in mutations:
        try:
            validate(mutated_workflow, mutated_reusable)
        except ContractError:
            continue
        raise ContractError(f"negative mutation was accepted: {name}")
    return len(mutations)


def main() -> int:
    require(len(sys.argv) == 3, "usage: contract.py WORKFLOW REUSABLE")
    workflow_text = Path(sys.argv[1]).read_text()
    reusable_text = Path(sys.argv[2]).read_text()
    validate_wrapper()
    validate(workflow_text, reusable_text)
    rejected = mutation_suite(workflow_text, reusable_text)
    deploy_positive, deploy_negative = deploy_dynamic_suite(reusable_text)
    evidence_positive, evidence_negative = evidence_dynamic_suite(workflow_text)
    print(
        "ok: production Pages contract; "
        f"{rejected} semantic mutations rejected; "
        f"parser {deploy_positive} positive/{deploy_negative} negative; "
        f"evidence {evidence_positive} positive/{evidence_negative} negative"
    )
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except ContractError as error:
        print(f"contract failure: {error}", file=sys.stderr)
        raise SystemExit(1)
