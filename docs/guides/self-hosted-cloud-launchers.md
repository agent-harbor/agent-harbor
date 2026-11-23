# Self-Hosting Agent Harbor with a 1-Click Cloud Launcher

The self-hosted OSS edition of the Agent Harbor fleet hub runs as an appliance:
one VM, plus a separate data volume mounted at `/var/lib/ah`, with TLS set up
on first boot. Each cloud below has a launcher that creates exactly that. The
engineering specification is
[`specs/One-Click-Cloud-Launchers.md`](../../specs/One-Click-Cloud-Launchers.md).

> **Status: provisional.** The appliance images and the release artifacts the
> buttons below load are published by the release pipeline
> ([`.github/workflows/cloud-launcher-release.yml`](../../.github/workflows/cloud-launcher-release.yml)),
> and no release has published them yet. Every launch link marked
> _(provisional)_ resolves only once that release exists. The templates they
> load are the ones in this repository under
> [`packaging/cloud-launchers/`](../../packaging/cloud-launchers/), which
> you can also use directly with the Terraform commands below.

Every launcher asks for an SSH public key and for the address range SSH is open
to (there is no default: the hub never opens SSH to the world on its own), and
opens TCP 80/443 and UDP 9443. After the VM boots, claim the hub from your
workstation:

```bash
# on the appliance (SSH in as the break-glass admin user)
sudo ah server bootstrap-token

# on your workstation
ah login --server https://<address> --bootstrap-token <token>
```

## Launch buttons

