#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M3.c — the macOS isolated executor session, reached through both public entry
# points.
#
# What this measures
# ------------------
# The AppKit fixture runs inside the managed image's long-lived `agent-harbor`
# Aqua session. Its accessibility tree is then fetched twice — once through
# `ah desktop tree --json` and once through the MCP server's
# `desktop_get_tree` tool — and the two normalized payloads must be identical.
#
# Why that is a real assertion and not a tautology
# ------------------------------------------------
# Three things are checked alongside the comparison, and without all three an
# "identical" result would mean nothing:
#
#   1. Both trees must contain every name the fixture's golden contract lists.
#      Two empty trees are identical too; two trees that both describe the
#      fixture are not empty.
#   2. The comparison itself must be able to fail. The test perturbs one node
#      name in the CLI payload and requires the same comparison to report a
#      difference.
#   3. The MCP payload must be the *production* payload, not a description of
#      the request. Before M3.c the server answered every `tools/call` by
#      echoing the parsed `DesktopRequest`; that echo has no `role`/`children`
#      and would fail (1), but the test also asserts the shape explicitly so the
#      regression is named rather than inferred.
#
# And the route itself is proved non-vacuous: the same command with the isolated
# backend *not* selected must fail, because the current-user macOS path is
# Appium Mac2 and the managed image carries no full Xcode. If it ever succeeds,
# the isolated route is not what produced the tree.
#
# What this does to the guest
# ---------------------------
# It stages a fixture app and launches it into the executor account's session.
# It does not reboot and does not rewrite the login configuration — the M3.c
# provisioner establishes the session at boot. Still guest-only, still refuses
# other fleets' VM-name prefixes.
#
# Live-half configuration:
#   AH_MACOS_EXECUTOR_VM        tart VM name (IP resolved with `tart ip`)
#   AH_MACOS_EXECUTOR_SSH_HOST  host/IP, as an alternative to the VM name
#   AH_MACOS_EXECUTOR_SSH_USER  admin account (default: image.json base.adminUser)
#   AH_MACOS_EXECUTOR_SSH_PASSWORD  its password (default: same as the user name)
#
# Run inside the Nix dev shell (just computer-use-macos-isolated-session).

set -uo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
# shellcheck source=tests/computer-use/support/macos_executor_lib.sh
source "$repo_root/tests/computer-use/support/macos_executor_lib.sh"

echo "=== M3.c: CLI and MCP agree on the isolated session's tree ==="
echo ""
echo "--- instruments ---"

# --- 1. The image definition carries the isolated-session contract ------------
#
# Asserted at the source so this half runs on Linux CI too: the day somebody
# drops console auto-login from the image, or points the dispatch at a wrapper
# script instead of the signed bundle, this fails here rather than three hours
# later inside a guest.

if [[ -f "$image_json" ]]; then
  mechanism="$(json_get isolatedSession.mechanism 2>/dev/null || true)"
  auto_login="$(json_get isolatedSession.autoLoginUser 2>/dev/null || true)"
  account_declared="$(json_get account.name)"
  if [[ "$mechanism" == "console-auto-login" && "$auto_login" == "$account_declared" ]]; then
    ok "the image definition gives the executor account a long-lived Aqua session" \
      "$mechanism for $auto_login"
  else
    ko "the image definition gives the executor account a long-lived Aqua session" \
      "mechanism='$mechanism' autoLoginUser='$auto_login' account='$account_declared'"
  fi
else
  ko "the image definition gives the executor account a long-lived Aqua session" \
    "no ${image_json#"$repo_root"/}"
fi

if grep -q 'autoLoginUser' "$provisioner" && grep -q 'kcpassword' "$provisioner"; then
  ok "the provisioner establishes that session, rather than leaving it to a test" \
    "both halves of auto-login are written"
else
  ko "the provisioner establishes that session, rather than leaving it to a test" \
    "autoLoginUser/kcpassword missing from ${provisioner#"$repo_root"/}"
fi

# The single property that keeps TCC applying to dispatched work. See
# crates/ah-cli/src/use_cmd/desktop/macos_isolated.rs.
routing_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/macos_isolated.rs"
if [[ -f "$routing_src" ]] &&
  grep -q 'bundle_executable' "$routing_src" &&
  grep -q 'launchctl' "$routing_src"; then
  ok "dispatched work runs the signed bundle itself under launchctl" \
    "${routing_src#"$repo_root"/}"
