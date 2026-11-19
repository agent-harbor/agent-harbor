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
  deployment.yaml      the GCP Deployment Manager configuration
  image-manifest.json  the release manifest (see MANIFEST_SCHEMA)
  SHA256SUMS           sha256sum-format digests of the files above

stack.zip is byte-for-byte reproducible (sorted entries, fixed timestamps) so a
re-run on the same tree yields the same digest.

--manifest-only writes just image-manifest.json. The copy committed at
packaging/cloud-launchers/image-manifest.json is `--tag unreleased
--manifest-only`; the validation test regenerates it and compares.

Image ids stay null until the image pipeline publishes an image: the release
workflow fills them in (external step, needs cloud credentials).
"""

import argparse
import hashlib
import json
import re
import sys
import zipfile
from pathlib import Path

MANIFEST_SCHEMA = "agent-harbor.cloud-launchers.image-manifest.v1"
UNRELEASED = "unreleased"
TAG_RE = re.compile(r"^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$")
HERE = Path(__file__).resolve().parent
LAUNCHERS = HERE.parent

# The image each launcher resolves, per provider and architecture. This table
# mirrors LAUNCHER_IMAGES in crates/ah-cloud-bootstrap/src/launcher.rs and the
# validation test compares the two; "kind" says how the cloud resolves the ref.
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
    "deployment.yaml": "gcp/deployment.yaml",
}
ARTIFACT_NAMES = ["stack.zip", *COPIED]

# The one entrypoint of each provider that a documentation button or snippet uses.
ENTRYPOINTS = {
    "aws": ["aws/cloudformation.yaml", "terraform/aws"],
    "gcp": ["gcp/deployment.yaml", "terraform/gcp"],
    "azure": ["azure/azuredeploy.json", "azure/main.bicep", "terraform/azure"],
    "oci": ["oci/main.tf", "oci/schema.yaml", "terraform/oci"],
    "hetzner": ["hetzner/cloud-init.yaml", "hetzner/launch-hcloud.sh", "terraform/hetzner"],
    "digitalocean": ["digitalocean/packer.pkr.hcl", "terraform/digitalocean"],
}


def build_manifest(tag: str) -> dict:
    """The manifest for `tag`: every image unpublished (id null) until the
    image pipeline records the id of what it published."""
    if tag != UNRELEASED and not TAG_RE.match(tag):
        raise ValueError(f"release tag {tag!r} is not vMAJOR.MINOR.PATCH[-pre]")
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
                "id": None,
            }
            for provider, arch, kind, machine, ref in IMAGES
        ],
        "artifacts": [
            {"name": name, "provider": provider}
            for name, provider in (
                ("cloudformation.yaml", "aws"),
                ("deployment.yaml", "gcp"),
                ("azuredeploy.json", "azure"),
                ("stack.zip", "oci"),
            )
        ],
        "entrypoints": ENTRYPOINTS,
    }


def manifest_text(tag: str) -> str:
    return json.dumps(build_manifest(tag), indent=2) + "\n"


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
    ap.add_argument("--tag", default=UNRELEASED, help="release tag vX.Y.Z[-pre] (default: unreleased)")
    ap.add_argument("--out", required=True, type=Path, help="output directory (created)")
    ap.add_argument("--manifest-only", action="store_true", help="write only image-manifest.json")
    args = ap.parse_args(argv)
    try:
        text = manifest_text(args.tag)
    except ValueError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "image-manifest.json").write_text(text)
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
