#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# launch-hcloud.sh: one-command launcher of an Agent Harbor OSS fleet hub on
# Hetzner Cloud with the hcloud CLI (specs/One-Click-Cloud-Launchers.md,
# "Provider-Specific 1-Click Launchers", section 4).
#
# It creates, in this order: a firewall (TCP 22 from --ssh-cidr, TCP 80/443 and
# UDP 9443 from anywhere), a primary IPv4 (so the address is known before the
# server and can be put in the hub's certificate), the data Volume (no
# automount, no format: ah-hub-volume-mount.service formats it only when blank
# and mounts it at /var/lib/ah) and the server, whose user data is the
# cloud-init.yaml beside this script with its markers filled in.
#
#   launch-hcloud.sh --ssh-key-file ~/.ssh/id_ed25519.pub --ssh-cidr 203.0.113.7/32
#
# Authentication is hcloud's own (HCLOUD_TOKEN or the active context). With
# --dry-run no hcloud command runs at all: the script validates its inputs and
# writes the user data it would pass (use --user-data-out to keep it).
#
# Exit status: 0 on success, 1 on a failed hcloud call or a missing tool, 2 on
# invalid arguments.
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

usage() {
  cat <<'USAGE'
Usage: launch-hcloud.sh --ssh-key-file FILE --ssh-cidr CIDR [options]

Required:
  --ssh-key-file FILE     OpenSSH public key for break-glass user admin
  --ssh-cidr CIDR         range SSH is open to (repeatable; there is no default)
Options:
  --name NAME             server name and resource prefix (default agent-harbor-hub)
  --arch x86_64|arm64     cpx21 (x86_64, default) or cax21 (arm64)
  --location LOCATION     Hetzner location (default fsn1)
  --volume-size GB        data Volume size (default 100)
  --image-selector SEL    label selector of the appliance snapshot
                          (default agent-harbor-image=oss-hub-<arch>)
  --image-id ID           numeric snapshot ID; overrides the selector
  --tls-san ADDR          extra address or name for the certificate (repeatable)
  --domain NAME           public domain (ACME); needs --acme-email
  --acme-email ADDR       ACME contact address
  --tls-mode MODE         auto (default), acme, internal-ca or custom
  --cert-file PATH        custom certificate chain path in the guest
  --key-file PATH         custom private key path in the guest
  --database-backend DB   sqlite (default) or postgresql (AH_DATABASE_BACKEND).
                          PostgreSQL needs an instance with at least 8 GiB of RAM
                          (the default settings); on a smaller instance
                          the boot-time selection refuses PostgreSQL and the
                          hub does not start (the refusal is on the console).
  --user-data-out FILE    write the rendered cloud-init there
  --dry-run               validate and render only; run no hcloud command
  -h, --help              this text
USAGE
}

die() {
  echo "launch-hcloud.sh: $*" >&2
  exit 2
}

# Validate a value against an extended regex; the same restricted character
# sets as the Terraform module and the crate, so nothing can break out of the
# cloud-init document or the environment files it writes.
check() {
  local what=$1 value=$2 regex=$3
  if ! [[ $value =~ $regex ]]; then
    die "$what has characters that are not allowed: $value"
  fi
}

name=agent-harbor-hub
arch=x86_64
location=fsn1
volume_size=100
image_selector=
image_id=
tls_mode=auto
domain=
acme_email=
cert_file=
key_file=
database_backend=sqlite
key_path=
user_data_out=
dry_run=0
ssh_cidrs=()
tls_sans=()

need_value() {
  [ "$#" -ge 2 ] || die "$1 needs a value"
}

while [ "$#" -gt 0 ]; do
  case "$1" in
  --dry-run)
    dry_run=1
    shift
    continue
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  esac
  need_value "$@"
  case "$1" in
  --ssh-key-file) key_path=$2 ;;
  --ssh-cidr) ssh_cidrs+=("$2") ;;
  --name) name=$2 ;;
  --arch) arch=$2 ;;
  --location) location=$2 ;;
  --volume-size) volume_size=$2 ;;
  --image-selector) image_selector=$2 ;;
  --image-id) image_id=$2 ;;
  --tls-san) tls_sans+=("$2") ;;
  --domain) domain=$2 ;;
  --acme-email) acme_email=$2 ;;
  --tls-mode) tls_mode=$2 ;;
  --cert-file) cert_file=$2 ;;
  --key-file) key_file=$2 ;;
  --database-backend) database_backend=$2 ;;
  --user-data-out) user_data_out=$2 ;;
  *) die "unknown argument $1" ;;
  esac
  shift 2