else
  ko "dispatched work runs the signed bundle itself under launchctl" \
    "${routing_src#"$repo_root"/} does not dispatch the bundle executable"
fi

# --- the image-family gate ---------------------------------------------------
#
# M3.c supports macOS isolated mode *only* on this image family, and that is an
# enforcement gate rather than a caveat. On an operator's own Mac
# `AH_DESKTOP_SESSION_BACKEND=macos-isolated` does not fail to find a session —
# a macOS host admits exactly one Aqua session and it is theirs — so a backend
# that engaged anyway would type into their windows and capture their screen
# while reporting that it was isolated.
#
# The gate is a three-file contract and each file is checked, because any one of
# them can be deleted on its own and leave the other two looking intact:
#
#   image.json      declares the family identity (`id`, `schemaVersion`), the
#                   measured isolation mechanism, and the signed bundle's
#                   identity and requirement shape
#   the provisioner stamps the declarative clauses into the manifest it writes
#                   on the guest, and records the bundle's cdhash and designated
#                   requirement alongside them
#   macos_isolated.rs refuses unless the manifest asserts the declarative
#                   clauses AND the bundle it names is really signed, with a
#                   certificate, as image.json's identity
#
# That last conjunct is the one worth being exact about. The four declarative
# clauses are the manifest describing itself, so a document plus a `touch` used
# to satisfy the lot — the bundle check was `executable.is_file()`, against a
# path the manifest chose. The checks below pin the two expectations that do not
# come from the manifest: the code identity, and the fact that the signature was
# made with a code-signing certificate rather than ad-hoc.
#
# Both checks keep python3's exit status alongside its output, the way checks 5
# and 6 of the listings suite do: the pass condition is empty output, so a
# python3 that dies before printing — a moved file, a regex that stopped
# matching against a rewritten source — would otherwise be indistinguishable
# from "found no problems" and reported as a pass.

gate_provisioner_read=1
gate_provisioner_problems="$(
  python3 - "$provisioner" "$image_json" <<'PY'
import json, re, sys
text = open(sys.argv[1]).read()
image = json.load(open(sys.argv[2]))
problems = []

# The identity must come *from* image.json rather than be retyped here, or the
# two drift and the gate starts asserting a family nothing declares.
for var, key in (("image_id", "id"), ("image_schema_version", "schemaVersion")):
    if not re.search(rf'^{var}="\$\(jq_get {key}\)"$', text, re.M):
        problems.append(f"{var} is not read from image.json's {key}")

# ... and it must actually reach the manifest the provisioner writes.
if '"image": {"id": image_id, "schemaVersion": int(schema_version)}' not in text:
    problems.append("the manifest carries no image-family block")

# The mechanism is the clause that makes the gate mean "isolated" rather than
# merely "provisioned", so it must be passed through from image.json, not
# written as a literal that no step of this script has to live up to.
if '"mechanism": mechanism,' not in text:
    problems.append("the manifest's isolatedSession.mechanism is a literal, not the established one")
if not re.search(r'\[\[ "\$isolated_mechanism" == "console-auto-login" \]\] \|\|\s*\n\s*die ', text):
    problems.append("nothing stops image.json naming a mechanism this script does not establish")

# The three argv slots the manifest writer now needs.
if not re.search(r'"\$image_id" "\$image_schema_version" "\$isolated_mechanism"', text):
    problems.append("the identity is never passed to the manifest writer")

# And image.json has to declare what is being stamped.
if not image.get("id"):
    problems.append("image.json declares no id")
if not isinstance(image.get("schemaVersion"), int):
    problems.append("image.json declares no integer schemaVersion")
if image.get("isolatedSession", {}).get("mechanism") != "console-auto-login":
    problems.append("image.json no longer names console-auto-login")

print("; ".join(problems))
PY
)" || gate_provisioner_read=0
if ((gate_provisioner_read == 0)); then
  ko "the provisioner stamps the image-family identity into the manifest" \
    "the check could not run: python3 exited non-zero reading ${provisioner#"$repo_root"/} — a check that never ran has not found the identity intact"
