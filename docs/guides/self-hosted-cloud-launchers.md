# Self-Hosting Agent Harbor with a 1-Click Cloud Launcher

<!-- cspell:ignore volumeattachment -->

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

## Recovering a hub onto a retained data volume

The data volume outlives its instance, its stack or deployment, and its
Terraform state. There are two routes back to a hub on it:

- **The input route**, for every launcher: launch a new hub with the volume
  named. The launcher creates no data volume and attaches the named one; the
  volume stays outside the launcher's state, so no later apply, update or
  destroy of that launcher changes or deletes it.
- **The import route**, for the Terraform modules: leave the input unset and
  `terraform import` the volume into the module's own volume resource before
  the first apply. The module then manages the volume as if it had created it:
  `prevent_destroy` protects it and later plans include it.

If you still have the former Terraform state, you need neither: apply the
module again with that state, and it creates only what is gone.

| Launcher                                                                     | Parameter                 | The ID to give                                                            |
| ---------------------------------------------------------------------------- | ------------------------- | ------------------------------------------------------------------------- |
| AWS, Google Cloud, Azure, Oracle, Hetzner and DigitalOcean Terraform modules | `existing_data_volume_id` | the former module's `data_volume_id`, `data_disk` or `data_volume` output |
| AWS CloudFormation                                                           | `ExistingDataVolumeId`    | the former stack's `DataVolumeId` output (`vol-...`)                      |
| Azure ARM template and Bicep                                                 | `existingDataVolumeId`    | the former deployment's `dataDiskId` output (the disk's resource ID)      |
| Oracle Cloud Resource Manager stack                                          | `existing_data_volume_id` | the former stack's `data_volume` output (the volume's OCID)               |

With the input the launcher checks, before it creates the instance, that the
volume is in the instance's region and zone. The Terraform modules also refuse
a volume that is still attached to an instance before they create anything,
except Azure's: there, and with CloudFormation, a disk or volume still
attached fails the attachment after the instance is created (CloudFormation
then rolls the stack back and terminates the new instance). The ARM template
refuses a disk that is not detached before it creates the VM.

Either way, the hub boots as a new instance on a retained volume: the TLS mode
and the database recorded on the volume win over the new launcher's
parameters, a hub that was already claimed is not bootstrapped again (its
owner and API keys stay valid), the new launch's SSH key is installed for
`admin`, and the existing file system is left alone.

The launchers never force-detach a volume. So recover in three steps:

1. Stop or terminate the former instance (if it still exists).
2. Detach the volume from it.
3. Launch with the input set, in the volume's region and zone; or import the
   volume, then apply.

For the import route, run `terraform init` in the module's directory with an
empty state, give `terraform import` the same `-var` options as the apply, and
set the inputs each provider's section names so that the volume matches the
module's configuration: a volume that differs in an attribute the provider
cannot change in place (its name, region, zone or key) would be replaced,
which `prevent_destroy` refuses. Run `terraform plan` and check that it
creates the instance and the attachment and changes the volume at most in
place before you apply. If you call the module from a configuration of your
own, prefix each address with the module's (`module.hub.` and so on).

The new instance gets a new public address: if the hub has a `public_domain`,
point its DNS record at the new address.

### AWS

```bash
aws ec2 stop-instances --instance-ids i-0123456789abcdef0        # or terminate-instances
aws ec2 detach-volume --volume-id vol-0123456789abcdef0
aws ec2 describe-volumes --volume-ids vol-0123456789abcdef0 \
  --query 'Volumes[0].[AvailabilityZone,Size,KmsKeyId]'          # the subnet must be in this zone
```

Input route: launch with a `subnet_id` (CloudFormation: `SubnetId`) in that
availability zone and `-var existing_data_volume_id=vol-0123456789abcdef0`
(CloudFormation: `ExistingDataVolumeId`, one ID). A volume in another zone, or
one that is not detached, is refused before anything is created; one in
another region is not found. The stack and the module do not create a KMS key
either: the volume keeps its own.

Import route: the volume and its KMS key (the key ID is the last part of the
`KmsKeyId` above), with `subnet_id` in the volume's zone and
`data_volume_size_gib` set to its size:

```bash
terraform import <the apply's -var options> 'aws_kms_key.data[0]' 1234abcd-12ab-34cd-56ef-1234567890ab
terraform import <the apply's -var options> 'aws_ebs_volume.data[0]' vol-0123456789abcdef0
```

### Google Cloud

```bash
gcloud compute instances stop agent-harbor-hub --zone us-central1-a      # or instances delete
gcloud compute instances detach-disk agent-harbor-hub --disk agent-harbor-hub-data --zone us-central1-a
```

Input route: apply with `-var zone=<the disk's zone>` (and its `region`) and
`-var existing_data_volume_id=projects/<project>/zones/<zone>/disks/<name>`. A
disk in another zone or another project than `project`, or one still attached
to an instance, is refused before anything is created.

Import route: with `name` such that the disk is `<name>-data`, `zone` and
`region` the disk's, and `data_disk_type` and `data_disk_size_gb` its type and
size:

