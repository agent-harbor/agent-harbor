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

# on your workstation: paste the token into a file only you can read
ah login --server https://<address> --bootstrap-token-file <file>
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

### Provider versions and checksums

Each module directory carries a committed `.terraform.lock.hcl` that pins one
exact provider version, with the checksums of its release archives for Linux
and macOS on `amd64` and `arm64`. Its entries are OpenTofu registry addresses
(`registry.opentofu.org/...`), so which runs it pins depends on the tool:

- **OpenTofu runs are pinned** on those four platforms. `tofu init` in a module
  directory installs the locked version and checks its checksum. Add
  `-lockfile=readonly` to make OpenTofu refuse, rather than record, anything
  the lock does not already hold:

  ```bash
  tofu init -lockfile=readonly && tofu apply ...
  ```

- **Terraform runs are not pinned.** Terraform looks up providers under
  `registry.terraform.io/...`, finds no entry for them in the committed lock,
  and installs the newest release the module's `>=` version constraint allows.
  The same holds for the services that run Terraform for you: Google Cloud
  Infrastructure Manager and the Oracle Cloud Resource Manager stack.

To pin your own Terraform runs, record a lock once, keep it with your copy of
the module, and make every later `init` read it without changing it:

```bash
cd packaging/cloud-launchers/terraform/aws
terraform providers lock \
  -platform=linux_amd64 -platform=linux_arm64 \
  -platform=darwin_amd64 -platform=darwin_arm64
terraform init -lockfile=readonly && terraform apply ...
```

`terraform providers lock` records the newest version the constraint allows
at the time you run it, which need not be the version in the OpenTofu entry
of the same file. `-lockfile=readonly` then makes `terraform init` refuse any
other version or a checksum that differs.

### Google Cloud with Infrastructure Manager

> **Status: not run.** Nothing below was run against a Google Cloud project (no
> credentials were available). Every `gcloud` command and flag was checked
> against the local help pages of gcloud 565.0.0 (2026-11-24), not
> against a deployment. Items that could not be checked are marked
> _not verified_.

Infrastructure Manager runs the same Terraform module
([`terraform/gcp`](../../packaging/cloud-launchers/terraform/gcp/)) as a managed
deployment, so nothing is installed beside `gcloud`. The module creates a static
address, a retained data disk, two firewall rules and the VM, and reads the
image from the `agent-harbor-images` project; the service account the
deployment runs as needs the rights to create those resources in your project
(the roles are _not verified_ and are not named here).

1. Enable the API. The service name `config.googleapis.com` is the host of the
   `config/v1` API that `gcloud infra-manager` calls (read from gcloud's own
   client); that enabling it is sufficient is _not verified_.

   ```bash
   gcloud services enable config.googleapis.com --project=YOUR_PROJECT_ID
   ```

2. Write the inputs. `--input-values` accepts scalar values only, and
   `ssh_source_ranges` is a list, so use a `.tfvars` file:

   ```bash
   cat > hub.tfvars <<EOF
   project           = "YOUR_PROJECT_ID"
   ssh_source_ranges = ["203.0.113.7/32"]
   ssh_public_key    = "$(cat ~/.ssh/id_ed25519.pub)"
   EOF
   ```

3. Create the deployment. The deployment is named by its full resource name,
   `projects/PROJECT/locations/LOCATION/deployments/NAME`; the example uses
   `us-central1` and `agent-harbor-hub`. `SERVICE_ACCOUNT` is
   `projects/YOUR_PROJECT_ID/serviceAccounts/NAME@YOUR_PROJECT_ID.iam.gserviceaccount.com`.
   Pick one source.

   From this repository on GitHub (`stable` branch):

   ```bash
   gcloud infra-manager deployments apply \
     projects/YOUR_PROJECT_ID/locations/us-central1/deployments/agent-harbor-hub \
     --git-source-repo=https://github.com/agent-harbor/agent-harbor.git \
     --git-source-directory=packaging/cloud-launchers/terraform/gcp \
     --git-source-ref=stable \
     --inputs-file=hub.tfvars \
     --service-account=SERVICE_ACCOUNT
   ```

   Or from a checkout (the module is self-contained, which `--local-source`
   requires; that this exact layout is accepted is _not verified_):

   ```bash
   gcloud infra-manager deployments apply \
     projects/YOUR_PROJECT_ID/locations/us-central1/deployments/agent-harbor-hub \
     --local-source=packaging/cloud-launchers/terraform/gcp \
     --inputs-file=hub.tfvars \
     --service-account=SERVICE_ACCOUNT
   ```

   `--gcs-source=gs://BUCKET/OBJECT` takes a Cloud Storage object instead. For
   scalar-only inputs, `--input-values=project=YOUR_PROJECT_ID,ssh_public_key=...`
   replaces `--inputs-file`. Add `--async` to return before the deployment
   finishes.