elif [[ -z "$gate_provisioner_problems" ]]; then
  ok "the provisioner stamps the image-family identity into the manifest" \
    "image.id, image.schemaVersion and the established mechanism, all read from ${image_json#"$repo_root"/}"
else
  ko "the provisioner stamps the image-family identity into the manifest" \
    "$gate_provisioner_problems — an unstamped manifest is one \`ah\` must refuse, so this would take isolated mode off the image family with it"
fi

gate_routing_read=1
gate_routing_problems="$(
  python3 - "$routing_src" "$image_json" "$provisioner" <<'PY'
import json, re, sys
text = open(sys.argv[1]).read()
image = json.load(open(sys.argv[2]))
provisioner = open(sys.argv[3]).read()
problems = []


def body(pattern):
    """The source of the first item matching `pattern`, to its closing brace."""
    match = re.search(pattern + r"[\s\S]*?\n\}", text)
    return match.group(0) if match else None


# The constants the gate compares against must be image.json's own values.
family = re.search(r'pub const IMAGE_FAMILY: &str = "([^"]*)";', text)
if not family:
    problems.append("there is no IMAGE_FAMILY constant to gate on")
elif family.group(1) != image["id"]:
    problems.append(f"IMAGE_FAMILY is {family.group(1)!r}, image.json's id is {image['id']!r}")

versions = re.search(r"SUPPORTED_SCHEMA_VERSIONS: &\[u64\] = &\[([^\]]*)\];", text)
if not versions:
    problems.append("no SUPPORTED_SCHEMA_VERSIONS")
else:
    declared = [int(v) for v in re.findall(r"\d+", versions.group(1))]
    if image["schemaVersion"] not in declared:
        problems.append(
            f"the gate reads schema versions {declared}, image.json declares {image['schemaVersion']}"
        )

mechanism = re.search(r'SUPPORTED_MECHANISM: &str = "([^"]*)";', text)
declared_mechanism = image["isolatedSession"]["mechanism"]
if not mechanism:
    problems.append("no SUPPORTED_MECHANISM")
elif mechanism.group(1) != declared_mechanism:
    problems.append(
        f"SUPPORTED_MECHANISM is {mechanism.group(1)!r}, image.json's is {declared_mechanism!r}"
    )

# The bundle clause is the one the manifest does not get a vote in, so its two
# expectations must likewise be image.json's own and not retyped guesses. Every
# clause above this point is the manifest describing itself, and a document that
# describes itself can be written by anybody -- which is what made the earlier
# `executable.is_file()` check forgeable with ten lines of JSON and a `touch`.
identifier = re.search(r'BUNDLE_IDENTIFIER: &str = "([^"]*)";', text)
declared_identifier = image["bundle"]["identifier"]
if not identifier:
    problems.append("there is no BUNDLE_IDENTIFIER constant to pin the code identity to")
elif identifier.group(1) != declared_identifier:
    problems.append(
        f"BUNDLE_IDENTIFIER is {identifier.group(1)!r}, image.json's is {declared_identifier!r}"
    )

requirement = re.search(
    r"DESIGNATED_REQUIREMENT_PREFIX: &str =\s*(.*?);", text, re.S
)
declared_requirement = image["bundle"]["designatedRequirementPrefix"]
if not requirement:
    problems.append("no DESIGNATED_REQUIREMENT_PREFIX, so an ad-hoc signature would pass")
else:
    # The literal is Rust-escaped; unescape the one escape it uses.
    literal = requirement.group(1).strip()
    if not (literal.startswith('"') and literal.endswith('"')):
        problems.append("DESIGNATED_REQUIREMENT_PREFIX is not a plain string literal")
    elif literal[1:-1].replace('\\"', '"') != declared_requirement:
        problems.append(
            f"DESIGNATED_REQUIREMENT_PREFIX is {literal!r}, "
            f"image.json's designatedRequirementPrefix is {declared_requirement!r}"
        )

# ... and the provisioner has to actually record the two values the gate then
# holds the manifest to, or a freshly built guest fails its own gate.
if '"cdhash": cdhash,' not in provisioner:
    problems.append("the provisioner records no cdhash, so a fresh guest cannot pass the gate")
if '"designatedRequirement": requirement,' not in provisioner:
    problems.append(
        "the provisioner records no designatedRequirement, so a fresh guest cannot pass the gate"
    )

