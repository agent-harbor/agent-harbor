#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Register an embed key and mint a transaction entirely from OUTSIDE the lane.

M32's last deliverable: *"The lane drives it end to end for an external caller.
… registers a key it generated itself, mints a transaction against it … all
from outside the lane process, which is the configuration both consumers run
in."*

WHY THIS SCRIPT EXISTS AT ALL, AND WHY IT IS NOT A RUST TEST
------------------------------------------------------------

`ah-platform-dev-serve` already has in-process tests that mint a transaction.
They cannot answer the question this script answers. Until M32 the only caller
that could complete a flow was one holding the lane's own `Demonstrator`, whose
private half has no accessor -- "usable by this process and unexportable from
it". So every green test proved something about an in-process caller, and the
two consumers of this surface (`codetracer-pm`'s WD8 grant row and isonim's
agent-boundary suite) are separate processes.

This script holds a key the lane has never seen. If it can register that key and
mint a transaction bound to it, then an external client can start a flow -- which
is the whole of what M32 set out to make true.

WHAT IT DOES NOT DO
-------------------

It stops at the mint. Completing the grant needs the consent and callback legs
and a completion nonce, which is the consuming rows' work, not this script's.
The mint is the step that was impossible.

THE WIRE FORMAT IS COPIED FROM THE SERVER, NOT GUESSED
------------------------------------------------------

Every string below is taken from `ah-platform-api`:

  * the protected header is `CanonicalEnvelope::canonical_protected_header_json`
    -- `{"alg":"ES256","jwk":<jwk>,"typ":"dpop+jwt"}`, in that member order
  * the JWK is `PublicJwk::canonical_json` --
    `{"crv":"P-256","kty":"EC","x":"…","y":"…"}`
  * the payload is `EmbedKeyRegistrationEnvelope::canonical_payload_json`, whose
    member order is fixed by a `format!` and is NOT alphabetical
  * the signing input is `BASE64URL(header) || "." || BASE64URL(payload)`
  * the proof travels in the `dpop` HEADER, not the body (`PROOF_HEADER`)

Member order and spacing matter: the server re-renders the canonical form and
verifies the signature over ITS rendering, so a byte that differs anywhere is a
refusal with no further explanation. That is deliberate on the server's side and
is why these strings are assembled by hand here rather than with `json.dumps`,
whose separators and key order are not the server's.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.asymmetric.utils import decode_dss_signature
from cryptography.hazmat.primitives import hashes


def b64url(raw: bytes) -> str:
    """Base64url with no padding, which is what the server's codec emits."""
    return base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")


def canonical_jwk(public_numbers: ec.EllipticCurvePublicNumbers) -> str:
    """`PublicJwk::canonical_json`, member for member."""
    x = b64url(public_numbers.x.to_bytes(32, "big"))
    y = b64url(public_numbers.y.to_bytes(32, "big"))
    return '{"crv":"P-256","kty":"EC","x":"%s","y":"%s"}' % (x, y)


def escape(value: str) -> str:
    """The server's `escape`: enough to keep a crafted value from forging members.

    `top_origin` is attacker-influenced on the server's side, so it escapes
    before interpolating. The same treatment here keeps the two renderings
    identical for any value this script is given.
    """
    return value.replace("\\", "\\\\").replace('"', '\\"')


def canonical_payload(
    client_id: str,
    channel_id: str,
    embed_nonce: str,
    top_origin: str,
    origin_policy_version: int,
    jwk: str,
    code_challenge: str,
    iat: int,
    exp: int,
) -> str:
    """`EmbedKeyRegistrationEnvelope::canonical_payload_json`, in ITS order."""
    return (
        '{"client_id":"%s","channel_id":"%s","embed_nonce":"%s","top_origin":"%s",'
        '"origin_policy_version":%d,"public_jwk":%s,"code_challenge":"%s",'
        '"iat":%d,"exp":%d}'
    ) % (
        escape(client_id),
        escape(channel_id),
        escape(embed_nonce),
        escape(top_origin),
        origin_policy_version,
        jwk,
        escape(code_challenge),
        iat,
        exp,
    )


def raw_es256(key: ec.EllipticCurvePrivateKey, signing_input: bytes) -> bytes:
    """A 64-byte `r || s` signature.

    `cryptography` returns DER; the server reads `p256::ecdsa::Signature::
    to_bytes()`, which is the fixed-width concatenation. A DER blob here is
    simply a bad signature, and the refusal would say nothing about why.
    """
    der = key.sign(signing_input, ec.ECDSA(hashes.SHA256()))
    r, s = decode_dss_signature(der)
    return r.to_bytes(32, "big") + s.to_bytes(32, "big")


def post(url: str, headers: dict[str, str]) -> tuple[int, str]:
    request = urllib.request.Request(url, data=b"", method="POST")
    for name, value in headers.items():
        request.add_header(name, value)
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return response.status, response.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as error:
        return error.code, error.read().decode("utf-8", "replace")


