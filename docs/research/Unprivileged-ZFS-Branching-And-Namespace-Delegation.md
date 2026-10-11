# Unprivileged ZFS branching and Linux namespace delegation

Status: research complete for today's ZFS; one capability we want exists upstream
but is **unreleased**. Recorded 2026-10-11.

Started from a CI question — can an ephemeral runner launch
`ah-fs-snapshots-daemon`? — and turned into something broader: OpenZFS has a
Linux namespace-delegation mechanism (`zoned` / `zfs zone`) that the current
Agent Harbor snapshot design does not know about. This document records where a
solution is needed, what the upstream sources say, what was proved on this host,
and what we decided. A follow-up question — whether btrfs can do the same —
turned out to have a much better answer, recorded in section 3 and D7.

## 1. The contexts needing a solution

They have genuinely different constraints, and a mechanism that solves one can
be useless for another.

### C1 — End-user machines (the general case)

We cannot assume anything about how a user's ZFS datasets are organized, who
owns them, or what is delegated. We may _propose_ one-time migrations (a
dedicated dataset for development work, moving `$HOME` onto its own dataset with
different permissions) but cannot require them. **Any solution that depends on a
particular dataset layout is not a general solution.**

### C2 — Our own development machines

We are willing to perform any one-time privileged migration. The prize is
**local ZFS branch creation without `sudo`**, so a developer can run the
snapshot-dependent suites unattended.

### C3 — CI ephemeral runners

The direction is to migrate onto ephemeral (GARM/Incus) runners and decommission
the long-lived systemd runners. The suite needs working ZFS branching there.

**Decided independently of this research: ephemeral runners should have
passwordless `sudo`.** The need for privilege arises frequently enough that it
should not be re-litigated per feature.

### C4 — The sandbox tree (the hard one)

This is the requirement that constrains everything:

1. A filesystem **branch** is created once.
2. **Many** sandbox invocations mount that same branch — each a new user
   namespace.
3. Each invocation may spawn **many subprocesses**, all confined to the branch.
4. A sandbox may create **further branches** and **further sandboxes** from
   inside itself, to **unlimited depth**.

Any change to the snapshot provider must satisfy all four. A mechanism that
delegates a dataset to exactly one namespace cannot, on its own, serve 2 or 4.

## 2. What the upstream sources say

### `zoned` + `zfs zone` exist and are Linux-only

`zfsprops(7)`: `zoned=off|on` "Controls whether the dataset is managed from a
non-global zone or namespace… **Zoning is a Linux feature** and this property is
not available on other platforms."

`zfs-zone(8)` — "attach and detach ZFS filesystems to user namespaces":

- `zfs zone <nsfile> <filesystem>`, where `nsfile` is e.g. `/proc/1234/ns/user`.
- "To allow management of the dataset from within a user namespace, the `zoned`
  property has to be set and the user namespace needs access to the `/dev/zfs`
  device."
- "You **cannot** attach a zoned dataset's children to another user namespace."
- "The `quota` property **cannot be changed** from within a user namespace."
- "a zoned file system cannot be mounted outside the user namespace, since the
  user namespace administrator might have set the mount point to an unacceptable
  value."

### The delegation step is privileged (confirmed, not assumed)