```bash
terraform import <the apply's -var options> 'google_compute_disk.data[0]' projects/<project>/zones/<zone>/disks/<name>-data
```

### Microsoft Azure

```bash
az vm deallocate --resource-group agent-harbor-hub-rg --name agent-harbor-hub   # or az vm delete
az vm disk detach --resource-group agent-harbor-hub-rg --vm-name agent-harbor-hub --name agent-harbor-hub-data
```

Input route: deploy with `existingDataVolumeId` (Terraform:
`-var existing_data_volume_id=<the disk's resource ID>`) in the disk's region
(`location`). The disk may stay in the former resource group: use a new
`vmName` (Terraform: `name`) or a new resource group, so the new deployment's
resources do not collide with the former ones. Do not delete the former
resource group while the disk is in it: that deletes the disk. A disk in
another region, or a zonal disk, is refused before the VM is created. A disk
that is not detached is refused before the VM is created by the ARM template,
but by the Terraform module only when it attaches the disk, after the VM
exists: detach it first.

Import route (Terraform): the module's resource group holds the disk, so import
both, with `name` such that they are `<name>-rg` and `<name>-data`, `location`
their region and `data_disk_size_gb` the disk's size. The former VM, its
network interface, public IP, security group and virtual network must be gone
from that group first (`az vm delete`, then the `<name>-nic`, `<name>-ip`,
`<name>-nsg` and `<name>-vnet` resources), because the module creates them
again under the same names:

```bash
terraform import <the apply's -var options> azurerm_resource_group.hub \
  /subscriptions/<subscription>/resourceGroups/<name>-rg
terraform import <the apply's -var options> 'azurerm_managed_disk.data[0]' \
  /subscriptions/<subscription>/resourceGroups/<name>-rg/providers/Microsoft.Compute/disks/<name>-data
```

### Oracle Cloud

```bash
oci compute instance action --action STOP --instance-id ocid1.instance.oc1..example   # or instance terminate
oci compute volume-attachment list --instance-id ocid1.instance.oc1..example          # the attachment's id
oci compute volume-attachment detach --volume-attachment-id ocid1.volumeattachment.oc1..example
```

Input route: apply the module with
`-var existing_data_volume_id=<the volume's OCID>`, or create the stack with
that OCID in its recovery field. The instance is placed in the volume's
availability domain; a module given a different `availability_domain`, or a
volume with an attachment that is not detached, is refused before anything is
created. Oracle lists a volume's attachments per compartment of the attaching
instance, so the module looks in two: the volume's compartment and the
deployment's (`compartment_ocid`). An attachment by an instance in any other
compartment is not seen, and the new attachment then fails after the instance
is created: detach the volume first.

Import route (Terraform CLI; a Resource Manager stack uses the recovery
field): with `availability_domain` set to the volume's (the module otherwise
takes the region's first), `compartment_ocid` the volume's compartment and
`data_volume_size_gb` its size:

```bash
terraform import <the apply's -var options> 'oci_core_volume.data[0]' ocid1.volume.oc1..example
```

### Hetzner Cloud

```bash
hcloud server poweroff agent-harbor-hub      # or hcloud server delete
hcloud volume detach agent-harbor-hub-data
```

Input route: apply with `-var existing_data_volume_id=<the volume's ID>` and
the volume's `location`. An ID that names no volume of the project, a volume in
another location, or one attached to a server, is refused before anything is
created.

Import route: with `location` the volume's, `name` such that the volume is
`<name>-data`, and `data_volume_size_gb` its size:

```bash
terraform import <the apply's -var options> 'hcloud_volume.data[0]' <the volume's ID>
```

### DigitalOcean

```bash
doctl compute droplet-action power-off <droplet-id>     # or doctl compute droplet delete
doctl compute volume-action detach <volume-id> <droplet-id>
doctl compute volume get <volume-id> --format Name,Region,Size
```

Input route: apply with `-var existing_data_volume_id=<the volume's ID>` and
the volume's `region`. DigitalOcean's provider finds a volume by name, not by
ID, so the module looks the volume up by name in `region` and checks that it
has the given ID: if the volume's name is not `<name>-data` (the name this
module gives it), also set `-var existing_data_volume_name=<its name>`. A
volume that is not in `region` under that name, or one attached to a Droplet,
is refused before anything is created.

Import route: with `region` the volume's, `name` such that the volume is
`<name>-data`, and `data_volume_size_gb` its size:

```bash
terraform import <the apply's -var options> 'digitalocean_volume.data[0]' <the volume's ID>
```

The rules behind this are in
[Recovering a hub onto a retained data volume](../../specs/One-Click-Cloud-Launchers.md#recovering-a-hub-onto-a-retained-data-volume).

## What is built from where

A release tag runs the release pipeline, which assembles `stack.zip`, the
CloudFormation and ARM templates, `image-manifest.json` (the image each
launcher resolves, with the published id once the image is published) and
`SHA256SUMS`. See
[`packaging/cloud-launchers/image-manifest.json`](../../packaging/cloud-launchers/image-manifest.json).