# The gate itself must weigh all three, or a constant is decoration.
gate = body(r"fn ensure_managed_executor_image\(")
if not gate:
    problems.append("ensure_managed_executor_image is gone")
else:
    for const in ("IMAGE_FAMILY", "SUPPORTED_SCHEMA_VERSIONS", "SUPPORTED_MECHANISM"):
        if const not in gate:
            problems.append(f"the gate ignores {const}")

# `resolve` must run the gate AND must verify the bundle: every declarative
# clause above is the manifest describing itself, so all of them together are
# satisfied by a document somebody wrote and a path they chose.
resolve = body(r"pub\(crate\) fn resolve\(")
if not resolve:
    problems.append("resolve() is gone")
else:
    if "ensure_managed_executor_image(" not in resolve:
        problems.append("resolve() never runs the gate")
    if "verify_installed_bundle(" not in resolve:
        problems.append("resolve() accepts a manifest describing a bundle it never verifies")

# ... and that verification must be a *signature* check, keyed to the two
# expectations this binary carries rather than reads. This is the specific
# regression being pinned: the clause used to be `executable.is_file()`, which
# a manifest and a `touch` satisfy, and four files claimed otherwise.
verify = body(r"fn verify_installed_bundle\(")
if not verify:
    problems.append("verify_installed_bundle() is gone")
else:
    # Each constant has to be *compared against*, not merely mentioned. Naming
    # one in the refusal message it prints is not using it -- a check written
    # that loosely passed a mutation that replaced the comparison with a
    # weaker literal while leaving the message intact.
    for pattern, label, why in (
        (
            r"session\.identifier\s*!=\s*BUNDLE_IDENTIFIER",
            "identifier != BUNDLE_IDENTIFIER",
            "the code identity the manifest names is not held to image.json's",
        ),
        (
            r"certificate_leaf_hash\(&identity\.designated_requirement\)\.is_none\(\)",
            "certificate_leaf_hash(&identity.designated_requirement).is_none()",
            "an ad-hoc signature -- no certificate, no keychain, no privileges -- would pass",
        ),
        (
            r"eq_ignore_ascii_case\(&identity\.cdhash\)",
            "eq_ignore_ascii_case(&identity.cdhash)",
            "the manifest is never held to the bundle actually on this host",
        ),
    ):
        if not re.search(pattern, verify):
            problems.append(f"the bundle check no longer compares `{label}`: {why}")
    if "bundle_code_identity(" not in verify:
        problems.append("the bundle check never asks what is actually signed on this host")
    if ".is_file()" in verify:
        problems.append("the bundle check is back to an existence test")

# The real host's answer has to come from the system's code-signing machinery.
# A ProvisionedHost that re-implemented "is a file there" would satisfy every
# check above while making all of them vacuous.
host = body(r"impl ImageEvidence for ProvisionedHost")
if not host:
    problems.append("ProvisionedHost no longer supplies the evidence")
else:
    if "--verify" not in host or "-R=identifier" not in host:
        problems.append("ProvisionedHost does not verify the signature against the pinned identity")
    if "CDHash=" not in host:
        problems.append("ProvisionedHost does not read the bundle's cdhash back")
    if "sealed_designated_requirement(" not in host:
        problems.append("ProvisionedHost does not read the bundle's designated requirement back")
    # Where it reads that requirement from is the whole of a bypass that
    # worked. `codesign -d` prints `Executable=<bundle.path>` on stderr and
    # `-r-` prints the requirement on stdout; `bundle.path` is a manifest
    # field, and macOS filenames may contain newlines. A merged stream lets a
    # bundle staged at a path named `X\ndesignated => ...\nY.app` write its own
    # requirement into the output being parsed -- ad-hoc signed, no
    # certificate, no keychain, no privileges -- and the gate engaged on an
    # operator's own Mac.
    if "sealed_designated_requirement(&shown.stdout)" not in host:
        problems.append(
            "ProvisionedHost reads the designated requirement from a stream that also carries the "
            "manifest-supplied bundle path: a newline in that path forges the requirement"
        )
    if "vetted_bundle_path(" not in host:
        problems.append("ProvisionedHost hands the manifest's bundle path to codesign unvetted")
    # And the certificate clause has to be an *evaluation*, not a comparison:
    # `codesign --sign -` accepts `-r=`, so an ad-hoc signature can seal -- and
    # print back uncommented -- a requirement naming a certificate leaf it has
    # no certificate for. What it cannot do is satisfy one.
    if not re.search(r"-R=\{DESIGNATED_REQUIREMENT_PREFIX\}", host):
        problems.append(
            "ProvisionedHost never makes the code *satisfy* a requirement rebuilt from "
            "DESIGNATED_REQUIREMENT_PREFIX, only print one -- an ad-hoc signature prints anything"
        )

