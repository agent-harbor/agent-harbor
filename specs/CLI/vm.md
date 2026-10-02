# AH CLI: VM Management and Orchestration

[← Back to CLI Overview](README.md)

---

## 11) VM Management (`ah vm ...`)

VM management commands for listing and controlling virtual machines across
all available orchestrator backends (local: Tart, Lima, QEMU/KVM, Hyper-V;
cloud: AWS EC2, GCP Compute, Azure VM, OCI Compute, Hetzner Cloud,
DigitalOcean, OVH Public Cloud, OpenStack — per [SC13]) and
for driving the **project VM recipe** pipeline that produces Layer-3
project images.

The `ah vm` subcommand auto-detects available local orchestrators based
on the current platform. Cloud orchestrators are opt-in via the
`--orchestrator <cloud-id>` flag and require their respective credentials
in environment variables. Use `--orchestrator` to explicitly select a
backend. Recipe-driven commands (`build`, `rebuild`, `gc`, `promote`,
`inspect`, `shell`, `import`, `starting-point`) additionally honour
`--backend` to override which backend the recipe targets.

GLOBAL FLAGS (apply to every `ah vm` subcommand):

- `--orchestrator <auto|tart|lima|qemu|hyperv|gosti|aws-ec2|gcp-compute|azure-vm|oci-compute|hetzner-cloud|digitalocean|ovh-cloud|openstack>`: Select backend
  (default: `auto`, or `$AH_VM_ORCHESTRATOR` when set). `gosti` selects the
  thin binding to the gosti `vm-harness` VM backend library (local subprocess,
  or a remote `vm-harness serve` when `AH_VM_HARNESS_REMOTE` is set); see
  [The gosti substrate](../VM-Orchestration/VM-Orchestration-Overview.md#the-gosti-substrate-gostiorchestrator)
  for its transports, configuration variables and error mapping.
  Cloud backends (SC13) construct from environment-
  variable credentials per the
  [Cloud-VM-Adapters.md](../Cloud-VM-Adapters.md) credential discovery
  contract:
  - `aws-ec2`: `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/`AWS_REGION`
    (or `~/.aws/credentials` profile per `AWS_PROFILE`, or EC2 IMDSv2
    IAM role).
  - `gcp-compute`: `GOOGLE_CLOUD_PROJECT` + `GCP_ZONE` (and ADC).
  - `azure-vm`: `AZURE_SUBSCRIPTION_ID` + `AZURE_RESOURCE_GROUP` +
    `AZURE_LOCATION` + `AZURE_ACCESS_TOKEN`.
  - `hetzner-cloud`: `HCLOUD_TOKEN` + `HCLOUD_LOCATION`.
  - `digitalocean`: `DIGITALOCEAN_TOKEN` + `DO_REGION`.
  - `oci-compute`: `OCI_TENANCY_OCID` + `OCI_COMPARTMENT_OCID` +
    `OCI_REGION`.
  - `ovh-cloud`: `OVH_APPLICATION_KEY` + `OVH_APPLICATION_SECRET` +
    `OVH_CONSUMER_KEY` + `OVH_PROJECT_ID` + `OVH_REGION`.
  - `openstack`: `OS_AUTH_URL` + `OS_PROJECT_NAME` + `OS_USERNAME` +
    `OS_PASSWORD` + `OS_REGION_NAME`.
- `--json`: Emit machine-readable JSON instead of a table.

[SC13]: ../../milestones/AH-Server-Consolidation.plan.org

See also: [Project-VM-Recipes.md](../Project-VM-Recipes.md),
[AH-Server-Consolidation.plan.org](../../milestones/AH-Server-Consolidation.plan.org),
[Session-Starting-Points.md](../Session-Starting-Points.md),
[Cloud-VM-Adapters.md](../Cloud-VM-Adapters.md),
[Cloud-VM-Base-Images.md](../Cloud-VM-Base-Images.md).

### ah vm list

```text
ah vm list [OPTIONS]

DESCRIPTION
  List all virtual machines across all available orchestrators (or a specific
  one selected via --orchestrator). Displays each VM's ID, name, state, and
  managing orchestrator.

OPTIONS
  --orchestrator <NAME>   Orchestrator backend (auto, lima, qemu, hyperv).
                          Default: auto (detect all available backends).
  --json                  Output results in JSON format instead of a table.
```

EXAMPLES:

```bash
# List all VMs across all orchestrators
ah vm list

# List VMs from Lima only
ah vm list --orchestrator lima

# List VMs in JSON format for scripting
ah vm list --json
```

### ah vm start

```text
ah vm start <VM> [OPTIONS]

DESCRIPTION
  Start a stopped virtual machine. The VM is identified by name or ID.
  When multiple orchestrators are available, all are searched to find the VM.

ARGUMENTS
  <VM>                    Name or ID of the VM to start.

OPTIONS
  --orchestrator <NAME>   Restrict search to a specific orchestrator.
```

### ah vm stop

```text
ah vm stop <VM> [OPTIONS]

DESCRIPTION
  Stop a running virtual machine. By default, a graceful ACPI shutdown is
  attempted. Use --force for immediate termination.

ARGUMENTS
  <VM>                    Name or ID of the VM to stop.

OPTIONS
  --orchestrator <NAME>   Restrict search to a specific orchestrator.
  --force                 Force-stop the VM (immediate poweroff).
```

### ah vm delete

```text
ah vm delete <VM> [OPTIONS]

DESCRIPTION
  Delete a virtual machine and all its associated resources (disks, snapshots,
  configuration). By default, a running VM cannot be deleted; use --force to
  stop it first.

ARGUMENTS
  <VM>                    Name or ID of the VM to delete.

OPTIONS
  --orchestrator <NAME>   Restrict search to a specific orchestrator.
  --force                 Force-delete: stop a running VM before deleting.
```

### ah vm snapshot

```text
ah vm snapshot create <VM> <NAME> [OPTIONS]
ah vm snapshot restore <VM> <NAME> [OPTIONS]
ah vm snapshot list <VM> [OPTIONS]
```

DESCRIPTION

Accepted VM snapshot commands. They provide cross-backend create, restore, and list operations using each orchestrator's closest snapshot primitive.

ARGUMENTS

- `VM`: VM name or ID.
- `NAME`: Snapshot label for `create` and `restore`.

OPTIONS

- `--orchestrator <NAME>`: Restrict operation to a specific orchestrator.
- `--json`: Emit machine-readable JSON for supported output paths.

### ah vm build (SC4)

```text
ah vm build [OPTIONS]

DESCRIPTION
  Execute a project VM recipe (`.ah/vm-recipe.toml` or
  `.ah/devcontainer-recipe.toml`) and produce a Layer-3 image. When no
  `--recipe` is given the CLI walks up from the current working
  directory looking for an `.ah/` directory containing one. On Linux
  hosts that find BOTH a VM recipe and a devcontainer recipe at the
  same ancestor, the devcontainer recipe is preferred; on macOS, the
  VM recipe wins. Override either default with `--recipe PATH`.

OPTIONS
  --recipe <PATH>         Path to the recipe TOML file. Default:
                          discover by walking up from cwd.
  --backend <NAME>        Override the auto-selected backend
                          (`tart`, `lima`, `qemu`, `kubevirt`).
                          Auto-selection: `macos-*` family → `tart`;
                          `linux-*` family → `lima` (macOS host) or
                          `qemu` (Linux host).
  --tag <NAME>            Override the output image tag.
  --cache-from <IMAGE>    Seed the stage cache with another image's
                          results. Useful for warming cold builds in CI.
  --from-stage <NAME>     Bypass the cache for the named stage and
                          every stage after it. Earlier stages still
                          honour cached results. SC22 C1e: the driver
                          now computes a per-stage cache-key chain
                          (`sha256(recipe-meta + base-digest + chain
                          (stage_0..=N_keys))`) so a modification to
                          stage K only changes the K-th key and
                          beyond, leaving earlier keys stable. The
                          chain is surfaced via
                          `BuildOutcome::stage_cache_keys` so
                          `ah vm inspect` can render it; with
                          `--from-stage K --verbose` each stage logs
                          whether its key was treated as invalidated.
  --no-cache              Force every stage to re-run (bypass cache).
  --keep-on-failure       Leave the build VM around for debugging
                          when a stage fails.
  --auto                  Non-interactive: assume "yes" for all
                          prompts.

OUTPUT
  Prints either:
    "cache hit: image <name> (key <cache_key>)"            (full cache hit)
  or:
    "built image: <name> (key <cache_key>)" followed by    (cache miss)
    "  stage <name>: exit <code> in <ms> ms"   per stage
    "  stage <name>: skipped (only_if=false)"  for filtered stages
```

See [Project-VM-Recipes.md](../Project-VM-Recipes.md) for the full recipe
file format, cache key composition, stage DSL (`only_if`), retention
policy, base lineage, and per-substrate behaviour.

### ah vm rebuild (SC4)

```text
ah vm rebuild [RECIPE] [OPTIONS]

DESCRIPTION
  Convenience alias for `ah vm build --no-cache`. Re-builds the recipe
  from scratch, bypassing every cached stage. Useful when a base image
  has been rotated or when the recipe driver's content-addressed cache
  is corrupted.

ARGUMENTS
  RECIPE                  Optional recipe path (same default as
                          `ah vm build`).

OPTIONS
  --backend <NAME>        Override the auto-selected backend.
  --tag <NAME>            Override the output image tag.
```

### ah vm gc (SC4)

```text
ah vm gc [OPTIONS]

DESCRIPTION
  Apply the recipe's retention policy to locally cached images. Walks
  every available orchestrator's image store, filters for entries that
  match the `ah-*` naming pattern, and deletes anything beyond the
  retention thresholds.

OPTIONS
  --keep <N>              Override the recipe's `keep_count`: retain
                          the N most recent images per family.
  --older-than <DUR>      Override the recipe's `keep_for`. Accepted
                          units: `s`, `m`, `h`, `d`, `w` (e.g. `30d`,
                          `12h`, `7w`). SC22 C1d: enforced via
                          `VmOrchestrator::image_created_at`. Backends
                          that don't expose per-image timestamps (every
                          backend except Tart + the mock today) emit a
                          one-line NOTE and fall back to the `--keep`
                          heuristic for their candidates.
  --dry-run               Print what would be deleted; do not actually
                          delete anything. Exit 0.

