#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# publish-images.sh: print the publication plan of one provider's OSS Hub
# appliance image (specs/One-Click-Cloud-Launchers.md, "Release Pipeline &
# Documentation").
#
#   publish-images.sh --provider aws --tag v1.2.3 --arch x86_64 --dry-run
#
# The files the plan names are the ones `nix build .#ah-oss-hub-images-release`
# (nix/image-formats.nix) puts in one directory, all converted from the one
# qcow2 the appliance build makes: `ah-oss-hub-<arch>.<ext>` with raw for AWS,
# a fixed vhd for Azure, a tar.gz holding disk.raw for GCP, the qcow2 for OCI
# and a raw.xz for Hetzner. Where a provider's documentation puts a limit on
# the image (AWS import-image and ARM64, OCI and UEFI), the plan prints it.
#
# Only --dry-run exists. Publishing needs a built image and the provider's
# credentials, which this repository does not hold: the plan lists the exact
# steps an operator or the release environment runs, and each is an EXTERNAL
# step (see the milestone's Implementation Notes). The commands are written
# from memory of each provider's CLI and have not been run.
#
# After a publication the operator records the image id with
# build_release_artifacts.py --apply-ids (offline; the plan ends by printing
# that step too).
#
# Exit status: 0 on a printed plan, 2 on invalid arguments or without --dry-run.
set -euo pipefail

provider=""
tag=""
arch="x86_64"
dry_run=0

die() {
  echo "error: $*" >&2
  exit 2
}

while [ $# -gt 0 ]; do
  case "$1" in
  --provider)
    provider=${2:?}
    shift 2
    ;;
  --tag)
    tag=${2:?}
    shift 2
    ;;
  --arch)
    arch=${2:?}
    shift 2
    ;;
  --dry-run)
    dry_run=1
    shift
    ;;
  *) die "unknown argument: $1" ;;
  esac
done

[ "$dry_run" = 1 ] || die "only --dry-run is supported: publishing is an external step needing credentials"
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || die "--tag must be vMAJOR.MINOR.PATCH[-pre]"
case "$arch" in x86_64 | arm64) ;; *) die "--arch must be x86_64 or arm64" ;; esac
case "$provider" in aws | gcp | azure | oci | hetzner | digitalocean) ;; *) die "--provider must be one of aws gcp azure oci hetzner digitalocean" ;; esac
if [ "$provider" = digitalocean ] && [ "$arch" != x86_64 ]; then
  die "DigitalOcean Droplets are x86_64 only"
fi

version=${tag#v}
echo "# plan for $provider $arch $tag (nothing is executed)"
case "$provider" in
aws) ext=raw ;;
azure) ext=vhd ;;
gcp) ext=tar.gz ;;
oci) ext=qcow2 ;;
hetzner) ext=raw.xz ;;
esac
if [ "$provider" != digitalocean ]; then
  echo "# image file: ah-oss-hub-$arch.$ext (from: nix build .#ah-oss-hub-images-release, on a host of this architecture)"
fi
case "$provider" in
aws)
  # VM Import/Export documents no ARM64 support and no NixOS among its supported
  # systems, so import-image may refuse the image; the same raw file is what
  # `aws ec2 import-snapshot` and the EBS direct APIs take (not run).
  echo "# note: import-image documents no ARM64 and no NixOS support; the raw file also fits import-snapshot"
  echo "aws s3 cp ah-oss-hub-$arch.raw s3://\$AH_IMAGE_BUCKET/$tag/ah-oss-hub-$arch.raw"
  echo "aws ec2 import-image --disk-containers Format=raw,UserBucket={S3Bucket=\$AH_IMAGE_BUCKET,S3Key=$tag/ah-oss-hub-$arch.raw} --boot-mode uefi"
  echo "aws ssm put-parameter --name /agent-harbor/oss-hub/ami/$arch/latest --type String --data-type aws:ec2:image --overwrite --value \$AMI_ID"
  ;;