vetted = body(r"fn vetted_bundle_path\(")
if not vetted:
    problems.append("vetted_bundle_path() is gone")
elif "canonicalize" not in vetted or "reject_control_characters(" not in vetted:
    problems.append(
        "vetted_bundle_path() no longer canonicalizes the bundle path and refuses control "
        "characters in it"
    )

sealed = body(r"fn sealed_designated_requirement\(")
if not sealed:
    problems.append("sealed_designated_requirement() is gone")
elif '"# designated => "' not in sealed or "return Err" not in sealed:
    problems.append(
        "the `# designated => ` comment form is no longer refused outright -- that marker is how "
        "codesign says it *derived* the requirement instead of reading it out of the signature"
    )

leaf = body(r"pub\(crate\) fn certificate_leaf_hash\(")
if not leaf:
    problems.append("certificate_leaf_hash() is gone")
else:
    if "strip_prefix(DESIGNATED_REQUIREMENT_PREFIX)" not in leaf or "strip_suffix" not in leaf:
        problems.append(
            "certificate_leaf_hash() no longer requires the whole requirement to be image.json's "
            "sentence -- a prefix test accepts a trailing `or cdhash H\"...\"`, which an ad-hoc "
            "signature satisfies"
        )
    if "is_hash_literal(" not in leaf:
        problems.append(
            "certificate_leaf_hash() does not validate the hash it hands back into a requirement"
        )

# `bundle.executable` names the program launched inside the executor's session,
# and it is a manifest field like any other. The gate vouches for the signature
# of the bundle *directory*, so the field has to stay inside it.
if not re.search(r"components\(\)[\s\S]{0,120}Component::Normal", text):
    problems.append(
        "bundle.executable is joined onto the bundle path unchecked, so the manifest can point "
        "the dispatched program outside the signature the gate vouched for"
    )

# And `active()` — the single entry point every routed verb consults — must go
# through `resolve`, not round it. `from_manifest_value` knows nothing about
# image families and would accept any well-formed document.
active = body(r"pub fn active\(")
if not active:
    problems.append("active() is gone")
else:
    if "resolve(" not in active:
        problems.append("active() does not go through the gate")
    if "from_manifest_value(" in active:
        problems.append("active() parses the manifest directly, bypassing the gate")

print("; ".join(problems))
PY
)" || gate_routing_read=0
if ((gate_routing_read == 0)); then
  ko "\`ah\` refuses isolated mode off the managed executor image family" \
    "the check could not run: python3 exited non-zero reading ${routing_src#"$repo_root"/} — the gate was never judged, which is not the same as judging it present"
elif [[ -z "$gate_routing_problems" ]]; then
  ok "\`ah\` refuses isolated mode off the managed executor image family" \
    "active() resolves through ensure_managed_executor_image + verify_installed_bundle, against ${image_json#"$repo_root"/}'s own id/schemaVersion/mechanism/bundle identity"
else
  ko "\`ah\` refuses isolated mode off the managed executor image family" \
    "$gate_routing_problems — without the gate, macos-isolated engages on an operator's own Mac and drives their one Aqua session while reporting that it is isolated"
fi

# The MCP server must execute rather than echo, or "CLI and MCP agree" is a
# statement about two different kinds of object.
mcp_exec_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/mcp_exec.rs"
if [[ -f "$mcp_exec_src" ]] && grep -q 'provider::fetch_tree' "$mcp_exec_src"; then
  ok "the MCP server executes tools through the same provider the CLI uses" \
    "${mcp_exec_src#"$repo_root"/}"
else
  ko "the MCP server executes tools through the same provider the CLI uses" \
    "no shared provider call in ${mcp_exec_src#"$repo_root"/}"
fi

# --- the live half ----------------------------------------------------------