done

[ -n "$key_path" ] || die "--ssh-key-file is required"
[ "${#ssh_cidrs[@]}" -gt 0 ] || die "--ssh-cidr is required (SSH is never open to the world by default)"
[ -r "$key_path" ] || die "cannot read $key_path"
ssh_key=$(head -n 1 "$key_path")

check name "$name" '^[A-Za-z0-9_-]{3,40}$'
check ssh-key "$ssh_key" '^(ssh|ecdsa|sk)-[A-Za-z0-9@.+/= -]+$'
check location "$location" '^[a-z]{3}[0-9]$'
check volume-size "$volume_size" '^[0-9]+$'
[ "$volume_size" -ge 10 ] && [ "$volume_size" -le 10240 ] || die "--volume-size is 10-10240"
check image-selector "$image_selector" '^[A-Za-z0-9._=,/-]*$'
check image-id "$image_id" '^[0-9]*$'
check domain "$domain" '^[A-Za-z0-9.-]*$'
check acme-email "$acme_email" '^([A-Za-z0-9._+-]+@[A-Za-z0-9.-]+)?$'
check cert-file "$cert_file" '^(/[A-Za-z0-9._/-]+)?$'
check key-file "$key_file" '^(/[A-Za-z0-9._/-]+)?$'
case "$tls_mode" in
auto | acme | internal-ca | custom) ;;
*) die "--tls-mode is auto, acme, internal-ca or custom" ;;
esac
case "$database_backend" in
sqlite | postgresql) ;;
*) die "--database-backend is sqlite or postgresql" ;;
esac
for cidr in "${ssh_cidrs[@]}"; do
  check ssh-cidr "$cidr" '^[0-9A-Fa-f.:]+/[0-9]{1,3}$'
done
for san in ${tls_sans[@]+"${tls_sans[@]}"}; do
  check tls-san "$san" '^[A-Za-z0-9.:_-]+$'
done

# What the module's preconditions refuse, refused before anything is created.
if [ -n "$domain" ] && [ -z "$acme_email" ] && [ "$tls_mode" != custom ] && [ "$tls_mode" != internal-ca ]; then
  die "--domain needs --acme-email (the ACME module refuses to register without one)"
fi
if { [ -z "$cert_file" ] && [ -n "$key_file" ]; } || { [ -n "$cert_file" ] && [ -z "$key_file" ]; }; then
  die "--cert-file and --key-file are given together or not at all"
fi

case "$arch" in
x86_64)
  server_type=cpx21
  hc_arch=x86
  default_selector=agent-harbor-image=oss-hub-x86_64
  ;;
arm64)
  server_type=cax21
  hc_arch=arm
  default_selector=agent-harbor-image=oss-hub-arm64
  ;;
*) die "--arch is x86_64 or arm64" ;;
esac
[ -n "$image_selector" ] || image_selector=$default_selector

template=$script_dir/cloud-init.yaml
[ -r "$template" ] || die "cannot read $template"

