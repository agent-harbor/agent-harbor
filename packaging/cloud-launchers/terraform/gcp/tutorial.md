# Agent Harbor hub on Google Cloud

This walkthrough runs the Terraform module in this directory
(`packaging/cloud-launchers/terraform/gcp`) from Cloud Shell. It creates one
VM, a retained data disk, a static address and the firewall rules of the
self-hosted Agent Harbor OSS hub.

Cloud Shell opens a repository that Google does not own in a temporary
environment **without your credentials**, and your browser may ask you to
confirm that you trust the repository. Read `main.tf` first if you want to
know what it will create.

## 1. Sign in and choose the project

Cloud Shell started without your credentials, so sign in, then choose the
project the hub is created in. The image project (`agent-harbor-images`) is
separate and is only read.

```bash
gcloud auth login
gcloud auth application-default login
gcloud config set project YOUR_PROJECT_ID
```

## 2. Initialise

```bash
terraform init
```

## 3. Apply

`ssh_source_ranges` has no default on purpose: give the address range you will
connect from (a list), and the public half of your SSH key.

```bash
terraform apply \
  -var "project=$(gcloud config get-value project)" \
  -var 'ssh_source_ranges=["203.0.113.7/32"]' \
  -var "ssh_public_key=$(cat ~/.ssh/id_ed25519.pub)"
```

For a public domain with a Let's Encrypt certificate add
`-var public_domain=hub.example.com -var acme_email=you@example.com` and point
the domain's DNS record at the `external_ip` output. Without them the hub uses
its own internal CA. The other variables are in `variables.tf`.

## 4. Log in

On the VM (`ssh admin@EXTERNAL_IP`, with the key you passed as `ssh_public_key`):

```bash
sudo ah server bootstrap-token
```

On your workstation, log in at the name the hub's certificate covers: the
domain when you passed `public_domain`, the address otherwise. The `hub_url`
output is that URL.

```bash
ah login --server "$(terraform output -raw hub_url)" --bootstrap-token TOKEN
```

With the internal CA, the token carries the fingerprint of the hub's root
certificate, and `ah login` checks the hub against it.

## Without Cloud Shell

To run the module as an Infrastructure Manager deployment with
`gcloud infra-manager deployments apply`, follow the quickstart in
[the self-hosting guide](../../../../docs/guides/self-hosted-cloud-launchers.md#google-cloud-with-infrastructure-manager).

## Data safety

The data disk has `prevent_destroy`, so `terraform destroy` refuses while the
disk's resource is in the configuration. Removing the disk from state, or
applying a configuration without it, destroys or orphans it: before applying a
changed module, run `terraform plan` and confirm the disk is not destroyed.
