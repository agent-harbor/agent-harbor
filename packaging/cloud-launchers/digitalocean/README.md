# Agent Harbor hub on DigitalOcean

The 1-Click Droplet image is built by `packer.pkr.hcl`; the infrastructure
(Droplet, Block Storage volume at `/var/lib/ah`, Cloud Firewall, Reserved IP) is
`../terraform/digitalocean/`. See `specs/One-Click-Cloud-Launchers.md`, section 5.

Terraform quickstart:

```sh
cd packaging/cloud-launchers/terraform/digitalocean
tofu init
tofu apply -var 'ssh_public_key=ssh-ed25519 AAAA... you@host' \
           -var 'ssh_source_ranges=["203.0.113.7/32"]'
```

`doctl` one-liner (the Droplet's user data is the cloud-config
`../terraform/digitalocean/user-data.yaml.tftpl` with its placeholders filled in,
so Terraform is the supported route; create and attach the volume first):

```sh
doctl compute volume create agent-harbor-hub-data --region nyc3 --size 100GiB
doctl compute droplet create agent-harbor-hub --image agent-harbor-oss-hub \
  --size s-2vcpu-4gb --region nyc3 --volumes <volume-id> \
  --user-data-file user-data.yaml --ssh-keys <fingerprint>
```

On the first SSH login the message of the day (`motd/99-agent-harbor-hub`)
explains how to claim the hub, and (`motd/ah-hub-onboarding.sh`) offers to print
the one-time bootstrap token. The volume is not deleted with the Droplet.