# Render the cloud-init: every __AH_*__ marker is replaced by a validated
# value. The SSH ranges are joined with quote-comma-quote because the template
# writes ["__AH_SSH_CIDR__"].
render_user_data() {
  local public_ip=$1 text sans joined_cidrs="" cidr first=1
  for cidr in "${ssh_cidrs[@]}"; do
    if [ "$first" -eq 1 ]; then
      joined_cidrs=$cidr
      first=0
    else
      joined_cidrs=$joined_cidrs\",\"$cidr
    fi
  done
  sans=$public_ip
  for san in ${tls_sans[@]+"${tls_sans[@]}"}; do
    sans=$sans,$san
  done
  # Drop the template's header comments (the lines starting at column 0 after
  # #cloud-config); the document's own scripts are indented.
  text=$(sed -e '2,$ {/^#/d;}' "$template")
  text=${text//__AH_VM_ID__/$name}
  text=${text//__AH_SSH_PUBLIC_KEY__/$ssh_key}
  text=${text//__AH_SSH_CIDR__/$joined_cidrs}
  text=${text//__AH_TLS_SANS__/$sans}
  text=${text//__AH_TLS_MODE__/$tls_mode}
  text=${text//__AH_PUBLIC_DOMAIN__/$domain}
  text=${text//__AH_ACME_EMAIL__/$acme_email}
  text=${text//__AH_CUSTOM_CERTIFICATE_FILE__/$cert_file}
  text=${text//__AH_CUSTOM_KEY_FILE__/$key_file}
  text=${text//__AH_DATABASE_BACKEND__/$database_backend}
  if [[ $text =~ __AH_[A-Z_]+__ ]]; then
    die "cloud-init.yaml still has an unfilled __AH_*__ marker"
  fi
  printf '%s\n' "$text"
}

# The user data holds the operator's key and the hub's addresses: private.
umask 077
workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT
user_data=$workdir/user-data.yaml

if [ "$dry_run" -eq 1 ]; then
  # 192.0.2.0/24 is reserved for documentation (RFC 5737).
  render_user_data 192.0.2.1 >"$user_data"
  if [ -n "$user_data_out" ]; then
    cp "$user_data" "$user_data_out"
  fi
  echo "dry run: would create firewall, primary IPv4, volume and $server_type server $name in $location; no hcloud command was run"
  exit 0
fi

command -v hcloud >/dev/null || {
  echo "launch-hcloud.sh: the hcloud CLI is not installed" >&2
  exit 1
}

# The newest snapshot of the architecture carrying the label.
if [ -z "$image_id" ]; then
  image_id=$(hcloud image list --type snapshot --selector "$image_selector" \
    --architecture "$hc_arch" --sort created:desc --output noheader --output columns=id | head -n 1 | tr -d '[:space:]')
  [ -n "$image_id" ] || {
    echo "launch-hcloud.sh: no snapshot matches '$image_selector' ($hc_arch)" >&2
    exit 1
  }
fi

rules=$workdir/firewall-rules.json
ssh_sources=""
for cidr in "${ssh_cidrs[@]}"; do
  ssh_sources=$ssh_sources${ssh_sources:+,}\"$cidr\"
done
cat >"$rules" <<RULES
[
  {"direction":"in","protocol":"tcp","port":"22","source_ips":[$ssh_sources]},
  {"direction":"in","protocol":"tcp","port":"80","source_ips":["0.0.0.0/0","::/0"]},
  {"direction":"in","protocol":"tcp","port":"443","source_ips":["0.0.0.0/0","::/0"]},
  {"direction":"in","protocol":"udp","port":"9443","source_ips":["0.0.0.0/0","::/0"]}
]
RULES

hcloud firewall create --name "$name" --rules-file "$rules" --label agent-harbor=hub
# Not auto-deleted: the address is the hub's identity (certificate, DNS).
# Unassigned in --location until `server create --primary-ipv4` takes it. No
# --assignee-type: it is only read together with --assignee-id, the flag does not
# exist before hcloud 1.62 and passing it is deprecated from 1.64. --location
# needs hcloud >= 1.59 (1.50 refuses it as an unknown flag).
hcloud primary-ip create --name "$name-ipv4" --type ipv4 \
  --location "$location" --auto-delete=false --label agent-harbor=hub
public_ip=$(hcloud primary-ip describe "$name-ipv4" --output format='{{.IP}}')
check "primary IPv4" "$public_ip" '^[0-9.]+$'

render_user_data "$public_ip" >"$user_data"
if [ -n "$user_data_out" ]; then
  cp "$user_data" "$user_data_out"
fi

# No --automount and no format: the guest's ah-hub-volume-mount.service does it.
hcloud volume create --name "$name-data" --size "$volume_size" --location "$location" \
  --label agent-harbor=hub-data
hcloud server create --name "$name" --type "$server_type" --image "$image_id" \
  --location "$location" --firewall "$name" --primary-ipv4 "$name-ipv4" \
  --volume "$name-data" --user-data-from-file "$user_data" --label agent-harbor=hub

echo "Agent Harbor hub is starting at https://$public_ip"
echo "Fetch the one-time bootstrap token with:  ssh admin@$public_ip sudo ah server bootstrap-token"
echo "The data Volume $name-data is NOT deleted with the server; delete it on purpose:  hcloud volume delete $name-data"