OUTPUT
  Either "Nothing to GC.\n" or:
    "Deleted <name> (<backend>)."   per image, or
    "Would delete:\n  <name> (<backend>)"  in --dry-run mode.
```

### ah vm promote (SC4)

```text
ah vm promote <IMAGE> --to <TAG>

DESCRIPTION
  Repoint a rolling alias (e.g. `:latest`) at a specific image. Useful
  for promoting a candidate build to the rolling tag downstream
  consumers reference. Per-backend semantics: re-tags the named image
  in-place.

ARGUMENTS
  <IMAGE>                 The image whose alias should be re-pointed.

OPTIONS
  --to <TAG>              The new tag to make point at IMAGE.
                          Required.

BEHAVIOR (SC22 C1a)
  Walks the available orchestrators and dispatches to the first one
  that owns IMAGE, then invokes `VmOrchestrator::tag_image(image,
  tag)`. Tart implements this by cloning the source bundle under the
  new name (Tart has no first-class "tag" primitive; aliasing happens
  via clone). Backends that do not implement `tag_image` return
  `VmError::NotAvailable` and the CLI prints a clear "backend X does
  not support tag_image" diagnostic.
```

### ah vm inspect (SC4)

```text
ah vm inspect <IMAGE> [OPTIONS]

DESCRIPTION
  Print provenance, cache key, and base lineage for a locally cached
  image. Walks every available orchestrator's image store; the first
  one that knows the image wins.