4. Read the outputs (`external_ip`, `hub_url`, `data_disk`; where they appear in
   the description is _not verified_), then log in as in the walkthrough:

   ```bash
   gcloud infra-manager deployments describe \
     projects/YOUR_PROJECT_ID/locations/us-central1/deployments/agent-harbor-hub
   ```

5. Delete. The data disk has `prevent_destroy`, so a deletion that destroys the
   resources is expected to be refused (_not verified_). To remove only the
   deployment and keep every resource, abandon them:

   ```bash
   gcloud infra-manager deployments delete \
     projects/YOUR_PROJECT_ID/locations/us-central1/deployments/agent-harbor-hub \
     --delete-policy=abandon
   ```

Not verified: the Marketplace or Console link that would launch this from a
browser; none is offered here.

## Choosing the database

The hub runs on SQLite by default. Each launcher has one parameter that selects
PostgreSQL instead. The launcher writes it into `/etc/ah/hub-launcher.env` as
`AH_DATABASE_BACKEND=<value>`, and the appliance's first-boot unit reads it once
and records the choice on the data volume. Allowed values are `sqlite` (the
default) and `postgresql`; any other value is refused before an instance exists.

| Launcher                                                                     | Parameter            | Where it is set                              |
| ---------------------------------------------------------------------------- | -------------------- | -------------------------------------------- |
| AWS, Google Cloud, Azure, Oracle, Hetzner and DigitalOcean Terraform modules | `database_backend`   | `-var database_backend=postgresql`           |
| Oracle Cloud Resource Manager stack                                          | `database_backend`   | the Database group of the stack's form       |
| AWS CloudFormation                                                           | `DatabaseBackend`    | the Database group of the stack's parameters |
| Azure ARM template and Bicep                                                 | `databaseBackend`    | the deployment parameter                     |
| Hetzner `launch-hcloud.sh`                                                   | `--database-backend` | `--database-backend postgresql`              |

**Sizing: PostgreSQL needs an instance with at least 8 GiB of RAM (the default
settings); on a smaller instance the boot-time selection refuses PostgreSQL and the hub does not start (the refusal is on the serial console).** The
default machine types of the launchers are sized for SQLite, so choose a larger
type (for example `m7i.large` on AWS) together with `postgresql`.

The choice belongs to the data volume: a volume that already holds the other
database is refused at boot rather than migrated, so decide before the first
launch.

## Data safety

The hub's state lives on the separate data volume, which the Terraform modules
protect with `prevent_destroy` (and AWS with a `Retain` deletion policy).
`prevent_destroy` refuses only while the volume's resource is in the
configuration you apply: before applying a changed module, a moved module
source or a configuration without the volume, run `terraform plan` and confirm
the volume is not destroyed. Each provider's retention rules are in the
[specification](../../specs/One-Click-Cloud-Launchers.md).

To bring a hub back on a volume that survived its instance or its Terraform state, stop the former
instance, detach the volume and launch again with the existing volume named; see
[Recovering a hub onto a retained data volume](../../specs/One-Click-Cloud-Launchers.md#recovering-a-hub-onto-a-retained-data-volume).

## What is built from where

A release tag runs the release pipeline, which assembles `stack.zip`, the
CloudFormation and ARM templates, `image-manifest.json` (the image each
launcher resolves, with the published id once the image is published) and
`SHA256SUMS`. See
[`packaging/cloud-launchers/image-manifest.json`](../../packaging/cloud-launchers/image-manifest.json).