The feature landed as [PR #12263](https://github.com/openzfs/zfs/pull/12263),
merged 2022-06-10 (commit `4ed5e25`). On being asked about rootless containers,
the author's answer was that their tests "use rootless containers, but **do the
delegation as root**". Parent-dataset visibility from inside a delegated
namespace is **intentional**, matching Zones/Jails behavior.

### The capability we actually want is `zoned_uid` — merged, NOT released

[RFE #13764](https://github.com/openzfs/zfs/issues/13764) asked for
`zone`/`unzone` to be delegatable through `zfs-allow`. It was resolved by
**PR #18167**, which added a **`zoned_uid`** property: it delegates dataset
visibility and administration to **all user namespaces owned by the given UID**,
explicitly to enable rootless-container storage. Its authorization is three
layered: the namespace owner UID must match `zoned_uid` (L0); the pool admin
grants per-operation permissions on the delegation root via `zfs-allow` (L1);
and Linux capabilities inside the namespace pick the operation class — roughly
`CAP_FOWNER` for non-destructive, `CAP_SYS_ADMIN` for destructive (L2).

**`zoned_uid` is the mechanism C4 needs** — delegation to a _UID_ rather than to
one namespace handle is exactly "many sandboxes, unlimited depth".

It merged to master in **April 2026** and **has not shipped in any release**; it
is absent in 2.4.4, the newest tag at time of writing. Sources conflict on this
(one summary claims 2.2.0); our own host measurement below is authoritative and
agrees with "unreleased".

### An unfixed upstream security flaw bears directly on this design

A [disclosed capability-scoping flaw](https://linuxsecurity.com/news/security-vulnerabilities/openzfs-user-namespace-host-pool-flaw)
reports that OpenZFS evaluates `CAP_SYS_ADMIN` via
`ns_capable(cr->user_ns, …)` — i.e. **relative to the caller's user namespace**
— even for operations affecting a host-wide pool. The report states a process in
a nested user namespace can reach "pool creation, destruction, import, export,
try-import, scrub, checkpoint, trim, and multiple vdev operations", and that
"current OpenZFS master also continues to show the relevant namespace-local
policy path". No upstream-confirmed fix and no assigned CVE at time of writing.

**We did not attempt to reproduce this.** Doing so means invoking host pool
operations on a shared machine, and the design decision does not require it.
What matters is the implication: **exposing `/dev/zfs` to a sandbox is a
privilege-escalation surface**, not a neutral convenience. Agent Harbor is not
exposed today, because sandboxes never see `/dev/zfs` — all ZFS work goes
through the daemon.

## 3. What was proved locally

Host: NixOS, `zfs-2.3.6-1` / `zfs-kmod-2.3.6-1`, pool `zfs_root`, Incus 6.0.6.

### Host capability baseline

| fact                      | result                                                                                                            |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `zfs` + `spl` modules     | loaded (18 refs)                                                                                                  |
| `btrfs` module            | loaded                                                                                                            |
| `/dev/zfs`                | `crw-rw-rw-` (world rw)                                                                                           |
| `zfs` / `zpool` userland  | present, from the NixOS **system** profile — **not** the Nix devshell                                             |
| `zfs zone` / `zfs unzone` | present                                                                                                           |
| `zoned_uid`               | **absent** — `bad property list: invalid property 'zoned_uid'`, not in `zfsprops(7)`, not in the binary's strings |

### `zfs allow` on the host: dataset ops yes, mount no

One-time privileged `zfs allow -u <user>
create,destroy,snapshot,clone,promote,mount,rollback,receive,rename,hold,release,canmount,mountpoint
zfs_root/AH_test_zfs`, then as the unprivileged user:

| operation        | result                                                                             |
| ---------------- | ---------------------------------------------------------------------------------- |
| `zfs create`     | OK — but ZFS prints "successfully created, but it **may only be mounted by root**" |
| `zfs snapshot`   | OK                                                                                 |
| `zfs clone`      | OK                                                                                 |
| `zfs destroy -r` | OK                                                                                 |
| `zfs mount`      | **FAILS** — "failed to create mountpoint: Permission denied"                       |
| write into it    | fails (never mounted)                                                              |

So on Linux, in the global zone, `zfs allow` does **not** grant mounting. ZFS
says so itself at create time. This is the single fact that decides C2.

### Namespace delegation in an unprivileged container: full workflow works

Scratch Incus container from the real runner image, **unprivileged**
(`/proc/self/uid_map` = `0 1000000 1000000000`), `security.nesting=true`,
`zfs.delegate=true` on its **instance root volume** → host sees `zoned on`.

| operation inside the unprivileged container | result                                                                   |
| ------------------------------------------- | ------------------------------------------------------------------------ |
| `zfs create`                                | OK                                                                       |
| `zfs snapshot`                              | OK                                                                       |
| `zfs clone`                                 | OK                                                                       |
| `zfs destroy -r`                            | OK                                                                       |
| `zfs set mountpoint=…`                      | **FAILS** — "'mountpoint' cannot be set on dataset in a non-global zone" |
| `mount -t zfs <ds> <dir>` (legacy)          | **OK** — `mounted=yes`, wrote a file                                     |
| clone of a mounted dataset, legacy-mounted  | OK — shows the parent's contents                                         |

Two implementation notes worth keeping:

- Incus's `zfs.delegate` is an **instance root-volume** key. Setting it on a
  _custom_ volume is accepted silently and leaves `zoned=off` — it does nothing.
  The server advertises the `zfs_delegate` API extension.
- Mounting must use **legacy** mountpoints inside a zone. This is the opposite of
  what the daemon does today (`operations.rs:525` runs `zfs set <mountpoint>
<dataset>`, and `handle_zfs_set_mountpoint` is a first-class operation), so the
  daemon needs a legacy-mount path for zoned datasets.

### Zoning is NOT inherited by nested namespaces — the C4 blocker

From inside the zoned container, `unshare -Ur` (what `sandbox-core` does:
`CLONE_NEWUSER | CLONE_NEWNS`, `namespaces/mod.rs:110`) and retry:

```
cannot create '<delegated>/nest/inner': no such pool 'zfs_root'
```

The dataset is **invisible** in the child namespace. A dataset is bound to the
one namespace it was attached to. Since every sandbox invocation creates a fresh
user namespace, **each would need its own privileged `zfs zone` call**.

(First attempt at this test had a shell-quoting bug that produced a misleading
`leading slash in name`; the result above is the corrected run.)

### One dataset CAN be zoned to many namespaces at once — and all of them can manage it

This was listed as an open question; it is now answered, and it matters because
C4 requirement 2 depends on it.

Two live user namespaces (`unshare -Ur`), one `zoned=on` dataset, zoned to
**both**; each namespace then attempted a real management operation rather than a
`zfs list` (listing works from any namespace and proves nothing):

```
### zone to ns1: exit=0
### zone SAME dataset to ns2: exit=0
ns1-create: OK          # zfs create <ds>/from_ns1
ns2-create: OK          # zfs create <ds>/from_ns2
```

So **delegation is not exclusive**. A single branch can be delegated to every
sandbox invocation that needs it — C4 requirement 2 is satisfiable.

Both also reported `cannot mount …: Insufficient privileges`: the _create_
succeeded and the _auto-mount_ failed, because the parent dataset has an ordinary
mountpoint and the namespace cannot mount into the host's tree. With a `legacy`
parent — as in the container test above — mounting works. This is the same
legacy-mountpoint requirement from two directions.

### The man page's child rule does not refuse in 2.3.6

`zfs-zone(8)` says "You cannot attach a zoned dataset's children to another user
namespace." Measured with **both namespaces provably alive**, it is accepted:

```
zone parent -> ns1:  exit=0
zone child  -> ns2:  exit=0   (stderr: <none>)   # a DIFFERENT namespace
zone child  -> ns1:  exit=0                      # control, same namespace
```

An earlier run returned `exit=1` for the child case, but that was an artifact —
the namespace's holder process had already exited, so the nsfile was stale.
Whether the child delegation is _effective_ in ns2 was not tested; only that the
command does not refuse. Do not rely on this rule as a safety boundary.

### The host retains full visibility of zoned datasets

From the global zone, the container's delegated children are listable with
`zoned`/`mounted`, and `creation`/`used` are readable. **The reconciler and
quarantine logic keep working** — which was the main worry, since a zoned dataset
cannot be _mounted_ outside its namespace.

### Where the daemon actually sits

`ZfsProvider` is "a stateless `Clone` handle to the daemon socket"
(`ah-fs-snapshots/src/zfs.rs`) — every operation is an IPC round trip to the
privileged daemon. The daemon issues **no `zpool` commands at all**: it is
dataset-level only, which is precisely the scope delegation can cover.

### btrfs, by contrast, already does unprivileged branching

Asked as a follow-up — "can we do the same for btrfs?" — and the answer is
better than for ZFS. Measured on this host (`btrfs-progs v6.19.1`, kernel
6.12.85) against the project's own test filesystem
(`~/.cache/agent-harbor/btrfs_mount`, a loopback image mounted
`user_subvol_rm_allowed`, with `test_subvol` owned by the developer), running as
an ordinary user with **no `sudo` anywhere**:

| operation                               | result                        |
| --------------------------------------- | ----------------------------- |
| `subvolume create`                      | OK                            |
| `subvolume snapshot` (writable)         | OK, CoW-independent of origin |
| `subvolume snapshot -r` (read-only)     | OK                            |
| subvolume created **inside** a snapshot | OK                            |
| snapshot **of** a snapshot (tree depth) | OK                            |
| `subvolume delete`                      | OK (`user_subvol_rm_allowed`) |
| `property set -ts … ro false`           | OK                            |
| **mount step to make a branch visible** | **none needed**               |
| `subvolume list` / `subvolume show`     | **EPERM**                     |

Two things make this qualitatively different from ZFS:

1. **No mount operation exists to be denied.** A new subvolume appears as a
   directory inside the parent mount. This is precisely the wall ZFS hits (D4),
   and btrfs does not have it.
2. **Depth works without any delegation step.** Nesting needed no setup, so the
   C4 requirement — many sandboxes, further branches from inside them, unlimited
   depth — is satisfied natively, with none of `zfs zone`'s one-namespace limit.

The only refusal is the `TREE_SEARCH` ioctl behind `subvolume list`/`show`,
which wants `CAP_SYS_ADMIN`. Both have unprivileged substitutes: plain
directory reads enumerate branches, and a subvolume root is identifiable because
its **inode number is 256** (confirmed: both `test_subvol` and a fresh child
report `inode=256`).

Two sharp edges for teardown, both reachable unprivileged once known:

- Deleting a **read-only** snapshot fails with `Read-only file system`. Clearing
  `ro` first (unprivileged, verified) then deleting works.
- Deleting a subvolume that **contains** a subvolume fails with
  `Directory not empty`. Deletion must run bottom-up.

## 4. Decisions

### D1 — Keep the privileged daemon. Do not pursue delegation-per-sandbox yet

The reasoning changed during the research and is worth stating precisely, because
the obvious objection turns out not to be the real one.

Delegation **can** serve the multiplicity requirement: one dataset zones to many
namespaces and all of them can manage it. What it cannot do is propagate — zoning
is **not inherited** by nested namespaces, so every sandbox needs its own
privileged `zfs zone`. That alone is not fatal: the daemon already exists, and
one `zfs zone` per sandbox is a far smaller privileged surface than proxying ten
operations.

The blocker is the **`/dev/zfs` requirement**. `zfs-zone(8)` is explicit that the
namespace "needs access to the `/dev/zfs` device" for management to work. So
adopting delegation means handing `/dev/zfs` to every sandbox — and sandboxes run
untrusted agent code. Combined with the disclosed, unfixed capability-scoping
flaw (§2), that is an unacceptable trade today: a namespace holding `/dev/zfs` is
reported to reach host pool create/destroy/import/export. We would be trading a
contained privileged daemon for an escalation surface in the least trusted part
of the system.

Deferred, not rejected: **when `zoned_uid` ships**, re-evaluate. Delegation to a
UID covers all namespaces that UID owns, which is the shape C4 needs. At that
point the daemon's role could shrink from a ten-operation API to a single
auditable `zfs set zoned_uid` at provisioning time.

### D2 — Do not expose `/dev/zfs` to sandboxes

The unfixed capability-scoping flaw means a sandbox with `/dev/zfs` is a
potential path to host pool operations. Today's design — sandboxes never touch
`/dev/zfs`, the daemon does the work — is the safer one and should be stated as
a deliberate choice rather than an accident.

### D3 — the two modes already exist; the gap is sudo-free operation inside them

**Correction to this document's first draft.** `create-test-filesystems.sh`
already has exactly the two shapes proposed:

- **file-backed pool mode** (default): `truncate` + `zpool create` on a file.
- **native dataset mode** (`AH_ZFS_NATIVE_PARENT`): creates a child dataset under
  an existing host pool, no `zpool create` at all.

It also already delegates, via `scripts/lib/zfs-test-delegation.sh`
(`ah_ensure_zfs_test_dataset_access` runs `zfs allow -u <user>
clone,create,destroy,mount,mountpoint,snapshot,userprop`) and chowns the test
mountpoint to the user. The "delegated mode" this research proposed is therefore
not new work.

What is missing is narrower: **native mode shells out to `sudo`
unconditionally** (`sudo zfs create`, `sudo zfs set quota`) even when the parent
dataset is already delegated to the caller and those commands would succeed
without it. In a container holding a delegated dataset `sudo` may not exist at
all, and `quota` cannot be set from inside a namespace (`zfs-zone(8)`). The
change is to make native mode use `sudo` only when it needs to, and to let the
provisioner own the quota.

Note the delegation set already includes `mount`, which ZFS on Linux will not
honour for a non-root user (D4). That is not a bug — the daemon does the
mounting — but the presence of `mount` in the delegation must not be read as
evidence that unprivileged mounting works.

A trap worth recording, because it was hit while implementing this: a delegated
`zfs create` **creates the dataset and still exits non-zero**, printing
`filesystem successfully created, but it may only be mounted by root`. Any
"try unprivileged, else escalate" wrapper that keys only on the exit status will
therefore escalate after having already succeeded, and the escalated retry fails
with `dataset already exists`. The wrapper must treat that specific message as
success. This is exactly the sudo-free local path, failing in a way that looks
like a permissions error but is not one.

### D4 — C2 (sudo-free local testing) is achievable only in part

`zfs allow` gets a developer create/snapshot/clone/destroy without `sudo`. It
does **not** get them `mount`. This was tested twice, to rule out the obvious
confound. With the mountpoint's parent **root-owned**, the failure reads as a
mere directory problem: `failed to create mountpoint: Permission denied`.
Repeated against the real test dataset — whose mountpoint **is owned by the
user** and which carries the project's full delegation set — it still fails:
`filesystem successfully created, but it may only be mounted by root`,
`mounted=no`, and the clone likewise. Directory ownership is not the obstacle;
unprivileged mounting is unavailable on OpenZFS-on-Linux outside a zone.

Suites that only exercise dataset metadata can run sudo-free; anything that
mounts a branch still needs the one-time privileged setup or a zone. Worth doing for what it covers — the delegation is a one-time
`zfs allow` — provided we do not advertise it as "no sudo needed" generally.

### D5 — Ephemeral CI runners get passwordless sudo regardless

Independent of the above. Also required for C3: the runner image is **missing the
`zfs`/`zpool` userland** entirely, and the Nix devshell does not supply it (it
resolves to the NixOS system profile). That, not "kernel modules may not be
loaded", is the real reason the daemon has never run in CI — see D6.

### D6 — Correct the stale reason recorded in CI

`.github/workflows/ci.yml` disables the test-filesystem and daemon steps with
"CI runners may not have ZFS/Btrfs kernel modules loaded". Measured: both modules
are loaded on bare metal **and** visible inside the ephemeral containers, and
`/dev/zfs` is present in both. The comment is wrong and has been replaced with
the actual blockers (missing userland; privilege needed for the non-delegable
`zpool create`; per-namespace delegation), plus a short pre-flight checklist to
run **on a runner** rather than on a dev host, since the measurements above come
from this workstation and the ephemeral containers, not from the self-hosted
runners that currently execute the Linux matrix.

### D7 — btrfs can lose the daemon from its branch path; ZFS cannot

`BtrfsProvider` routes `create`/`snapshot`/`delete` through
`ah-fs-snapshots-daemon` today, exactly like `ZfsProvider`. For ZFS that is
load-bearing (mounting is unavailable unprivileged). **For btrfs the measurements
above show it is not** — every branch operation we rely on succeeds as an
ordinary user, and no mount step is involved.

The provider already has the right shape to exploit this: `snapshot_usage` uses
a `try_direct_qgroup_show` → daemon-fallback pattern
(`crates/ah-fs-snapshots/src/btrfs.rs:253`), with the fallback justified in a
comment because qgroup ioctls need root. Extending that same
try-direct-then-escalate pattern to `create`/`snapshot`/`delete` would let btrfs
branching run with no daemon at all where the filesystem permits it, while
keeping the daemon for the cases that need it (a root-owned parent, no
`user_subvol_rm_allowed`).

Not done in this change — it touches the provider's hot path and deserves its
own tests, including the two teardown edges above. Recorded here as the
measured, actionable conclusion. Note that the **capability-detection** path is
already correct: `get_subvolume_for_path` is allowed to fail and degrades the
score from 80 to 75 with an explicit note
(`crates/ah-fs-snapshots/src/btrfs.rs:425`), so the EPERM on `subvolume show`
costs only that note and blocks nothing.

Requirement C1 is unaffected: this depends on mount options and ownership we
cannot assume on an end user's machine, so the daemon stays the general answer.

## 5. Open questions

- _(answered in §3: yes, one dataset zones to many namespaces and each can
  manage it. C4 requirement 2 is satisfiable; the obstacle is `/dev/zfs`.)_
- **Is a child delegated to a second namespace actually effective there?** The
  command is accepted in 2.3.6 contrary to the man page; the effect was not
  tested.
- **btrfs**: does an equivalent delegation exist? Subvolume/snapshot creation is
  normally privileged; `user_subvol_rm_allowed` only affects deletion. Not yet
  investigated.
- **`zoned_uid` release timing**, and whether its L2 capability tier interacts
  badly with the disclosed scoping flaw.

## Sources

- [zfsprops.7 — OpenZFS](https://openzfs.github.io/openzfs-docs/man/master/7/zfsprops.7.html)
- [zfs-zone.8 — OpenZFS](https://github.com/openzfs/zfs/blob/master/man/man8/zfs-zone.8)
- [PR #12263 — Add Linux namespace delegation support](https://github.com/openzfs/zfs/pull/12263)
- [Issue #13764 — zone & unzone delegatable through zfs-allow](https://github.com/openzfs/zfs/issues/13764)
- [zfs-allow.8 — OpenZFS](https://openzfs.github.io/openzfs-docs/man/master/8/zfs-allow.8.html)
- [OpenZFS capability-scoping flaw disclosure](https://linuxsecurity.com/news/security-vulnerabilities/openzfs-user-namespace-host-pool-flaw)
- [LXD issue #11796 — Support ZFS delegation to container](https://github.com/canonical/lxd/issues/11796)
- Local man pages on this host: `zfsprops(7)`, `zfs-zone(8)`, `zfs-2.3.6-1`
