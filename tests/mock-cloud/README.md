# Cloud-adapter mock lanes (host processes)

Verifies that every SC13 cloud VM adapter (`aws-ec2`, `gcp-compute`,
`azure-vm`, `oci-compute`, `hetzner-cloud`, `digitalocean`, `ovh-cloud`,
`openstack`) emits the correct **create-VM request** and carries the
**BI1 bootstrap blob** across the wire — by driving
`ah <agent> --sandbox vm --vm-orchestrator <cloud>` against mock cloud
APIs that run as **ordinary host processes**:

- **AWS** → [Moto](https://docs.getmoto.org) (a stateful EC2 simulator),
  so `DescribeImages`→`RunInstances` and the UserData round-trip are
  exercised realistically. Seeded with an AMI carrying the `ah-name`, `ah-arch`, `ah-channel` and `ah-version` tags the launcher selects by.
- **everything else** → wiremock instances seeded from the per-cloud
  mapping corpus in `mappings/<cloud>/`.

No Incus, no NixOS images, no VM boots. The full agent lifecycle
(enrollment → agent run → AHR) belongs to `tests/sc15-incus/`, which is
reserved for **real substrates** (k3s, Nomad, KubeVirt) that run actual
agent sessions.

## How it works

A fake instance never boots, so each lane asserts on what a mock can
prove: the create request reached the mock (Moto `DescribeInstances` /
the wiremock request journal) and its body carried the BI1 cloud-config
carrier (the `/var/lib/ah/bootstrap.json` write_files document, raw or
base64). The carrier-bearing `create_vm` runs during session start —
before the (doomed) enrollment wait and temporary-VM cleanup — so the
launch is bounded with a timeout and we inspect the mock afterwards.

`ah <agent>` drives a TUI that needs a real terminal; `ptyrun.py`
attaches it to a fixed-size pseudo-terminal (a 0×0 winsize panics the
vt100 grid) and passes argv verbatim.

## Usage

```bash
# all clouds (builds ah via nix .#agent-harbor if AH_BIN is unset)
tests/mock-cloud/run.sh

# a subset
tests/mock-cloud/run.sh aws gcp openstack

# use a pre-built binary
AH_BIN=./"${CARGO_TARGET_DIR:-target}"/debug/ah tests/mock-cloud/run.sh

tests/mock-cloud/run.sh --list
```

## Layout

```
tests/mock-cloud/
├── run.sh              # launch mocks (host procs) → run scenarios → tear down
├── lib.sh              # assertions + scenario_launch (ptyrun)
├── ptyrun.py           # fixed-size PTY launcher (verbatim argv)
├── mocks.nix           # Moto python env + wiremock jar/JRE
├── mappings/<cloud>/   # wiremock create-VM stub corpus
└── scenarios/<cloud>.sh
```

> Do not pass the `ah` path to the scenarios as `AH_BIN`: `ah` reads the
> `AH_BIN` environment variable and re-execs through it, so the harness
> uses `AH_MOCK_BIN` internally and never leaks `AH_BIN` into ah's env.
