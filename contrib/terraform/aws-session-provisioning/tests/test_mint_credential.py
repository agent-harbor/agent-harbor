#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The minting recipe (scripts/mint-credential.sh) keeps the secret out of
files, arguments and environments (AWC-AREQ2, AWC-AREQ8, AWC-AREQ9).

The real script runs under the real bash, coreutils and openssl, with
recording stand-ins for the `aws` and `ah` CLIs first on PATH. Each
stand-in records its arguments and its environment; `ah` also records what
it reads on stdin (that is the vault's side). After a run, the test scans
every recorded argument list and environment, the script's own output, and
every file under the run's HOME, TMPDIR and working directory for the
secret (the access key's secret half, or the Roles Anywhere private key),
and checks the payload `ah` received.

Mocks (allowed_mocks): `aws` and `ah` are stand-ins. The recipe must never
run against a real account in a test (it creates a real credential, and no
account exists before AWC-AREQ10's checks pass), and `ah credentials push
--kind aws-provisioner --account <label> --from-stdin` is AWP1's (the
interface is confirmed by the manager 2026-11-25; the command is not built
yet); the stand-in for `ah` accepts exactly that interface, and the test
asserts that each mint calls it exactly so, once, with the secret only on
stdin. `aws` emulates the IAM and ACM
PCA calls the script makes (it really signs the CSR, with a throwaway CA, so
the script's own certificate-matches-key check runs on a real certificate).
`openssl` is real; a pass-through wrapper only records its arguments and
environment before running it.

Covered: the static key and both Roles Anywhere signers (ACM PCA and
--sign-command) succeed with a clean scan and a complete payload. Negative
controls: a vault failure deletes the minted key again and fails; a user that
already has a key, and an enabled AWS CLI history, are refused before
anything is created. Vacuity guard: the scan finds the secret in the vault's
stdin capture and in a deliberately planted file. Falsifying mutations: a
copy of the script that passes the payload as an argument, one that writes
it to a temporary file, and one that keeps the key when the vault refuses
it must each be caught.

Usage: tests/run.sh mint
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE.parent / "scripts" / "mint-credential.sh"
ROLE = "arn:aws:iam::123456789012:role/agent-harbor/agent-harbor-provisioner"
USER = "agent-harbor-provisioner-key"

FAKE_AWS = r'''#!/usr/bin/env bash
# Stand-in for the AWS CLI (see test_mint_credential.py). Records argv and env.
set -euo pipefail
state="$FAKE_STATE"
shopt -s nullglob; recorded=("$state"/calls/*.argv); n=${#recorded[@]}
printf '%s\0' "aws" "$@" > "$state/calls/$n.argv"
env > "$state/calls/$n.env"
case "$1 $2" in
  "configure get")
    [[ -n "${FAKE_CLI_HISTORY:-}" ]] && { echo "$FAKE_CLI_HISTORY"; exit 0; }
    exit 1 ;;
  "sts get-caller-identity") echo 123456789012 ;;
  "iam list-access-keys") echo "${FAKE_EXISTING_KEYS:-}" ;;
  "iam create-access-key")
    id="AKIA$(head -c 64 /dev/urandom | base64 | tr -dc 'A-Z0-9' | head -c 16)"
    secret="$(head -c 64 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 36)/T+z"
    # AWS's side of the key: kept for the test to know what to look for.
    printf '%s\n%s\n' "$id" "$secret" > "$state/truth/key"
    printf '{\n    "AccessKey": {\n        "UserName": "%s",\n        "AccessKeyId": "%s",\n        "Status": "Active",\n        "SecretAccessKey": "%s",\n        "CreateDate": "2026-11-25T12:00:00+00:00"\n    }\n}\n' "agent-harbor-provisioner-key" "$id" "$secret" ;;
  "iam delete-access-key") : ;;
  "acm-pca issue-certificate")
    cat > "$state/truth/csr.pem"   # the CSR is public
    openssl x509 -req -in "$state/truth/csr.pem" -CA "$state/truth/ca.pem" -CAkey "$state/truth/ca.key" \
      -days 1 -out "$state/truth/cert.pem" 2>/dev/null
    echo "arn:aws:acm-pca:us-east-1:123456789012:certificate-authority/ca/certificate/c1" ;;
  "acm-pca wait") : ;;
  "acm-pca get-certificate")
    if [[ " $* " == *" CertificateChain "* ]]; then cat "$state/truth/ca.pem"; else cat "$state/truth/cert.pem"; fi ;;
  *) echo "fake aws: unexpected call: $*" >&2; exit 64 ;;
esac
'''

FAKE_AH = r'''#!/usr/bin/env bash
# Stand-in for ah (see test_mint_credential.py). Records argv, env and stdin.
set -euo pipefail
state="$FAKE_STATE"
shopt -s nullglob; recorded=("$state"/calls/*.argv); n=${#recorded[@]}
printf '%s\0' "ah" "$@" > "$state/calls/$n.argv"
env > "$state/calls/$n.env"
cat > "$state/vault/stdin-$n"
exit "${FAKE_AH_EXIT:-0}"
'''

OPENSSL_RECORDER = r'''#!/usr/bin/env bash
# Pass-through: records argv and env, then runs the real openssl.
state="$FAKE_STATE"
shopt -s nullglob; recorded=("$state"/calls/*.argv); n=${#recorded[@]}
printf '%s\0' "openssl" "$@" > "$state/calls/$n.argv"
env > "$state/calls/$n.env"
exec "$REAL_OPENSSL" "$@"
'''


class Run:
    def __init__(self, tools: Path, parent: Path, script: Path = SCRIPT, **fake_env: str) -> None:
        self.dir = Path(tempfile.mkdtemp(prefix="mint-", dir=parent))
        self.state = self.dir / "state"
        for d in ("calls", "truth", "vault"):
            (self.state / d).mkdir(parents=True)
        self.home, self.tmp, self.cwd, self.bin = (self.dir / d for d in ("home", "tmp", "cwd", "bin"))
        for d in (self.home, self.tmp, self.cwd, self.bin):
            d.mkdir()
        mint_env = tools / "mint-env" / "bin"
        for name, text in (("aws", FAKE_AWS), ("ah", FAKE_AH), ("openssl", OPENSSL_RECORDER)):
            p = self.bin / name
            p.write_text(text)
            p.chmod(0o755)
        # A throwaway CA for the fake ACM PCA and the --sign-command signer.
        subprocess.run([str(mint_env / "openssl"), "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
                        "-nodes", "-keyout", str(self.state / "truth" / "ca.key"), "-out", str(self.state / "truth" / "ca.pem"),
                        "-days", "1", "-subj", "/CN=test-ca"], check=True, capture_output=True)
        self.env = {
            "PATH": f"{self.bin}:{mint_env}",
            "HOME": str(self.home),
            "TMPDIR": str(self.tmp),
            "FAKE_STATE": str(self.state),
            "REAL_OPENSSL": str(mint_env / "openssl"),
            "AWS_PROFILE": "agent-harbor-admin",
            **fake_env,
        }
        self.script = script

    def run(self, *args: str) -> subprocess.CompletedProcess:
        self.proc = subprocess.run([str(self.env["PATH"].split(":")[1] + "/bash"), str(self.script), *args],
                                   cwd=self.cwd, env=self.env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
        return self.proc

    def call_map(self) -> dict[int, list[str]]:
        return {int(f.stem): f.read_bytes().decode().split("\0")[:-1] for f in (self.state / "calls").glob("*.argv")}

    def calls(self) -> list[list[str]]:
        m = self.call_map()
        return [m[k] for k in sorted(m)]

    def vault_inputs(self) -> list[str]:
        return [p.read_text() for p in sorted((self.state / "vault").glob("stdin-*"))]

    def truth_key(self) -> tuple[str, str]:
        key_id, secret = (self.state / "truth" / "key").read_text().split("\n")[:2]
        return key_id, secret

    def leaks(self, needle: str) -> list[str]:
        """Every place outside the vault's stdin and AWS's own state where
        `needle` appears."""
        found = []
        for f in (self.state / "calls").iterdir():
            if needle in f.read_bytes().decode(errors="replace"):
                found.append(f"{'arguments' if f.suffix == '.argv' else 'environment'} of call {f.stem} "
                             f"({self.call_map().get(int(f.stem), ['?'])[0]})")
        for root in (self.home, self.tmp, self.cwd):
            for f in root.rglob("*"):
                if f.is_file() and needle in f.read_bytes().decode(errors="replace"):
                    found.append(f"file {f}")
        if needle in self.proc.stdout or needle in self.proc.stderr:
            found.append("the script's output")
        return found


def pem_body_line(pem: str) -> str:
    """A distinctive line of a PEM body (long enough to be unique)."""
    lines = [line for line in pem.splitlines() if line and not line.startswith("-----")]
    return max(lines, key=len)


def mutate(src: Path, dest_dir: Path, old: str, new: str) -> Path:
    text = src.read_text()
    if text.count(old) != 1:
        raise AssertionError(f"mutation anchor occurs {text.count(old)} times: {old!r}")
    dest = dest_dir / "mint-credential.sh"
    dest.write_text(text.replace(old, new))
    dest.chmod(0o755)
    return dest


def push_argv(label: str) -> list[str]:
    """The vault push command confirmed by the manager 2026-11-25 (AWP1
    implements it); the secret is never an argument."""
    return ["ah", "credentials", "push", "--kind", "aws-provisioner", "--account", label, "--from-stdin"]


STATIC_ARGS = ("static-key", "--user", USER, "--label", "aws-dev", "--role-arn", ROLE)
PUSH_LINE = '''  printf '%s' "$payload" | "$AH" credentials push --kind aws-provisioner --account "$label" --from-stdin'''


def main() -> int:
    tools = Path(sys.argv[1] if len(sys.argv) > 1 else os.environ.get("AWS_MODULE_TEST_TOOLS", ""))
    if not (tools / "mint-env" / "bin" / "openssl").exists():
        print("tools path missing: run through tests/run.sh")
        return 2
    parent = Path(tempfile.mkdtemp(prefix="aws-module-mint-"))
    log = parent / "test_mint_credential.log"
    problems: list[str] = []
    notes: list[str] = []

    def expect(cond: bool, what: str) -> None:
        notes.append(f"{'ok  ' if cond else 'FAIL'} {what}")
        if not cond:
            problems.append(what)

    # --- static key, success ---
    r = Run(tools, parent)
    p = r.run(*STATIC_ARGS)
    expect(p.returncode == 0, f"static key: exit 0 (got {p.returncode}: {p.stderr.strip()[-300:]})")
    if p.returncode == 0:
        key_id, secret = r.truth_key()
        inputs = r.vault_inputs()
        expect(len(inputs) == 1, "static key: one vault push")
        payload = json.loads(inputs[0]) if inputs else {}
        expect(payload.get("secret_access_key") == secret and payload.get("access_key_id") == key_id,
               "static key: the vault received the key and its secret")
        expect(payload.get("kind") == "aws-provisioner" and payload.get("role_arn") == ROLE and payload.get("account_id") == "123456789012",
               "static key: the payload names the kind, the role and the account")
        # Vacuity guard: the scan sees the secret where it legitimately is,
        # and finds a planted copy.
        expect(secret in inputs[0], "vacuity guard: the secret is in the vault's stdin capture")
        planted = r.tmp / "planted"
        planted.write_text(f"x{secret}x")
        expect(any("planted" in leak for leak in r.leaks(secret)), "vacuity guard: the scan finds a planted copy")
        planted.unlink()
        leaks = r.leaks(secret)
        expect(not leaks, f"static key: the secret is nowhere else (found: {leaks})")
        argvs = [c for c in r.calls()]
        expect([c for c in argvs if c[0] == "ah"] == [push_argv("aws-dev")],
               "static key: ah is called once, exactly as ah credentials push --kind aws-provisioner --account <label> --from-stdin")
        expect(not any(c[:3] == ["aws", "iam", "delete-access-key"] for c in argvs), "static key: nothing deleted on success")

    # --- negative control: the vault refuses -> the key is deleted again ---
    r = Run(tools, parent, FAKE_AH_EXIT="3")
    p = r.run(*STATIC_ARGS)
    expect(p.returncode != 0, "vault failure: the script fails")
    if (r.state / "truth" / "key").exists():
        key_id, secret = r.truth_key()
        expect(["aws", "iam", "delete-access-key", "--user-name", USER, "--access-key-id", key_id, "--no-cli-pager"] in r.calls(),
               "vault failure: the minted key is deleted again")
        expect(not r.leaks(secret), "vault failure: the secret is nowhere else")
    else:
        problems.append("vault failure: no key was minted")

    # --- negative controls: refused before anything is created ---
    for label, env in (("existing key", {"FAKE_EXISTING_KEYS": "AKIAEXISTINGKEY00001"}), ("cli history", {"FAKE_CLI_HISTORY": "enabled"})):
        r = Run(tools, parent, **env)
        p = r.run(*STATIC_ARGS)
        expect(p.returncode != 0, f"{label}: refused")
        expect(not any(c[:3] == ["aws", "iam", "create-access-key"] for c in r.calls()), f"{label}: no key created")

    # --- Roles Anywhere, both signers ---
    sign_cmd = 'openssl x509 -req -CA "$FAKE_STATE/truth/ca.pem" -CAkey "$FAKE_STATE/truth/ca.key" -days 1 2>/dev/null'
    ra_common = ("roles-anywhere", "--label", "aws-dev-ra", "--subject-cn", "agent-harbor-provisioner", "--role-arn", ROLE,
                 "--trust-anchor-arn", "arn:aws:rolesanywhere:us-east-1:123456789012:trust-anchor/ta",
                 "--profile-arn", "arn:aws:rolesanywhere:us-east-1:123456789012:profile/pr")
    for label, extra in (("pca", ("--acm-pca-arn", "arn:aws:acm-pca:us-east-1:123456789012:certificate-authority/ca")),
                         ("sign-command", ("--sign-command", sign_cmd))):
        r = Run(tools, parent)
        p = r.run(*ra_common, *extra)
        expect(p.returncode == 0, f"roles anywhere ({label}): exit 0 (got {p.returncode}: {p.stderr.strip()[-300:]})")
        inputs = r.vault_inputs()
        if p.returncode != 0 or len(inputs) != 1:
            problems.append(f"roles anywhere ({label}): no vault push")
            continue
        expect([c for c in r.calls() if c[0] == "ah"] == [push_argv("aws-dev-ra")],
               f"roles anywhere ({label}): ah is called once, exactly as the confirmed push command")
        payload = json.loads(inputs[0])
        key = payload.get("private_key_pem", "")
        expect("PRIVATE KEY" in key and "BEGIN CERTIFICATE" in payload.get("certificate_pem", ""),
               f"roles anywhere ({label}): the vault received the key and the certificate")
        # The certificate is for the key (checked independently of the script).
        real = str(tools / "mint-env" / "bin" / "openssl")
        cert_pub = subprocess.run([real, "x509", "-noout", "-pubkey"], input=payload["certificate_pem"], capture_output=True, text=True).stdout
        key_pub = subprocess.run([real, "pkey", "-pubout"], input=key, capture_output=True, text=True).stdout
        expect(cert_pub and cert_pub == key_pub, f"roles anywhere ({label}): the certificate matches the key")
        leaks = r.leaks(pem_body_line(key))
        expect(not leaks, f"roles anywhere ({label}): the private key is nowhere else (found: {leaks})")

    # --- falsifying mutations ---
    mut = Path(tempfile.mkdtemp(prefix="mutations-", dir=parent))
    cases = {
        "argv": PUSH_LINE.replace('--from-stdin', '--secret "$payload"').replace("printf '%s' \"$payload\" | ", ""),
        "file": '''  printf '%s' "$payload" > "${TMPDIR:-/tmp}/payload.json"\n  "$AH" credentials push --kind aws-provisioner --account "$label" --from-file "${TMPDIR:-/tmp}/payload.json"''',
    }
    for name, new in cases.items():
        d = mut / name
        d.mkdir()
        script = mutate(SCRIPT, d, PUSH_LINE, new)
        r = Run(tools, parent, script=script)
        r.run(*STATIC_ARGS)
        if (r.state / "truth" / "key").exists():
            _, secret = r.truth_key()
            leaks = r.leaks(secret)
            expect(bool(leaks), f"falsifying mutation ({name}): the leak is caught ({leaks})")
        else:
            problems.append(f"falsifying mutation ({name}): no key minted")
    d = mut / "keep"
    d.mkdir()
    script = mutate(SCRIPT, d, '''    "$AWS" iam delete-access-key --user-name "$user" --access-key-id "$key_id" --no-cli-pager ||
      die''', '''    true ||
      die''')
    r = Run(tools, parent, script=script, FAKE_AH_EXIT="3")
    r.run(*STATIC_ARGS)
    deleted = any(c[:3] == ["aws", "iam", "delete-access-key"] for c in r.calls())
    expect(not deleted, "falsifying mutation (keep the key on failure): the missing delete is caught")

    log.write_text("\n".join(notes) + "\n")
    if problems:
        print(f"test_mint_credential: FAILED ({len(problems)})")
        for prob in problems:
            print(f"  - {prob}")
        print(f"  log: {log} ({log.stat().st_size} bytes)")
        return 1
    shutil.rmtree(mut, ignore_errors=True)
    print(f"test_mint_credential: passed ({len(notes)} checks; log: {log})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