echo ""
echo "--- the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the executor account holds a long-lived Aqua session"
  "the fixture app runs in the isolated session"
  "the CLI reads the fixture's tree through the isolated session"
  "the CLI route fails without the isolated backend"
  "the MCP server reads the same tree through the same session"
  "the MCP payload is a tree, not an echo of the request"
  "the fixture's window has an accessibility element"
  "both trees carry every name the golden contract lists"
  "the CLI and MCP trees are identical after normalization"
  "the comparison detects a one-node difference"
)

live_skip() {
  for check in "${live_checks[@]}"; do skipped "$check" "$1"; done
  results
}

executor_connect || live_skip "$executor_skip_reason"

if vm true 2>"$work_dir/ssh.err"; then
  ok "the provisioned image is reachable" "$ssh_user@$ssh_host"
else
  ko "the provisioned image is reachable" "$(tr '\n' ' ' <"$work_dir/ssh.err")"
  for check in "${live_checks[@]:1}"; do skipped "$check" "image unreachable"; done
  results
fi

account="$(json_get account.name)"
bundle_exec="$(json_get bundle.path)/$(json_get bundle.executable)"
manifest="$(json_get manifestPath)"
account_uid="$(vm "id -u $account" 2>/dev/null | tr -d '\r\n')"
if [[ -z "$account_uid" ]]; then
  ko "the executor account holds a long-lived Aqua session" "no $account account"
  for check in "${live_checks[@]:2}"; do skipped "$check" "no $account account"; done
  results
fi

# The session is an image property now, so it is *observed*, not configured.
# Poll rather than sample once: a guest that has just booted is still starting
# the session's services.
gui_state=""
for _ in $(seq 1 48); do
  gui_state="$(vm "sudo launchctl print gui/$account_uid 2>&1 | head -1" 2>/dev/null)"
  grep -q "gui/$account_uid = {" <<<"$gui_state" && break
  sleep 5
done
console_user="$(vm "echo 'show State:/Users/ConsoleUser' | scutil 2>/dev/null | awk '/kCGSSessionUserNameKey/ {print \$3; exit}'" 2>/dev/null | tr -d '\r\n')"
if grep -q "gui/$account_uid = {" <<<"$gui_state" && [[ "$console_user" == "$account" ]]; then
  ok "the executor account holds a long-lived Aqua session" \
    "gui/$account_uid up, console user is $console_user"
else
  ko "the executor account holds a long-lived Aqua session" \
    "gui: $(tr '\n' ' ' <<<"$gui_state"); console user: ${console_user:-<none>}"
  for check in "${live_checks[@]:2}"; do skipped "$check" "no Aqua session"; done
  results
fi

# --- stage and launch the fixture into that session --------------------------

stage_fixture || {
  ko "the fixture app runs in the isolated session" "staging failed; see ${work_dir#"$repo_root"/}/staging.log"
  for check in "${live_checks[@]:3}"; do skipped "$check" "fixture unavailable"; done
  results
}

launch_fixture
fixture_pid="$(vm "pgrep -f '$fixture_app' | head -1" 2>/dev/null | tr -d '\r\n')"
if [[ -n "$fixture_pid" ]]; then
  ok "the fixture app runs in the isolated session" "pid $fixture_pid, launched with launchctl asuser $account_uid"
else
  ko "the fixture app runs in the isolated session" "no fixture process"
  for check in "${live_checks[@]:4}"; do skipped "$check" "no fixture"; done
  results
fi

# --- the CLI route -----------------------------------------------------------

isolated_env="AH_DESKTOP_SESSION_BACKEND=macos-isolated AH_MACOS_ISOLATED_MANIFEST=$manifest"