gcp)
  family=agent-harbor-oss-hub
  [ "$arch" = arm64 ] && family=agent-harbor-oss-hub-arm64
  echo "gcloud storage cp ah-oss-hub-$arch.tar.gz gs://\$AH_IMAGE_BUCKET/$tag/"
  # `--architecture` takes ARM64 or X86_64 (gcloud compute images create --help).
  gcp_arch=X86_64
  [ "$arch" = arm64 ] && gcp_arch=ARM64
  echo "gcloud compute images create ah-oss-hub-${arch//_/-}-${version//./-} --project=agent-harbor-images --family=$family --source-uri=gs://\$AH_IMAGE_BUCKET/$tag/ah-oss-hub-$arch.tar.gz --architecture=$gcp_arch --guest-os-features=UEFI_COMPATIBLE"
  echo "gcloud compute images add-iam-policy-binding ah-oss-hub-${arch//_/-}-${version//./-} --project=agent-harbor-images --member=allAuthenticatedUsers --role=roles/compute.imageUser"
  ;;
azure)
  def=AgentHarborOssHub
  [ "$arch" = arm64 ] && def=AgentHarborOssHub-arm64
  # A VHD is a page blob.
  echo "az storage blob upload --account-name \$AH_IMAGE_STORAGE --container-name \$AH_IMAGE_CONTAINER --type page --file ah-oss-hub-$arch.vhd --name $tag/ah-oss-hub-$arch.vhd"
  echo "az sig image-version create --gallery-name agent-harbor-images --gallery-image-definition $def --gallery-image-version $version --resource-group \$AH_IMAGE_RG --os-vhd-uri https://\$AH_IMAGE_STORAGE.blob.core.windows.net/\$AH_IMAGE_CONTAINER/$tag/ah-oss-hub-$arch.vhd --os-vhd-storage-account \$AH_IMAGE_STORAGE"
  ;;
oci)
  # OCI documents that a custom Linux image must be set up for BIOS boot; the
  # appliance is a UEFI image, so whether OCI boots it is unverified.
  echo "# note: OCI documents BIOS boot for custom Linux images; this image is UEFI (unverified)"
  echo "oci os object put --bucket-name \$AH_IMAGE_BUCKET --file ah-oss-hub-$arch.qcow2 --name $tag/ah-oss-hub-$arch.qcow2"
  echo "oci compute image import from-object --compartment-id \$AH_COMPARTMENT --namespace \$AH_IMAGE_NAMESPACE --bucket-name \$AH_IMAGE_BUCKET --name $tag/ah-oss-hub-$arch.qcow2 --display-name agent-harbor-oss-hub-$arch --source-image-type QCOW2 --launch-mode PARAVIRTUALIZED"
  ;;
hetzner)
  # `--architecture` takes x86 or arm, and `--compression` is not detected from the
  # file name (hcloud-upload-image upload --help).
  hc_arch=x86
  [ "$arch" = arm64 ] && hc_arch=arm
  echo "hcloud-upload-image upload --image-path ah-oss-hub-$arch.raw.xz --compression xz --architecture $hc_arch --labels agent-harbor-image=oss-hub-$arch,agent-harbor-release=$tag"
  ;;
digitalocean)
  echo "packer build -var image_version=$version -var hub_package_url=\$HUB_DEB_URL -var hub_package_sha256=\$HUB_DEB_SHA256 packaging/cloud-launchers/digitalocean/packer.pkr.hcl"
  echo "# then submit the snapshot to the DigitalOcean Vendor Portal (manual, vendor review)"
  ;;
*) die "--provider must be one of aws gcp azure oci hetzner digitalocean" ;;
esac
echo "# then record the published id: put it in an ids file (schema agent-harbor.cloud-launchers.image-ids.v1)"
echo "# and run: python3 -I packaging/cloud-launchers/release/build_release_artifacts.py --apply-ids <ids.json>"
