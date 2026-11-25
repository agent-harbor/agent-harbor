#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Assemble the cloud-launcher release artifacts of one release tag.

Part of the release pipeline of specs/One-Click-Cloud-Launchers.md ("Release
Pipeline & Documentation"). It runs entirely offline and publishes nothing: it
writes into --out

  stack.zip            the OCI Resource Manager stack (oci/main.tf, oci/schema.yaml
                       and a copy of terraform/oci as module/)
  cloudformation.yaml  the AWS CloudFormation template (Launch Stack)
  azuredeploy.json     the Azure ARM template (Deploy to Azure)
  image-manifest.json  the release manifest (see MANIFEST_SCHEMA)
  SHA256SUMS           sha256sum-format digests of the files above

stack.zip is byte-for-byte reproducible (sorted entries, fixed timestamps) so a
re-run on the same tree yields the same digest.

--manifest-only writes just image-manifest.json. The copy committed at
packaging/cloud-launchers/image-manifest.json is `--tag unreleased
--manifest-only`; the validation test regenerates it and compares.

Image ids stay null until the image pipeline publishes an image (external step,
needs cloud credentials). The feed from published ids to the manifest and the
template defaults is offline and fixture-testable:

  --ids FILE        assemble with the ids of FILE in image-manifest.json
  --apply-ids FILE  rewrite, in the tree this script lives in, image-manifest.json
                    and the template defaults that take an image id

FILE is JSON, schema IDS_SCHEMA: {"schema", "release", "images": [{"provider",
"arch", "id"}, ...]} with exactly one row per image row of the manifest. An id is
an opaque, provider-specific string (see ID_PATTERNS); `null` means unpublished.
Either every id is null or none is (a partial file is refused), and a non-null
id needs a real release tag. The input is validated completely before anything
is written, so a refusal leaves the tree untouched. Applying an all-null file
restores the committed `unreleased` state byte for byte.

Only two template defaults take an id (TEMPLATE_DEFAULTS); every other row is
recorded in the manifest and reported (stdout) with the value the external
publish step or the operator passes. See specs/One-Click-Cloud-Launchers.md,
"Release Pipeline & Documentation".
"""

import argparse
import hashlib
import json
import re
import sys
import zipfile
from pathlib import Path

MANIFEST_SCHEMA = "agent-harbor.cloud-launchers.image-manifest.v1"
IDS_SCHEMA = "agent-harbor.cloud-launchers.image-ids.v1"
UNRELEASED = "unreleased"
TAG_RE = re.compile(r"^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$")
HERE = Path(__file__).resolve().parent
LAUNCHERS = HERE.parent

# The image each launcher resolves, per provider and architecture. This table
# mirrors LAUNCHER_IMAGES in crates/ah-cloud-bootstrap/src/launcher.rs. The two
# cannot drift silently: the committed image-manifest.json must equal this
# script's output, and `check_image_manifest` in
# crates/ah-cloud-bootstrap/tests/cloud_launchers_validation.rs requires that
# manifest to hold exactly the LAUNCHER_IMAGES rows (provider, arch, machine
# type, ref). Changing a row in only one place fails that test. "kind" says how
# the cloud resolves the ref and exists only here.
IMAGES = [
    ("aws", "x86_64", "ssm-parameter", "t3.medium", "/agent-harbor/oss-hub/ami/x86_64/latest"),
    ("aws", "arm64", "ssm-parameter", "t4g.medium", "/agent-harbor/oss-hub/ami/arm64/latest"),
    ("gcp", "x86_64", "gce-image-family", "e2-standard-2", "agent-harbor-oss-hub"),
    ("gcp", "arm64", "gce-image-family", "t2a-standard-2", "agent-harbor-oss-hub-arm64"),
    (
        "azure", "x86_64", "community-gallery-image", "Standard_B2s_v2",
        "/CommunityGalleries/agent-harbor-images/Images/AgentHarborOssHub/Versions/latest",
    ),
    (
        "azure", "arm64", "community-gallery-image", "Standard_D2ps_v5",
        "/CommunityGalleries/agent-harbor-images/Images/AgentHarborOssHub-arm64/Versions/latest",
    ),
    ("oci", "x86_64", "custom-image-display-name", "VM.Standard.E4.Flex", "agent-harbor-oss-hub-x86_64"),
    ("oci", "arm64", "custom-image-display-name", "VM.Standard.A1.Flex", "agent-harbor-oss-hub-arm64"),
    ("hetzner", "x86_64", "snapshot-label-selector", "cpx21", "agent-harbor-image=oss-hub-x86_64"),
    ("hetzner", "arm64", "snapshot-label-selector", "cax21", "agent-harbor-image=oss-hub-arm64"),
    ("digitalocean", "x86_64", "marketplace-image", "s-2vcpu-4gb", "agent-harbor-oss-hub"),
]

# Release artifacts: published name -> source under packaging/cloud-launchers.
# stack.zip is built, not copied, so it is not listed here.
COPIED = {
    "cloudformation.yaml": "aws/cloudformation.yaml",
    "azuredeploy.json": "azure/azuredeploy.json",
}
ARTIFACT_NAMES = ["stack.zip", *COPIED]

# The one entrypoint of each provider that a documentation button or snippet uses.
ENTRYPOINTS = {
    "aws": ["aws/cloudformation.yaml", "terraform/aws"],
    "gcp": ["terraform/gcp/tutorial.md", "terraform/gcp"],
    "azure": ["azure/azuredeploy.json", "azure/main.bicep", "terraform/azure"],
    "oci": ["oci/main.tf", "oci/schema.yaml", "terraform/oci"],
    "hetzner": ["hetzner/cloud-init.yaml", "hetzner/launch-hcloud.sh", "terraform/hetzner"],
    "digitalocean": ["digitalocean/packer.pkr.hcl", "terraform/digitalocean"],
}


def check_tag(tag: str) -> None:
    if tag != UNRELEASED and not TAG_RE.match(tag):
        raise ValueError(f"release tag {tag!r} is not vMAJOR.MINOR.PATCH[-pre]")


def build_manifest(tag: str, ids: dict | None = None) -> dict:
    """The manifest for `tag`: every image unpublished (id null) until the
    image pipeline records the id of what it published. `ids` maps
    (provider, arch) to a validated id (see load_ids)."""
    check_tag(tag)
    ids = ids or {}
    return {
        "schema": MANIFEST_SCHEMA,
        "release": tag,
        "images": [
            {
                "provider": provider,
                "arch": arch,
                "kind": kind,
                "default_machine_type": machine,
                "ref": ref,
                "id": ids.get((provider, arch)),
            }
            for provider, arch, kind, machine, ref in IMAGES
        ],
        "artifacts": [
            {"name": name, "provider": provider}
            for name, provider in (
                ("cloudformation.yaml", "aws"),
                ("azuredeploy.json", "azure"),
                ("stack.zip", "oci"),
            )
        ],
        "entrypoints": ENTRYPOINTS,
    }


def manifest_text(tag: str, ids: dict | None = None) -> str:
    return json.dumps(build_manifest(tag, ids), indent=2) + "\n"


# --- the id feed -----------------------------------------------------------

# Id syntax per provider. Each is a strict subset of what the templates accept
# for the same variable (their validation regexes), ASCII only, with no quote,
# backslash, whitespace or newline, so an id can be spliced into a template
# default or a printed command without escaping. Azure is also checked against
# the row's `ref` (see check_id).
_NAME = r"[A-Za-z0-9][A-Za-z0-9._-]*"
ID_PATTERNS = {
    # An AMI id (an SSM `aws:ec2:image` parameter value).
    "aws": re.compile(r"ami-(?:[0-9a-f]{8}|[0-9a-f]{17})"),
    # A GCE image self-link.
    "gcp": re.compile(
        r"https://www\.googleapis\.com/compute/v1/projects/[a-z][a-z0-9-]{3,28}[a-z0-9]"
        r"/global/images/[a-z](?:[-a-z0-9]{0,61}[a-z0-9])?"
    ),
    # A Community Gallery image version.
    "azure": re.compile(rf"/CommunityGalleries/{_NAME}/Images/{_NAME}/Versions/[0-9]+\.[0-9]+\.[0-9]+"),
    # An image OCID (the Terraform variable's regex allows more).
    "oci": re.compile(r"ocid1\.image\.[A-Za-z0-9]+\.[A-Za-z0-9-]*\.[A-Za-z0-9]+"),
    # A snapshot id.
    "hetzner": re.compile(r"[0-9]{1,20}"),
    # A numeric image id.
    "digitalocean": re.compile(r"[0-9]{1,20}"),
}

# The template defaults that take an id: (provider, arch, file under
# packaging/cloud-launchers, pattern whose group 2 is the default, the committed
# default). Only the x86_64 rows: one variable serves both architectures and its
# default is the default machine type's, so an arm64 id is passed explicitly.
#
# Everything else is deliberately NOT here:
#   aws          the template reads the SSM parameter the release updates
#   gcp          the images are found through the image family
#   azure ARM    azuredeploy.json is `bicep build` output carrying a templateHash
#                that only the compiler computes, so neither it nor main.bicep is
#                edited here (the validation gate requires them to agree byte for
#                byte); the Terraform default is
#   oci, hetzner an OCID is per region and a snapshot id per project, so a
#                default in a published template would be wrong for every user
TEMPLATE_DEFAULTS = [
    (
        "azure",
        "x86_64",
        "terraform/azure/variables.tf",
        re.compile(r'(variable "image_id" \{\n  type        = string\n  default     = ")([^"\n]*)(")'),
        "/communityGalleries/agent-harbor-images/images/AgentHarborOssHub/versions/latest",
    ),
    (
        "digitalocean",
        "x86_64",
        "terraform/digitalocean/variables.tf",
        re.compile(r'(variable "image" \{\n  type        = string\n  default     = ")([^"\n]*)(")'),
        "agent-harbor-oss-hub",
    ),
]

# What the external publish step or the operator does with each id that no
# template default carries ({id} and {ref} are filled in).
HINTS = {
    "aws": "external: aws ssm put-parameter --name {ref} --type String --data-type aws:ec2:image --overwrite --value {id}",
    "gcp": "no default: the image family {ref} resolves to {id}",
    "azure": "no default: pass -var image_id={id} (Terraform) or imageId={id} (ARM/Bicep)",
    "oci": "no default (an OCID is per region): pass -var image_ocid={id}",
    "hetzner": "no default (a snapshot id is per project): pass -var image_id={id} or --image-id {id}",
    "digitalocean": "no default: pass -var image={id}",
}


class Refusal(Exception):
    """The input or the tree is not acceptable; nothing has been written."""


def _no_duplicates(pairs):
    seen = {}
    for key, value in pairs:
        if key in seen:
            raise Refusal(f"duplicate key {key!r} in the ids file")
        seen[key] = value
    return seen


def _no_constants(name):
    raise Refusal(f"{name} is not valid JSON")


def check_id(provider: str, arch: str, ref: str, value) -> None:
    """Refuse an id that is not of the provider's syntax."""
    where = f"{provider}/{arch}"
    if not isinstance(value, str) or not value.isascii():
        raise Refusal(f"{where}: id must be an ASCII string or null")
    if not ID_PATTERNS[provider].fullmatch(value):
        raise Refusal(f"{where}: id {value!r} is not a {provider} image id")
    if provider == "azure":
        # The version must belong to the gallery and image definition the row names.
        prefix = ref.rsplit("/", 1)[0] + "/"
        if not value.startswith(prefix):
            raise Refusal(f"{where}: id {value!r} is not a version of {prefix}")


def load_ids(path: Path) -> tuple[str, dict]:
    """Parse and strictly validate an ids file: (release tag, {(provider, arch):
    id or None}). Raises Refusal."""
    try:
        raw = path.read_bytes()
    except OSError as e:
        raise Refusal(f"cannot read {path}: {e}") from e
    if len(raw) > 1 << 20:
        raise Refusal("ids file is larger than 1 MiB")
    try:
        doc = json.loads(
            raw.decode("utf-8"), object_pairs_hook=_no_duplicates, parse_constant=_no_constants
        )
    except (UnicodeDecodeError, ValueError) as e:
        raise Refusal(f"{path} is not valid JSON: {e}") from e
    if not isinstance(doc, dict) or set(doc) != {"schema", "release", "images"}:
        raise Refusal('the ids file is an object with exactly "schema", "release" and "images"')
    if doc["schema"] != IDS_SCHEMA:
        raise Refusal(f"unsupported ids schema {doc['schema']!r} (want {IDS_SCHEMA})")
    release = doc["release"]
    if not isinstance(release, str):
        raise Refusal("release must be a string")
    try:
        check_tag(release)
    except ValueError as e:
        raise Refusal(str(e)) from e
    rows = doc["images"]
    if not isinstance(rows, list):
        raise Refusal("images must be a list")
    expected = {(p, a): ref for p, a, _k, _m, ref in IMAGES}
    ids: dict = {}
    for row in rows:
        if not isinstance(row, dict) or set(row) != {"provider", "arch", "id"}:
            raise Refusal('every image row is an object with exactly "provider", "arch" and "id"')
        key = (row["provider"], row["arch"])
        if not all(isinstance(k, str) for k in key) or key not in expected:
            raise Refusal(f"unknown image row {key!r}")
        if key in ids:
            raise Refusal(f"duplicate row {key[0]}/{key[1]}")
        if row["id"] is not None:
            check_id(key[0], key[1], expected[key], row["id"])
        ids[key] = row["id"]
    missing = sorted(set(expected) - set(ids))
    if missing:
        raise Refusal("missing rows: " + ", ".join(f"{p}/{a}" for p, a in missing))
    published = [k for k, v in ids.items() if v is not None]
    if published and len(published) != len(ids):
        raise Refusal(
            f"partial ids file: {len(published)} of {len(ids)} rows have an id "
            "(all must, or none, for a revert)"
        )
    if published and release == UNRELEASED:
        raise Refusal("a file with image ids needs a real release tag, not 'unreleased'")
    return release, ids


def report(ids: dict) -> list[str]:
    """One line per row: what consumes the id (template default or external)."""
    defaults = {(p, a): rel for p, a, rel, _re, _orig in TEMPLATE_DEFAULTS}
    lines = []
    for provider, arch, _kind, _machine, ref in IMAGES:
        value = ids.get((provider, arch))
        if value is None:
            lines.append(f"{provider}/{arch}: unpublished")
        elif (provider, arch) in defaults:
            lines.append(f"{provider}/{arch}: default of {defaults[(provider, arch)]} = {value}")
        else:
            lines.append(f"{provider}/{arch}: {HINTS[provider].format(ref=ref, id=value)}")
    return lines


def rewrite_defaults(ids: dict, read) -> dict[str, str]:
    """The template files whose id defaults change, as {relative path: new text}.
    `read(rel)` returns the current text. An id sets the default; null restores
    the committed one. A default that is neither the committed value nor an id
    (someone edited it) is refused rather than overwritten."""
    changed: dict[str, str] = {}
    for provider, arch, rel, pattern, original in TEMPLATE_DEFAULTS:
        text = changed.get(rel, read(rel))
        found = pattern.findall(text)
        if len(found) != 1:
            raise Refusal(f"{rel}: expected exactly one id default, found {len(found)}")
        current = found[0][1]
        if current != original and not ID_PATTERNS[provider].fullmatch(current):
            raise Refusal(f"{rel}: default {current!r} is neither the committed value nor an image id")
        target = ids.get((provider, arch)) or original
        if target != current:
            changed[rel] = pattern.sub(lambda m, t=target: m.group(1) + t + m.group(3), text, count=1)
    return changed


def apply_ids(ids_file: Path) -> list[str]:
    """Rewrite image-manifest.json and the template defaults in the tree this
    script lives in. All input is validated and all output computed before the
    first write."""
    release, ids = load_ids(ids_file)
    outputs = {"image-manifest.json": manifest_text(release, ids)}
    outputs.update(rewrite_defaults(ids, lambda rel: (LAUNCHERS / rel).read_text()))
    for rel, text in sorted(outputs.items()):
        tmp = LAUNCHERS / (rel + ".tmp-apply-ids")
        tmp.write_text(text)
        tmp.replace(LAUNCHERS / rel)
    return report(ids)


def stack_members() -> list[tuple[str, Path]]:
    """(archive name, source) of every file of the OCI stack, sorted."""
    members = [("main.tf", LAUNCHERS / "oci/main.tf"), ("schema.yaml", LAUNCHERS / "oci/schema.yaml")]
    module = LAUNCHERS / "terraform/oci"
    for path in sorted(module.rglob("*")):
        if path.is_file():
            members.append((f"module/{path.relative_to(module).as_posix()}", path))
    return sorted(members)


def build_stack_zip(dest: Path) -> None:
    with zipfile.ZipFile(dest, "w", zipfile.ZIP_DEFLATED) as z:
        for name, src in stack_members():
            info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            z.writestr(info, src.read_bytes())


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--tag", default=None, help="release tag vX.Y.Z[-pre] (default: unreleased)")
    ap.add_argument("--out", type=Path, help="output directory (created)")
    ap.add_argument("--manifest-only", action="store_true", help="write only image-manifest.json")
    ap.add_argument("--ids", type=Path, help="image ids file: record them in the assembled manifest")
    ap.add_argument(
        "--apply-ids", type=Path, help="image ids file: rewrite the manifest and template defaults in place"
    )
    args = ap.parse_args(argv)
    if args.apply_ids:
        if args.out or args.tag or args.ids or args.manifest_only:
            ap.error("--apply-ids takes no other option")
        try:
            lines = apply_ids(args.apply_ids)
        except (Refusal, OSError) as e:
            print(f"error: {e}", file=sys.stderr)
            return 2
        print("\n".join(lines))
        return 0
    if not args.out:
        ap.error("--out is required")
    try:
        ids = None
        tag = args.tag or UNRELEASED
        if args.ids:
            release, ids = load_ids(args.ids)
            if args.tag and args.tag != release:
                raise Refusal(f"--tag {args.tag} differs from the ids file's release {release}")
            tag = release
        text = manifest_text(tag, ids)
    except (Refusal, ValueError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    args.tag = tag
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "image-manifest.json").write_text(text)
    if ids:
        print("\n".join(report(ids)))
    if args.manifest_only:
        return 0
    for name, src in COPIED.items():
        (args.out / name).write_bytes((LAUNCHERS / src).read_bytes())
    build_stack_zip(args.out / "stack.zip")
    names = [*ARTIFACT_NAMES, "image-manifest.json"]
    (args.out / "SHA256SUMS").write_text(
        "".join(f"{sha256(args.out / n)}  {n}\n" for n in sorted(names))
    )
    print(f"assembled {len(names)} artifacts for {args.tag} in {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