def get(url: str, headers: dict[str, str]) -> tuple[int, str]:
    request = urllib.request.Request(url, method="GET")
    for name, value in headers.items():
        request.add_header(name, value)
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return response.status, response.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as error:
        return error.code, error.read().decode("utf-8", "replace")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--canonical", default="127.0.0.1:19510")
    parser.add_argument("--relay", default="127.0.0.1:19511")
    parser.add_argument("--client", default="ide-codetracer")
    parser.add_argument("--embed-origin", default="https://ide.codetracer.test")
    parser.add_argument("--relay-origin", default="https://embed.agent-harbor.test")
    # Unique per run, because the registration row's replay cache is keyed on
    # `{client_id, channel_id, embed_nonce}`: a fixed pair makes the SECOND run
    # answer `tp_replay_detected`, which is the row working as declared and not
    # a defect. Measured the hard way on 2026-12-09.
    parser.add_argument("--channel-id", default=None)
    parser.add_argument("--embed-nonce", default=None)
    parser.add_argument("--now", type=int, default=None)
    args = parser.parse_args()

    now = args.now if args.now is not None else int(time.time())
    run_tag = b64url(hashlib.sha256(("%s-%s" % (now, id(parser))).encode()).digest())[:12]
    if args.channel_id is None:
        args.channel_id = "external-channel-%s" % run_tag
    if args.embed_nonce is None:
        args.embed_nonce = "external-nonce-%s" % run_tag

    # A key the lane has never seen. This is the point of the script.
    key = ec.generate_private_key(ec.SECP256R1())
    jwk = canonical_jwk(key.public_key().public_numbers())

    code_verifier = "external-mint-verifier-0123456789"
    code_challenge = b64url(hashlib.sha256(code_verifier.encode("ascii")).digest())

    header = '{"alg":"ES256","jwk":%s,"typ":"dpop+jwt"}' % jwk
    payload = canonical_payload(
        args.client,
        args.channel_id,
        args.embed_nonce,
        args.embed_origin,
        1,  # OriginPolicyVersion::INITIAL
        jwk,
        code_challenge,
        now,
        now + 300,
    )
    signing_input = ("%s.%s" % (b64url(header.encode()), b64url(payload.encode()))).encode(
        "ascii"
    )
    compact = "%s.%s" % (signing_input.decode("ascii"), b64url(raw_es256(key, signing_input)))

    print("step 1: register the key this process generated")
    status, body = post(
        "http://%s/tp/%s/embed-key/register" % (args.relay, args.client),
        {"dpop": compact, "Origin": args.relay_origin, "content-type": "application/json"},
    )
    print("  status=%s body=%s" % (status, body[:300]))
    if status != 200:
        print("FAILED: registration refused; nothing further can be driven")
        return 1
    try:
        binding_id = json.loads(body)["embed_key_binding_id"]
    except Exception as error:  # noqa: BLE001 - the body is the diagnostic
        print("FAILED: no embed_key_binding_id in the response (%s)" % error)
        return 1
    print("  binding_id=%s" % binding_id)

    print("step 2: mint a transaction bound to it (top-level, no Origin header)")
    query = "embed_key_binding_id=%s&channel_id=%s&embed_nonce=%s" % (
        urllib.parse.quote(binding_id),
        urllib.parse.quote(args.channel_id),
        urllib.parse.quote(args.embed_nonce),
    )
    status, body = get(
        "http://%s/tp/%s/transaction/new?%s" % (args.canonical, args.client, query), {}
    )
    print("  status=%s body=%s" % (status, body[:300]))
    if status != 200:
        print("FAILED: the mint refused a binding this process registered")
        return 1
    if "state=" not in body:
        print("FAILED: the minted document carries no state")
        return 1
    minted_state = body.split("state=", 1)[1].split('"', 1)[0]
    print("  state=%s" % minted_state)

    # ---- CONTROL 1: a binding id the lane never issued ---------------------
    #
    # Without this the pass above is satisfiable by a mint that ignores the
    # binding id entirely, which is precisely the defect M32 exists to remove:
    # before it, `AhOwnedCallback` could carry a binding nothing registered.
    print("control 1: a binding id the lane never issued must NOT mint")
    forged = b64url(hashlib.sha256(b"never-registered").digest())[:22]
    status, _ = get(
        "http://%s/tp/%s/transaction/new?embed_key_binding_id=%s&channel_id=%s&embed_nonce=%s"
        % (
            args.canonical,
            args.client,
            urllib.parse.quote(forged),
            urllib.parse.quote(args.channel_id),
            urllib.parse.quote(args.embed_nonce),
        ),
        {},
    )
    print("  status=%s" % status)
    if status == 200:
        print("FAILED: a forged binding id minted a transaction, so the mint ignores the id")
        return 1

    # ---- CONTROL 2: the right binding, the WRONG flow ----------------------
    #
    # Same registered binding, a different `embed_nonce`. This is the arm that
    # shows the comparison is against the facts the caller PRESENTS: if the
    # server read the nonce off the binding instead, this would mint and a page
    # holding only a leaked binding id would be enough.
    print("control 2: the registered binding under a different embed_nonce must NOT mint")
    status, _ = get(
        "http://%s/tp/%s/transaction/new?embed_key_binding_id=%s&channel_id=%s&embed_nonce=%s"
        % (
            args.canonical,
            args.client,
            urllib.parse.quote(binding_id),
            urllib.parse.quote(args.channel_id),
            urllib.parse.quote(args.embed_nonce + "-elsewhere"),
        ),
        {},
    )
    print("  status=%s" % status)
    if status == 200:
        print("FAILED: a binding replayed into another flow minted, so the nonce is not compared")
        return 1

    print(
        "PASSED: an external process registered a key and minted a transaction against it, "
        "and both controls were refused"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