ARGUMENTS
  <IMAGE>                 The image to inspect.

OPTIONS
  --recipe                Print only the recipe TOML embedded in the
                          image's immutable provenance. Fails when the
                          selected image predates recipe provenance.
  --cache-key             Print only the cache key.
  --json                  Emit a versioned JSON object. Applies to the
                          normal view and either projection.

  --recipe and --cache-key are mutually exclusive.

OUTPUT
  The normal human view prints the image, owning backend, integrity
  digest, validated catalog artifact identity, layer, recipe/cache/source
  provenance, execution target, and complete Layer-4 -> Layer-3 ->
  Layer-2 base lineage. An image that is not managed by the local
  starting-point catalog still prints its backend and digest, followed by
  an explicit "metadata: unavailable" line.

  --recipe prints the exact persisted TOML bytes in human mode.
  --cache-key prints the cache key followed by a newline in human mode.

  JSON output always has schema_version, found, and image. The normal
  found=true document also has backend, digest, metadata_source,
  artifact (nullable), and base_lineage. Projection documents add
  projection plus recipe_toml or cache_key. A missing image is a
  successful found=false JSON document with null backend/digest/artifact
  and an empty base_lineage.

  The command validates the selected catalog artifact's canonical
  identity, indexed fields, layer/type continuity, and every persisted
  parent before rendering provenance. An ambiguous or duplicate provider
  reference, malformed/missing lineage, backend read error, or unavailable
  required digest is an error; these conditions are never reported as image
  absence. File-backed VM providers may hash the complete image to produce
  the integrity digest, so inspection cost is proportional to image size and
  hashing failures are fatal. Current local VM/devcontainer builds persist
  verbatim validated recipe TOML, capped at 1 MiB, in immutable catalog
  metadata. AH never substitutes resolved host secret values into these
  bytes, but all user-authored literals are retained and must not contain
  secrets. Normal output does not include recipe TOML; only the explicit
  --recipe projection returns it.
  Reading provider-native metadata directly from images before falling
  back to this catalog remains tracked by SC4.