| Cloud           | Launch (provisional)                                                                                                                                                                                                                                               | Template in this repository                                                                                                                                     |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| AWS             | [Launch Stack](https://us-east-1.console.aws.amazon.com/cloudformation/home?region=us-east-1#/stacks/create/review?templateURL=https%3A%2F%2Fagent-harbor-releases.s3.us-east-1.amazonaws.com%2Flatest%2Fcloudformation.yaml&stackName=agent-harbor-hub)           | [`aws/cloudformation.yaml`](../../packaging/cloud-launchers/aws/cloudformation.yaml)                                                                            |
| Google Cloud    | [Open in Cloud Shell](https://shell.cloud.google.com/cloudshell/editor?cloudshell_git_repo=https://github.com/agent-harbor/agent-harbor&cloudshell_git_branch=stable&cloudshell_workspace=packaging/cloud-launchers/terraform/gcp&cloudshell_tutorial=tutorial.md) | [`terraform/gcp/tutorial.md`](../../packaging/cloud-launchers/terraform/gcp/tutorial.md) (the walkthrough Cloud Shell opens; the module is beside it)           |
| Microsoft Azure | [Deploy to Azure](https://portal.azure.com/#create/Microsoft.Template/uri/https%3A%2F%2Fgithub.com%2Fagent-harbor%2Fagent-harbor%2Freleases%2Flatest%2Fdownload%2Fazuredeploy.json)                                                                                | [`azure/azuredeploy.json`](../../packaging/cloud-launchers/azure/azuredeploy.json)                                                                              |
| Oracle Cloud    | [Deploy to Oracle Cloud](https://cloud.oracle.com/resourcemanager/stacks/create?zipUrl=https://github.com/agent-harbor/agent-harbor/releases/latest/download/stack.zip)                                                                                            | [`oci/main.tf`](../../packaging/cloud-launchers/oci/main.tf) and [`oci/schema.yaml`](../../packaging/cloud-launchers/oci/schema.yaml) (packed into `stack.zip`) |
| Hetzner Cloud   | no browser button; use the script or Terraform below                                                                                                                                                                                                               | [`hetzner/launch-hcloud.sh`](../../packaging/cloud-launchers/hetzner/launch-hcloud.sh)                                                                          |
| DigitalOcean    | 1-Click Droplet listing (not yet submitted to the Marketplace)                                                                                                                                                                                                     | [`digitalocean/packer.pkr.hcl`](../../packaging/cloud-launchers/digitalocean/packer.pkr.hcl)                                                                    |

Notes on the links:

- CloudFormation's quick-create link accepts a template only from an S3 URL
  ([documented format](https://docs.aws.amazon.com/AWSCloudFormation/latest/UserGuide/cfn-console-create-stacks-quick-create-links.html)),
  so the release pipeline must mirror `cloudformation.yaml` to a public bucket
  before that button works; the bucket name `agent-harbor-releases` and the
  region are provisional.
- The Google Cloud link opens Cloud Shell on this repository's `stable` branch
  at the Terraform module (`cloudshell_workspace`) and starts the walkthrough
  `tutorial.md` there (`cloudshell_tutorial`), which runs `terraform init` and
  `terraform apply`. Cloud Shell opens a repository that Google does not own in
  a temporary environment without your credentials
  ([documented](https://docs.cloud.google.com/shell/docs/open-in-cloud-shell)),
  so the walkthrough starts with `gcloud auth login`. There is no Deployment
  Manager template: Google
  [discontinued support for that service on 1 April 2026](https://docs.cloud.google.com/deployment-manager/docs/deprecations)
  and turns it down after 30 June 2027, so Google Cloud is deployed with the
  Terraform module only.
- The Azure button deploys the ARM JSON template only; Azure's button does not
  deploy Bicep files.
- Hetzner's "Deploy to Hetzner Cloud" button only preselects one of Hetzner's
  own Apps, so there is no button for this hub; DigitalOcean has no link for a
  listing that is not published.

## Terraform quickstart

Each module is a root module. Clone this repository (or pin a release tag),
choose the cloud's credentials as that provider documents, and apply. The
snippets show the variables with no default; see each module's `variables.tf`
for the rest (machine type, TLS mode, public domain and so on).

```bash
git clone https://github.com/agent-harbor/agent-harbor && cd agent-harbor
```

AWS ([`terraform/aws`](../../packaging/cloud-launchers/terraform/aws/)):

```bash
cd packaging/cloud-launchers/terraform/aws
terraform init && terraform apply \
  -var vpc_id=vpc-0123456789abcdef0 -var subnet_id=subnet-0123456789abcdef0 \
  -var ssh_cidr=203.0.113.7/32 -var "ssh_public_key=$(cat ~/.ssh/id_ed25519.pub)"
```

Google Cloud ([`terraform/gcp`](../../packaging/cloud-launchers/terraform/gcp/)):

```bash
cd packaging/cloud-launchers/terraform/gcp
terraform init && terraform apply \
  -var project=my-project -var 'ssh_source_ranges=["203.0.113.7/32"]' \
  -var "ssh_public_key=$(cat ~/.ssh/id_ed25519.pub)"
```

Microsoft Azure ([`terraform/azure`](../../packaging/cloud-launchers/terraform/azure/)):

```bash
cd packaging/cloud-launchers/terraform/azure
terraform init && terraform apply \
  -var 'ssh_source_ranges=["203.0.113.7/32"]' -var "ssh_public_key=$(cat ~/.ssh/id_ed25519.pub)"
```

Oracle Cloud ([`terraform/oci`](../../packaging/cloud-launchers/terraform/oci/)):

```bash
cd packaging/cloud-launchers/terraform/oci
terraform init && terraform apply \
  -var compartment_ocid=ocid1.compartment.oc1..example -var 'ssh_source_ranges=["203.0.113.7/32"]' \
  -var "ssh_public_key=$(cat ~/.ssh/id_ed25519.pub)"
```

Hetzner Cloud ([`terraform/hetzner`](../../packaging/cloud-launchers/terraform/hetzner/), or the `hcloud` script):

```bash
cd packaging/cloud-launchers/terraform/hetzner
terraform init && terraform apply \
  -var 'ssh_source_ranges=["203.0.113.7/32"]' -var "ssh_public_key=$(cat ~/.ssh/id_ed25519.pub)"

# or, with the hcloud CLI (add --dry-run to only render the first-boot file)
packaging/cloud-launchers/hetzner/launch-hcloud.sh \
  --ssh-key-file ~/.ssh/id_ed25519.pub --ssh-cidr 203.0.113.7/32
```

DigitalOcean ([`terraform/digitalocean`](../../packaging/cloud-launchers/terraform/digitalocean/)):

```bash
cd packaging/cloud-launchers/terraform/digitalocean
terraform init && terraform apply \
  -var 'ssh_source_ranges=["203.0.113.7/32"]' -var "ssh_public_key=$(cat ~/.ssh/id_ed25519.pub)"
```

OpenTofu works the same with `tofu` in place of `terraform`.

## Data safety

The hub's state lives on the separate data volume, which the Terraform modules
protect with `prevent_destroy` (and AWS with a `Retain` deletion policy). On
Google Cloud the disk refuses `terraform destroy` until you remove it from state
on purpose. Each provider's retention rules are
in the specification.

## What is built from where

A release tag runs the release pipeline, which assembles `stack.zip`, the
CloudFormation and ARM templates, `image-manifest.json` (the image each
launcher resolves, with the published id once the image is published) and
`SHA256SUMS`. See
[`packaging/cloud-launchers/image-manifest.json`](../../packaging/cloud-launchers/image-manifest.json).