# Read until the tree settles, rather than reading once and hoping.
#
# An AppKit application answers accessibility queries before its view hierarchy
# has finished coming up: a read taken moments after launch can be a node short
# of the tree the same, unchanged application vends a second later. The MCP read
# below necessarily happens after this one, so comparing an *unsettled* CLI read
# against it reports a one-node difference on every run — a defect of this test,
# not a disagreement between the two entry points. A fixed sleep only moves the
# race; polling removes it. Two consecutive reads that normalize identically are
# the settling criterion, and the settled payload is what the comparison below
# uses.
#
# This is only ever allowed to make the test *stricter*: it never retries a
# failed read into a passing one — a read that does not settle is reported as
# such, with its last payload left on disk.
normalize="$repo_root/tests/computer-use/support/normalize_tree.py"
cli_prev="$work_dir/cli-previous-normalized.json"
cli_settled=0
: >"$cli_prev"
for _ in $(seq 1 20); do
  cli_out="$(vm "sudo env $isolated_env $bundle_exec desktop tree --app $fixture_name --json" 2>"$work_dir/cli.err")"
  printf '%s\n' "$cli_out" >"$work_dir/cli-tree.json"
  if ! python3 "$normalize" "$work_dir/cli-tree.json" >"$work_dir/cli-this-normalized.json" 2>/dev/null; then
    sleep 3
    continue
  fi
  if [[ -s "$cli_prev" ]] && cmp -s "$cli_prev" "$work_dir/cli-this-normalized.json"; then
    cli_settled=1
    break
  fi
  cp "$work_dir/cli-this-normalized.json" "$cli_prev"
  sleep 3
done

if ((cli_settled == 1)); then
  nodes="$(python3 "$normalize" --count "$work_dir/cli-tree.json")"
  ok "the CLI reads the fixture's tree through the isolated session" \
    "$nodes nodes, stable across two consecutive reads"
else
  ko "the CLI reads the fixture's tree through the isolated session" \
    "$(tr '\n' ' ' <"$work_dir/cli.err" | cut -c1-200); see ${work_dir#"$repo_root"/}/cli-tree.json"
  for check in "${live_checks[@]:4}"; do skipped "$check" "no settled CLI tree"; done
  results
fi

# The anti-vacuity control for the route. Without the isolated backend the macOS
# provider goes to Appium Mac2, whose WebDriverAgentMac is XCTest and needs a
# full Xcode this image does not carry. If this *succeeds*, the isolated session
# is not what produced the tree above and the whole result is meaningless.
control_out="$(vm "sudo $bundle_exec desktop tree --app $fixture_name --json" 2>&1)"
printf '%s\n' "$control_out" >"$work_dir/cli-no-backend.log"
if python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$work_dir/cli-no-backend.log" 2>/dev/null; then
  ko "the CLI route fails without the isolated backend" \
    "the current-user path returned a tree too, so the isolated route is not the discriminator"
else
  ok "the CLI route fails without the isolated backend" \
    "$(tr '\n' ' ' <<<"$control_out" | cut -c1-90)"
fi

# --- the MCP route -----------------------------------------------------------

mcp_request="{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"desktop_get_tree\",\"arguments\":{\"app\":\"$fixture_name\"}}}"
mcp_out="$(vm "printf '%s\n' '$mcp_request' | sudo env $isolated_env $bundle_exec desktop mcp-server --stdio" 2>"$work_dir/mcp.err")"
printf '%s\n' "$mcp_out" >"$work_dir/mcp-response.json"
if python3 - "$work_dir/mcp-response.json" "$work_dir/mcp-tree.json" <<'PY'; then
import json, sys
envelope = json.load(open(sys.argv[1]))
if "error" in envelope:
    raise SystemExit(f"JSON-RPC error: {envelope['error']}")
text = envelope["result"]["content"][0]["text"]
json.dump(json.loads(text), open(sys.argv[2], "w"))
PY
  ok "the MCP server reads the same tree through the same session" \
    "tools/call returned a payload"
else
  ko "the MCP server reads the same tree through the same session" \
    "$(tr '\n' ' ' <<<"$mcp_out" | cut -c1-200); see ${work_dir#"$repo_root"/}/mcp-response.json"
  for check in "${live_checks[@]:6}"; do skipped "$check" "no MCP tree"; done
  results
fi

# Before M3.c the server echoed the parsed DesktopRequest. That echo is JSON and
# would survive the parse above, so the shape is asserted by name.
if python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
raise SystemExit(0 if ("role" in doc and "children" in doc and "type" not in doc) else 1)
' "$work_dir/mcp-tree.json"; then
  ok "the MCP payload is a tree, not an echo of the request" "role/children present"
else
  ko "the MCP payload is a tree, not an echo of the request" \
    "$(head -c 200 "$work_dir/mcp-tree.json")"
fi