```

### ah vm shell (SC4)

```text
ah vm shell <IMAGE> [OPTIONS]

DESCRIPTION
  Boot the named image into a debug VM, open an interactive SSH shell,
  and shut the VM down on exit. Intended for interactively debugging
  recipe stage failures.

ARGUMENTS
  <IMAGE>                 Image name (`<name>:<tag>` or `<name>`).

OPTIONS
  --user <USER>           User to SSH in as.
  --tag <TAG>             Override the tag part of IMAGE.

BEHAVIOR (SC22 C1b)
  Clones IMAGE to an ephemeral VM name (`ah-shell-<image>-<ts>-<pid>`)
  via `create_vm`, boots it via `start_vm`, resolves the SSH endpoint
  via `ssh_endpoint`, then `exec`s an interactive `ssh` child with
  stdin/stdout/stderr inherited. The ephemeral is force-stopped + deleted
  through an RAII guard when the SSH child exits or the process is
  cancelled, so it never leaks. Cloning (vs `tart run` against the
  source bundle directly) preserves the source image from in-place
  mutations.
```

### ah vm import (SC4)

```text
ah vm import <PATH> --as <NAME> [OPTIONS]

DESCRIPTION
  Sideload a prebuilt artifact (qcow2, OVF, Tart bundle, KubeVirt
  export) into the local image store under the chosen name. Useful for
  shipping golden images out-of-band from CI artifact stores.

ARGUMENTS
  <PATH>                  Path to the artifact on disk.

OPTIONS
  --as <NAME>             The in-store name the import lands under.
                          Required.
  --backend <NAME>        Choose which backend's store receives the
                          import.
  --replace               Atomically replace NAME if it already exists.
                          This is an explicit destructive opt-in and is
                          rejected by backends without safe replacement.

BEHAVIOR (SC22 C1c)
  Validates that PATH exists, then dispatches by backend id:
    Tart: shells out to `tart import <path> <name>` (Tart's own
          loader; handles the bundle format natively).
    QEMU and Lima: stage the complete disk beside the destination while
          holding the alias lock, sync the staged file, atomically rename
          it into place, then sync the image-store directory so the alias
          update is durable across a host crash.
          Existing aliases are refused unless `--replace` is present;
          failures before the atomic rename preserve the old alias. If the
          rename succeeds but syncing the directory fails, the command exits
          non-zero and reports that the complete new alias is already visible
          while crash durability is indeterminate. Callers must inspect the
          alias before retrying and must not assume the old image remains.
    Other backends: bail with a clear unsupported-operation message.
          Tart imports remain create-only; use a unique import name and
          `ah vm promote` when replacement is required.
```

### ah vm starting-point (SC11)

```text
ah vm starting-point [OPTIONS]

DESCRIPTION
  Materialize a Layer-4 per-commit image on top of a Layer-3 project
  image. The output image is tagged
  `<recipe.name>:startingpoint-<short-sha>` (clean mode) or
  `<recipe.name>:startingpoint-<short-sha>-dirty` (dirty mode) so
  multiple per-commit starting points can co-exist locally without
  name collisions. Internally the command re-uses the `ah vm build`
  driver with a tag override, so cache-key + per-substrate dispatch
  semantics are identical to a normal Layer-3 build.

OPTIONS
  --from-recipe <PATH>    Path to `.ah/devcontainer-recipe.toml` or
                          `.ah/vm-recipe.toml`. Auto-discovered when
                          unset (same walk-up rules as `ah vm build`).
  --clean                 (default) Check out HEAD (or the ref given
                          by `--ref`) on top of the Layer-3 image and
                          run the project's build command. Any local
                          uncommitted changes are dropped inside the
                          image.
  --dirty                 Use a dirty source state already materialized
                          by the cross-environment ah-workspace-delta
                          path. Direct host-share copying is not
                          supported.
                          Mutually exclusive with `--clean`.
  --ref <REF>             Commit ref to materialize in `--clean` mode.
                          Default: `HEAD`.
  --backend <NAME>        Override the auto-selected backend.
  --dry-run               Render the plan and exit without invoking
                          the build.

BEHAVIOR
  - Dirty VM/container starting points are provisioned by computing an
    `ah-workspace-delta` on the host, copying the serialized payload as
    a recipe host file, and applying it inside the target environment
    with `ah workspace delta apply`. Only tracked committed, staged, and
    unstaged source changes are included; untracked host files are not
    copied into cross-OS VM/container starting points.
  - The in-container starting-point stage receives mode + ref via
    `AH_STARTING_POINT_MODE` and `AH_STARTING_POINT_REF` env vars.
    Dirty mode receives `AH_WORKSPACE_DELTA_FILE`; callers that apply a
    delta out of band may set `AH_WORKSPACE_DELTA_APPLIED=1`.
  - When `--dry-run` is set, prints the recipe path, base image,
    base kind (`devcontainer` or `vm`), mode, ref, short SHA, and
    derived tag.

See also: [Session-Starting-Points.md](../Session-Starting-Points.md)
§"Starting Point Lifecycle" for the Layer-4 model;
[Project-VM-Recipes.md §"In-container bootstrap"](../Project-VM-Recipes.md#in-container-bootstrap)
for the devcontainer carrier.
```

ORCHESTRATOR AUTO-DETECTION:

- **macOS**: Tart (requires `tart` and `sshpass` in `$PATH`) for macOS
  and Linux-ARM guests; Lima (requires `limactl`) for Linux guests.
- **Linux**: QEMU/KVM (requires `qemu-system-*` and `/dev/kvm`).
- **Windows**: Hyper-V (requires Hyper-V feature and PowerShell module).

When `--orchestrator auto` (the default), all backends available on the
current platform are queried. If no orchestrators are available, the
command fails with a descriptive error listing installation options.

---

[← Back to CLI Overview](README.md)