# --- the comparison ----------------------------------------------------------

# The window element is asserted separately from the golden-contract names
# below, because the two say different things when they fail and conflating them
# sends the reader to the wrong place.
#
# "The entry points disagree" is a contract regression in this repository. "The
# application has no AXWindow" is not: on a *freshly built* image it does have
# one, and the whole contract is reachable beneath it. When this check fails,
# every application's AXWindows answers `count = 1` with an element CFEqual to
# the application itself, returning kAXErrorAttributeUnsupported (-25205) for
# position, size and subrole. That shape means the executor account's Aqua
# session is not its **first** post-provisioning console login, and there are
# two ways to get there:
#
#   * the guest was provisioned after that account had already reached the login
#     window, so Setup Assistant suppression never landed; or
#   * the guest was booted more than once after provisioning. The provisioner
#     contains no `reboot` and no `shutdown -r`, so exactly *one* reboot belongs
#     between provisioning and measuring. A second console login reproduces this
#     failure shape.
#
# Do not diagnose it by looking for a `Setup Assistant`/`MiniBuddy` process: in
# the second case there is none, and an earlier version of this message said
# there was. The fix is the same either way — delete the guest and build a fresh
# one with build-macos-executor-image.sh, then reboot it once. It is never a
# reason to debug the AXUIElement reader. See M3.c's Implementation Details.
if python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
for child in doc.get("children", []):
    if child.get("role") in ("frame", "window") and child.get("bounds"):
        raise SystemExit(0)
raise SystemExit(1)
' "$work_dir/cli-tree.json"; then
  ok "the fixture's window has an accessibility element" \
    "a window child with bounds is present"
else
  ko "the fixture's window has an accessibility element" \
    "no window child with bounds; AXWindows[0] is CFEqual to the application element (-25205 for position/size), which means this is not the executor account's first post-provisioning console login — either the guest was provisioned after that account had already logged in, or it has been booted more than once since (the provisioner never reboots, so exactly one reboot belongs between provisioning and measuring). A Setup Assistant process need not be present. Delete this guest and build a fresh one with build-macos-executor-image.sh, then reboot it once"
fi

golden_missing=""
while IFS= read -r control; do
  [[ -z "$control" ]] && continue
  for file in "$work_dir/cli-tree.json" "$work_dir/mcp-tree.json"; do
    grep -qF "\"$control\"" "$file" || golden_missing+=" '$control'(${file##*/})"
  done
done <<<"$(golden_control_names)"
if [[ -z "$golden_missing" ]]; then
  ok "both trees carry every name the golden contract lists" \
    "$(golden_control_names | grep -c .) names, in both payloads"
else
  ko "both trees carry every name the golden contract lists" "missing:$golden_missing"
fi

python3 "$repo_root/tests/computer-use/support/normalize_tree.py" \
  "$work_dir/cli-tree.json" >"$work_dir/cli-normalized.json"
python3 "$repo_root/tests/computer-use/support/normalize_tree.py" \
  "$work_dir/mcp-tree.json" >"$work_dir/mcp-normalized.json"
if diff -q "$work_dir/cli-normalized.json" "$work_dir/mcp-normalized.json" >/dev/null 2>&1; then
  ok "the CLI and MCP trees are identical after normalization" \
    "$(wc -c <"$work_dir/cli-normalized.json" | tr -d ' ') bytes, byte for byte"
else
  ko "the CLI and MCP trees are identical after normalization" \
    "$(diff "$work_dir/cli-normalized.json" "$work_dir/mcp-normalized.json" | head -6 | tr '\n' ' ')"
fi

# The control for the comparison. Perturb one node name in the CLI payload and
# require the same normalize-and-diff to notice: a comparison that cannot fail
# is not evidence that the two entry points agree.
python3 "$repo_root/tests/computer-use/support/normalize_tree.py" \
  --perturb "$work_dir/cli-tree.json" >"$work_dir/cli-perturbed.json"
if diff -q "$work_dir/cli-perturbed.json" "$work_dir/mcp-normalized.json" >/dev/null 2>&1; then
  ko "the comparison detects a one-node difference" \
    "a perturbed tree still compared equal, so the comparison proves nothing"
else
  ok "the comparison detects a one-node difference" \
    "one renamed node is enough to make the diff fail"
fi

results
