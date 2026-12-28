<!-- cspell:words oomd KRL KRLs SSHSIG hostkey hostbound asid setaudit userauth pidfd PIDFD Yama ptrace XNU sshd unanchored pushurl signingkey tarball codeload -->

# Key Broker

> **Status:** ☐ Planned. The requirements restate the plan the developer
> approved on 2026-12-25, with their direction of that evening: sessions are
> restricted within the
> [Negotiated Access Standard](../Negotiated-Access-Standard.md) (NAS), the
> person's GitHub login stays as it is, and there is no GitHub App. KBR-REQ13
> and the amendments under [Changes to other specs](#changes-to-other-specs)
> are proposed and not approved yet. The design is a draft under review.
> Work is tracked in
> [Key-Broker.milestones.org](../../milestones/Sandboxing/Key-Broker.milestones.org).

## Overview

An agent needs keys for three ordinary things: opening an SSH connection to
another development computer, signing a commit, and exchanging code with GitHub. The
**key broker** lets it do all three without ever holding a key. It is a small
service that runs on the agent's computer under its own account. It holds the
keys, checks whether the asking session may do what it asks, does it, and logs
it. The agent runs the same `ssh`, `git commit` and `git push` as before.

It is an instance of [NAS](../Negotiated-Access-Standard.md), not a framework of
its own: what a session may use is a list of scope entries, granted at launch and
widened by an access request that a person or a manager decides. It applies the "use, not extract" principle of
[Restricted Sessions & Credential Isolation](../Restricted-Sessions-and-Credential-Isolation.md)
to SSH and Git keys. It is built on the separate-account custodian of
[Sensitive Store Key Custody](../Sensitive-Store-Key-Custody.md#tier-1-no-kernel-code).

## Terminology

| Term                | Meaning                                                                                                               |
| ------------------- | --------------------------------------------------------------------------------------------------------------------- |
| **Broker**          | The per-computer service that holds keys and uses them for sessions.                                                  |
| **Authority**       | The service that holds the certificate authority key and the assignments, and issues certificates.                    |
| **GitHub broker**   | The session's broker for GitHub: it runs beside the session, outside its sandbox, and uses the person's GitHub login. |
| **Target**          | A computer that accepts logins made with the authority's certificates. A target needs no broker.                      |
| **Session anchor**  | The operating-system object that marks every process of one session, and that the session's own user cannot forge.    |
| **Assignment**      | The authority's record of what one session may use: target computers, repositories and branches, and signing.         |
| **Manager**         | A session whose assignment covers every target and who may assign targets to other sessions.                          |
| **Working session** | Any other session. It can use only what a manager assigned to it.                                                     |

## Authoritative Requirements

### KBR-REQ1: Agents use keys and never hold them

An agent can use a key for what its session was given, and cannot read or copy
it. _Why:_ a copied key works anywhere, for as long as it is valid. _Observed:_
a process of the agents' account cannot read a broker key from its files, its
memory or any answer the broker gives.

### KBR-REQ2: The broker decides per session, and logs

Each request is allowed or refused by what the asking session was given, and
is logged either way. _Why:_ a misled agent must reach only what its own
session was given. _Observed:_ of two sessions of one user on one computer,
each reaches its own target and is refused the other's, and the log names the
session each time.

### KBR-REQ3: The agent's commands do not change

`ssh`, `git commit` and `git push` work as they did with a key in place.
_Why:_ agents and their tools already use these commands. _Observed:_ stock
OpenSSH and Git complete all three with no broker-specific argument.

### KBR-REQ4: A separate key for each purpose

Fleet logins, commits, secrets, production and the person's own logins each
have their own keys, and no key serves two purposes. The broker holds only the
keys for fleet logins, commits and GitHub requests. Production asks for the person's password,
and no agent gets it. The person's own logins are never forwarded. _Why:_ one
lost key must not open everything. _Observed:_ the broker refuses a fleet key
for a commit signature and a commit key for a login.

### KBR-REQ5: Fleet access is assigned and short-lived

A manager reaches every target, and a working session reaches the targets
assigned to it. Access expires within a day, is renewed while the session runs,
and opens nothing outside the fleet. _Why:_ access that outlives its use is
access nobody watches. _Observed:_ a target refuses a login by a session it is
not assigned to, and refuses any certificate older than 24 hours.

### KBR-REQ6: The broker makes the GitHub requests

A working session pushes its reviewed work to the integration branch, and
downloads private repositories, through the broker. The broker holds the GitHub
credential and makes the request itself: it is the login the person already has on that
computer, unchanged. A session never receives it, and cannot push to `dev` or
`main`. _Why:_ landing through a few sessions slows
every other one, and a token that is handed out can be used elsewhere.
_Observed:_ a push to `agents` succeeds and no process of the session ever held
a token; a push to `dev` or `main` is refused by the broker, and by GitHub's
branch rules when the broker's check is disabled.

### KBR-REQ7: Landing queues sign with their own keys

A landing queue signs with a key of its own, not the person's. _Why:_ the
person's signature should mean the person. _Observed:_ a queue's landing
verifies against the queue's key.

### KBR-REQ8: A restart at night stops nothing; a protected key is unlocked once

Fleet and commit keys and the GitHub login need no password after a restart. A
key the person protects with a password is stored encrypted and unlocked once
after a restart of the computer that holds it, as the sudo broker does it, and only a person types
the password. _Why:_ unattended work must survive a restart. _Observed:_ after a
restart of an agent's computer with nobody present, SSH and push work; after a
restart of the computer that holds a protected key, that key is refused until a
person unlocks it.

### KBR-REQ9: One computer can be blocked

Blocking a computer ends its access, and the others keep working. _Why:_ one
break-in must not stop the fleet or spread through it. _Observed:_ after a
block, targets refuse logins from that computer, while another computer's session is not interrupted.

### KBR-REQ10: Computers that run CI jobs hold no key

A computer that runs CI jobs accepts fleet logins and has no broker and no key.
_Why:_ a CI job must not be able to move on to another computer. _Observed:_
enabling the broker on a computer marked as running CI jobs fails before
anything is installed.

### KBR-REQ11: Changing over does not stop work

New keys are added beside the old ones, one computer at a time, and a computer
on which something fails goes back to its old key. An old key is removed and
revoked after seven days without use. A key known to be exposed is revoked as
soon as its replacement works. _Why:_ development continues throughout, and an
attacker can keep an exposed key "in use" for ever. _Observed:_ switching a
computer back restores the old path without a rebuild.

### KBR-REQ12: Linux, macOS and Windows

The broker works on all three. _Why:_ sessions run on all three. _Observed:_
the tests of REQ1 to REQ3 pass on each.

### KBR-REQ13: The broker opens and merges pull requests (proposed)

A session with that assignment opens a pull request from an allowed branch into
an allowed target, edits its text and reads its checks. Merging is a separate
scope, held for the person to approve, or for a manager to whom the person gave that right. The broker never merges past a
branch rule. _Why:_ promotion work needs these two actions and nothing else
that a token would allow. _Observed:_ the caller gets a number and a state,
never a token; a request outside the repository list, the branch pattern or the
target is refused; a grant to open pull requests does not allow a merge.

## What it does not protect

- **Source code checked out on a computer** can be read by whoever breaks into
  that computer.
- **Root.** While the agents' account can become root without a password, a
  program outside a sandbox can read the broker's keys. `ah health` then
  reports the broker as **not relied upon**.
- **Driving another session.** Processes of one user can type into each
  other's terminals and edit each other's files. An unsandboxed agent can
  therefore make another session on the same computer act for it. It still
  gets no key, and nothing beyond what sessions on that computer were given.
  A sandboxed session reaches no other session's terminal or files. It may prompt its own manager and the person's own surface, and nobody else. Such a prompt is rate-limited and marked as untrusted, with its sender.

## Design

### One vocabulary: scope entries, grants and requests

_Serves: KBR-REQ2, KBR-REQ5, KBR-REQ6, KBR-REQ13._

A session holds a NAS [session grant](../Negotiated-Access-Standard.md#session-grants-and-access-requests-negotiated-like-sudo).
Each entry names a service, actions, resources and a mode:

| Service  | Actions                                                                                                                               | Resources                                                                                                   | Risk tag                                           |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- | -------------------------------------------------- |
| `ssh`    | `login`, `port-forward`                                                                                                               | `host:<name>`                                                                                               | `write`                                            |
| `commit` | `sign`                                                                                                                                | `key:<name>`                                                                                                | `write`                                            |
| `github` | `contents.read`, `contents.push`, `contents.push-workflows`, `schema.read`, `pulls.read`, `pulls.create`, `pulls.edit`, `pulls.merge` | `repo:<owner>/<name>`, `branch:<repo>#<name>`, `head:<repo>#<name>`, `base:<repo>#<name>`, `schema:graphql` | `read`; `write`; `publish` for a public repository |

```json
[
  { "service": "ssh", "actions": ["login"], "resources": ["host:build-02"] },
  {
    "service": "github",
    "actions": ["contents.push"],
    "resources": ["repo:example/widgets", "branch:example/widgets#agents"]
  },
  {
    "service": "github",
    "actions": ["pulls.create"],
    "resources": [
      "repo:example/widgets",
      "head:example/widgets#feature/*",
      "base:example/widgets#agents"
    ]
  }
]
```

- **How entries are compared.** A request names every resource it touches: a push
  the repository and the branch, a new pull request the repository and both
  branches. An `allow` entry covers a request only when it names all of them. A
  `hold` entry holds a request when it names one of them and does not exclude
  another of the same type; it holds whatever its own limits say. A child's grant
  never allows what its parent's grant holds.
- **At launch** the grant comes from the execution profile and the launch line
  (`--allow-access`).
- **While running** a session asks with `ah agent request-access`. The answers,
  the approval bus and the audit log are the [Sudo Broker](Sudo-Broker.md)'s. A
  manager may decide for `ssh`, `commit` and `github` entries inside its own grant,
  except `contents.push-workflows` and `pulls.merge`. Adding either of those to a
  grant, and everything else, needs the person. An entry that covers them by a
  pattern, such as `contents.*`, counts as naming them.
- **Nothing beyond the ceiling.** A grant is always a subset of what the login
  or the authority can do, of the organization's ceiling and of the deny list.
  `contents.push` to `dev` and `main`, in any letter case, is on the deny list.
  The broker checks it before it asks GitHub anything.
- **Who decides an access request.** What the person sees is written by the broker
  from the checked request; the session's reason stands apart, marked as the
  session's own words. A decision counts once, for exactly what was shown, and never
  when it comes from the session that asked. Any program of the agents' account can imitate a dialog of that account, so the
  broker counts a decision only from one of these:
  - **a manager,** known by its session anchor through its own broker;
  - **the person on the authority's computer,** where no agent runs
    (`ah keys authority approve <request>`), or on another surface that proves the
    person from outside the agents' account;
  - **for `github` entries a manager could also decide, the dialog on the same
    computer.** Whoever can imitate it runs outside a sandbox under the account
    that holds the login, so it could use the login directly. A restricted session
    can reach neither the terminal the dialog runs in nor the socket of a terminal
    multiplexer that holds it.

  A decision from anywhere else counts as none, and the request is not granted.

- **Unattended work needs `allow` entries.** By default NAS asks for every call
  tagged `publish`, and a settled write waits a cancel window. A working
  session's profile therefore sets push, pull request and signing to
  `unattended` with a window of zero. Otherwise each push would wait.

**Where SSH and signing differ from NAS.** The words, the grant, the request and
the log are the same. Three things are not:

1. **The credential.** There is no broker token. The authority is a service at
   NAS level N3: it issues a narrowed, short-lived certificate (Path V). The
   private key stays in the broker, so even the certificate is of no use to the
   session alone.
2. **No held request.** Each SSH login signs fresh data, so it cannot be held,
   approved and sent again. A login outside the grant is refused with the
   `request-access` command to run, and the session repeats `ssh` afterwards.
3. **The target checks too.** Its `sshd` enforces the certificate's principals.

### Where things run

_Serves: KBR-REQ1, KBR-REQ10._

```
 agent's computer                       authority                 target
┌───────────────────────────────┐     ┌────────────────────┐    ┌─────────────┐
│ session anchor                │     │ assignments        │    │ sshd trusts │
│  ssh ── git ── git push       │     │ CA key             │    │ the CA, for │
│   │ agent protocol / helper   │     │                    │    │ principals  │
│   ▼                           │     │ issue log          │    │ naming this │
│ broker (own account) ─────────┼────▶│                    │    │ computer    │
│  session keys, commit key,log │     └────────────────────┘    └─────────────┘
└───────────┬───────────────────┘                                      ▲
            └── the agent's own ssh connects directly ─────────────────┘
```

- **The broker has its own system account.** Its state directory is readable
  by that account alone, and it is not dumpable. The agents' account cannot
  read its files, trace it or read its memory.
- **A service of its own, beside key custody.** The broker is not part of the
  [key-custody service](../Sensitive-Store-Key-Custody.md#tier-1-no-kernel-code).
  Each holds keys the other must not reach, so one break-in reaches only one.
  The broker's clients are the stock `ssh` and `git`, which the custody
  service's rule of pinned Agent Harbor executables would refuse. The two share
  the code that reads each message's sender.
- **Traffic does not pass through the broker** for SSH. It only signs the
  login, so a broker restart does not drop open connections.
- **The authority runs on a computer of its own kind:** no CI jobs, no agent
  sessions, and no service that other computers connect to, apart from the
  authority itself and the server that publishes its lists. The CA key never leaves it.
- **The CA key belongs on a hardware token** where one is available. The key then
  cannot be copied even by root on that computer. Whoever takes the computer over
  can still have certificates issued while they hold it, so the issue log and the
  one-day lifetime stay necessary. Without a token the key is a file that only
  the authority's account can read.
- **Which computers have a broker is configuration:** `key-broker.role` is
  `none` (the default), `broker`, `target` or `authority`. Roles combine, except `authority`,
  which stands alone on a computer of its own. `ah keys on` and
  `ah keys off`, run as root on a computer with a broker, switch the stock
  tools' configuration to the broker and back at once, without a rebuild. The
  configuration sets only the state of the first start. When it asks for the broker
  to be on, every installation tries until `ah keys on` has succeeded once; from
  then on, and after `--remove`, only the person changes the switch. A refused
  switch does not undo the installation: the command says that everything is
  installed and why the switch stayed as it was, and ends with a status of its own.
  A later rebuild keeps the switch, and `ah health` says when the two differ.
  The installer and the NixOS module refuse `broker` and `authority` where the
  configuration says the computer runs CI jobs.

The role `authority` sets up its computer, apart from two things the person
provides: the CA key and the managers. It makes the accounts of the signer and
the authority, their state folders, the configuration file, the brokers' logins
(each opens only the forced command that names its computer), the publication of
the lists, and the commands. Until the CA key and at least one manager are there,
the signer or the authority does not start and says which is missing and how to
provide it. The signer also stops when a key file belongs to another account, can
be read by others or is damaged. It is not restarted automatically: the person
corrects the file and starts the service again. `ah health` on that computer
shows the same.

**Any Linux with systemd can take a role.** `ah keys install`, run as root, applies
the roles in the configuration and leaves the same files, accounts and services
as the NixOS module, with the broker switched off.

- It checks everything before it writes anything. `--dry-run` shows what would
  change, a second run changes nothing, and `--remove` takes the role back. A step
  stopped at any point leaves logins working: each file is recorded before it is
  written, `sshd` loads a file only after its own check of it, and a second run or
  `--remove` goes on where the first one stopped. `--remove` switches the broker off
  before it stops anything, and a new installation after it starts switched off. A role the
  configuration no longer names is taken back. An upgrade restarts the services whose
  program changed, and no session ends by it. The list
  of revoked certificates stays, because `sshd` refuses every key without it.
- Services run only programs that the agents' account cannot replace. The command
  installs root-owned copies, and refuses a path in which that account can write to
  any folder.
- A program from a Nix store is accepted when root owns the store and that account
  cannot write to the program. Its interpreter and libraries stay in the store, so
  the command keeps the whole closure with a garbage-collection root of its own.
  It refuses if the agents' `ah` and the broker's are different builds.
- It does not edit the distribution's own files. Where the SSH client or `sshd` does
  not read the folder for additions, it refuses and shows the line to add. `sshd` is
  reloaded only after `sshd -t` accepts the result.

### Which session is asking

_Serves: KBR-REQ2._

**Every session that uses a key has a session anchor,** with or without a
sandbox. The GitHub broker asks for both: the session's own socket, which the
launcher binds into the sandbox, and a caller in the session's anchor. It refuses
a connection when either is missing or names another session. The socket alone
would not do: its permissions tell users apart, not two sessions of one user, and
a process outside the sandbox can reach it through `/proc`. Where a platform has
no anchor yet, a session is **not restricted** and gets no GitHub grant.

Processes of one user are not isolated from each other, so nothing a process
says about itself counts: not an environment variable, a path, a socket name or
a token. The broker asks the kernel which process sent each message, and which
**session anchor** that process belongs to.

| Platform | Anchor                                                                                                                                       | Why the user cannot forge it                                                                                                                                                                                                                                                                                                                     | How the broker reads it                                                                                                               |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------- |
| Linux    | A slice per session in the user's own slice, beside the user's service manager, owned by root and not delegated                              | Moving a process into a cgroup needs write access to it and to the [common ancestor of both cgroups](https://docs.kernel.org/admin-guide/cgroup-v2.html#delegation-containment), which are root's. The system manager attaches processes for a user only to units delegated to that user, and the user's service manager only below its own unit | `SCM_PIDFD` and `SCM_CREDENTIALS` on each message, then the process's cgroup and the helper's record of it                            |
| macOS    | An audit session per agent session                                                                                                           | [`setaudit_addr`](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/security/audit/audit_syscalls.c) requires root                                                                                                                                                                                                                    | The peer's audit token                                                                                                                |
| Windows  | A local standard account per session, from a pool the installer makes, with a job object without breakaway that only the anchor helper holds | Another session runs as a different account and cannot open this session's processes. A process cannot leave its job, and joining one needs a handle to it                                                                                                                                                                                       | The token of the pipe's client, captured when it connects, is the session's account, and the client's process is in the session's job |

- **Entering.** The launcher (`ah agent start`) asks the broker to be
  anchored before it starts the agent, so every later process inherits the
  anchor. The request names no process: the broker hands the sender's pidfd
  to a small root helper, which alone creates anchors. The helper accepts
  requests from the broker's account only, for a process of the served
  user, and has the system manager adopt that process by its pidfd. A launch on a computer without the broker goes on unanchored. The entry is a socket of the broker in a folder of its own, which no sandbox binds. It takes one line per connection, with the session's label, and answers with the anchor's id or the reason for a refusal.
- **A session started from a session** gets an anchor of its own. The helper moves
  the launcher out of the old anchor and records that one as the parent, read from
  the kernel. The new session inherits no name and no grant, and it keeps every
  limit that held for its parent. Such a start is accepted only
  from the anchor scope or the session's own subtree. From the subtree of a sandbox,
  a worker or a lease it is refused, or a process there could leave it that way. A re-run of the
  launcher for the same session keeps its anchor. The parent process can trace the
  session it started, so whoever grants something to the new session trusts its
  parent with it too. The request therefore shows the parent.
- **Where the anchor is (Linux).**
  `user-<uid>.slice/user-<uid>-ahs.slice/user-<uid>-ahs-<id>.slice/ah-anchor-<id>.scope`,
  where `<id>` is random and never reused. It is not inside `user@<uid>.service`:
  the system manager lets a user attach its own processes to any path below
  a unit delegated to that user (`AttachProcessesToUnit`), so an anchor there
  could be entered by any process of the user. The broker counts a cgroup as
  an anchor only if the helper recorded it and the slice's cgroup id is the
  recorded one.
- **A session keeps its limits.** The anchor takes over what applied to the
  launcher, read from the kernel along its cgroup path below the user's slice: the
  lowest `memory.high`, `memory.max` and `memory.swap.max`. From the launcher's own
  scope it also takes the CPU and IO weight and the rule for a process killed for
  lack of memory: only that process ends, unless the scope ended as a whole before.
  Such a limit covers the session's builds too, because its leases are inside.
- **All sessions of a user share one slice,** `user-<uid>-ahs.slice`. It carries what
  holds for them together: the CPU and IO weight against the user's other work and
  the memory-pressure policy of systemd-oomd. These come from the configuration
  alone, since a value copied to every session would count once per session. When a
  slice above a launcher has a weight or such a policy and the shared slice has
  none, `ah health` names it.
- **A memory limit of a slice above the launcher** holds for the sessions together
  only when the shared slice carries it, since each anchor gets a copy of its own. An
  anchor does not copy the shared slice's own limits.
  The configuration may give the shared slice `MemoryHigh` and `MemoryMax`, and
  `ah health` names such a limit that it lacks.
- **How a session came by its name.** The anchor records, when it is made,
  the launcher's label for the session and how the session came by it:
  `unverified`, `restored`, `started-by-manager` (with the manager's anchor)
  or `approved-by-person`. The broker passes both on with each request. A
  label the launcher chose itself is always `unverified`. Only the broker asks the helper for another
  origin, with a request of its own for each. For a restore, the helper itself
  checks, on the process it adopts, that it runs in the restore unit as the
  served user and runs the unit's own installed program. The helper knows that
  program from its configuration, which only root can change, and compares the
  file itself, not its name. An interpreter that root owns is not enough. For a manager's start, it
  records the anchor the process comes from as the manager. A request for an
  anchor that carries an origin is refused.
  The helper makes the restore check twice: before it moves the process and
  again after. If the second check fails, the restore is refused and the new
  anchor is stopped, which ends the process. The helper starts only if its
  configured program is named by a path without a symbolic link, and that file
  and every folder above it can be changed by root alone. The NixOS module
  refuses, when the system is built, a program that is a script or is reached
  through a symbolic link, and names the file.
- **No anchor without a record.** The helper records an anchor before it creates
  it, marked as being made, and such a record names no session. If the helper
  ends before the anchor is in place, it settles the record when it starts
  again. An anchor its process never reached goes, together with its record. One
  the process reached is kept as `unverified`, because the broker was never told
  that the request succeeded. A request that fails after the move keeps no origin
  the broker vouched for either. An origin counts only once the broker has
  confirmed that it read the helper's answer; without the confirmation the anchor
  is `unverified`. The broker answers its launcher only when the
  helper has completed the record, so a session's first request already finds its
  name. A request whose
  broker has hung up by the time the helper comes to it is not carried out. A record being made has a record version of its
  own, which a broker that predates it refuses.
- **Leaving loses access, for good.** A process started by a service manager
  or a terminal multiplexer outside the anchor has no session, and neither
  has one moved into a user-manager scope (`systemd-run --user --scope`) or a
  resource lease: the user's service manager asks the system manager to move
  it, and it may. Such a process keeps running, and a key request from it is
  refused with a message that names the cgroup it runs in and says to run the
  command in the session itself. It cannot come back: only the process the
  helper adopts enters an anchor. A limited scope inside the session's own anchor, for builds that need one, is KBR-M13.
- **Linux needs Yama `ptrace_scope` ≥ 1,** so that one session cannot trace
  another. The broker refuses to serve without it. `dev-session` sets
  `debug = true`, the opt-in for local development: the sandbox holds no broker
  key and no GitHub login, and its PID namespace shows a session only its own processes, so a
  debugger there can attach to nothing outside the sandbox
  ([process rules](Local-Sandboxing-on-Linux.md#6-process--debugging-requirements)).
- **A sandboxed session is anchored first and sandboxed second.** The sandbox
  needs a cgroup subtree it may manage. The helper creates it inside the anchor's
  slice, moves the caller into it and hands it to the user. The user's service
  manager is not used, because it would move the session out of its anchor. No
  process from outside can enter the subtree, because the common ancestor stays
  root's. Of the broker's endpoints two are bound into the sandbox: its agent socket, and the folder of this session's GitHub gate. The broker makes that folder under a name of its own choosing, never uses it for another session, and lets the session enter but change nothing in it. Like the agent socket, it belongs to the broker account's group, not to a group other accounts share. It is bound read-only and stays empty until the broker has taken the probe's report, once and only from this launch. The broker prepares a gate once per anchor, and only for a process of the launcher outside the sandbox. Its entry socket lies in a folder of its own that no sandbox binds. Without a report in time no gate opens: the session starts without GitHub access, and the launch names the reason.
- **How the anchor of a step in a lease is found.** The broker takes the caller's
  pidfd (for SSH and signing with each message, for GitHub when it accepts the connection), reads the process's cgroup, and walks up
  to the anchor's slice. The caller belongs to the session if that slice is the
  recorded one and is root's, and if the cgroup directly below it is the anchor or
  a subtree the helper recorded. Any depth below that counts, and may belong to
  the user. So a lease's cgroup changes nothing, as long as it lies inside the
  subtree.
- **Why a session's lease lies there.** The RunQuota client places a step itself.
  A step can be placed only from inside a subtree, so a launcher without a sandbox
  also asks for one right after anchoring and moves into it. The launcher names the
  session's subtree as the place for leases (`RUNQUOTA_CGROUP_ROOT`), and `main`, the
  cgroup of the session's own processes, as the one whose limits do not hold for its
  steps (`RUNQUOTA_AGENT_SESSION_SCOPE`). A restricted
  session's step cannot land elsewhere: the kernel refuses a
  move out of the anchor, since the common ancestor is root's, and the user's
  service manager, which could have it moved, is not reachable from the sandbox. If
  the client cannot place the step, it runs in its caller's cgroup, which is the
  session's too.
- **A lease's limit has to take effect.** The kernel hands the memory and CPU
  controllers down only from a cgroup that holds no processes itself. So the top
  of a session's subtree stays empty. The session's own processes run in one
  cgroup below it, leases get another beside it, and the controllers are switched
  on in the top. Limits for the whole session
  belong on the top, which covers both; on the session's own part they would make
  the RunQuota client look for another place for leases. A launch that cannot set
  this up says so when it starts.
- **Leases without swap.** An installation may keep leases from swap: the helper gives the leases folder `memory.swap.max` 0 as its last step and reads it back. A step over its lease's memory is then ended instead of swapped out, while the session's own part keeps its swap. It holds for sessions started after the setting.
- **macOS and Windows** get the anchors of the table in KBR-M7 and KBR-M8. Until
  then no session there gets a GitHub grant. A lease does not matter on macOS: the
  audit session is inherited and has nothing to do with resource limits.
- **Windows needs an account per session, because a job alone is no boundary.** Any
  process of a user can by default open another process of that user, inject code
  into it and take its pipe handle. A session can also have a process started
  outside its job, for example by the Task Scheduler.
  - Such a process still runs as the session's own account, so it reaches no other
    session. The broker refuses it, because it is not in the job.
  - An account goes back to the pool only when no process, scheduled task or
    service of it is left, the access given to it is taken back, and its profile is
    made anew. What cannot be cleared
    keeps the account out of the pool.
  - Nobody can log in to these accounts, and they are in no group of
    administrators. A session's account gets access to its checkout and its own
    state only; the launcher hands in the agent's login as on macOS.
  - The anchor helper is a system service that only makes anchors. It starts the
    session's first process suspended, puts it in the job, and keeps the job's
    handle. The broker never opens a process of a session itself.
  - The pipe takes no remote client. The broker signs only on a connection with the
    session binding, which the Windows client sends from Win32-OpenSSH 8.9 on. An
    older client is refused.
- **macOS has to tell for certain which process is speaking,** for as long as a
  connection lasts, before any broker socket serves there. A broker
  socket asks the process that connects to prove itself, and `ssh`, `git` and
  `gh` cannot answer. So a small relay of ours runs inside the session's sandbox
  and answers for itself: the broker decides by session, not by process.
- **The macOS relay belongs to one session.** It runs in the session's audit
  session and serves only processes of the same one, which it reads from the
  kernel for each connection. Its socket lies in a folder that no other session's
  sandbox shows. So neither another session nor a process outside every session
  can use it. It holds no key and no login, and it ends with the session. If
  KBR-M7 finds that audit sessions cannot serve as anchors, this check has to be
  settled again with the new anchor.
- **macOS: the login keychain is locked inside a session.** macOS keeps a
  keychain's unlocked state
  [per audit session](https://github.com/apple-oss-distributions/Security/blob/Security-61901.120.67/securityd/src/kcdatabase.cpp),
  so a new one sees the person's keychain locked. That suits the broker, but some
  agents keep their own login there. The launcher therefore reads that one login
  before it enters the session and hands it to the agent the way it does on Linux.
  It hands in no other entry. This does not replace the sandbox: a process
  without one can have a program started in the person's desktop session.
- **macOS: how a session is made.** The helper, a LaunchDaemon, makes the audit
  session in a short-lived child, with its flags set explicitly: not the initial
  session, and without graphic access, so no keychain dialog comes from it. Only
  the launcher that asked gets the session's port; it joins before it starts
  anything and drops the port. The helper removes its record when the kernel
  reports the session closed. A process can enter only with a port that a member
  gave it, and that member could speak for it anyway.
- **macOS: who is speaking** is read with each request, not once: the peer's
  audit token must name the relay's own audit session, and its process version
  must still be that of the process with this id.

### Assignments

_Serves: KBR-REQ2, KBR-REQ5._

The authority holds the `ssh` entries of every grant. A broker cannot widen one,
because the authority issues only what is assigned and each target checks it
again.

1. A manager runs `ah keys assign --hosts <a,b> [--computer <name>] [--port-forward]`. The code works on the manager's own computer unless `--computer` names another. Its own broker forwards this
   with the manager's identity, and the authority checks that the caller is a manager and that its own grant contains what it assigns. A manager's grant covers login on every target unless the configuration narrows it. Port forwarding is part of it only where the configuration says so. The answer is a **claim code**.
2. The launcher presents the code when it starts the session's brokers. A code
   works once, on the computer it was issued for, within ten minutes. It names no key and is useless afterwards. The launcher reads it from standard input or a file descriptor, never from an argument, which other processes can read. Before it reads
   the code it makes itself non-dumpable, because another process of the account could otherwise open the same descriptor. A code
   for the manager's own computer works only in a session that this manager started, which the anchor's recorded parent shows. The session anchor that redeems it owns the assignment; a second attempt is refused, logged and shown to the manager.
3. The authority binds the assignment to that computer and session.
   `ah keys assign --session <id>` changes a running session's assignment and
   `ah keys unassign` ends it. An approved access request does the same. A change
   that adds targets takes effect when the session first asks for one of them: the
   broker then fetches a new certificate at once. A change that ends an
   assignment or takes a target from it also revokes the session's certificates,
   wherever it is made ([Assignments that end](#assignments-that-end)).

`ah keys` talks to the session's broker on its one socket, the agent socket, with the agent protocol extension `keys@agent-harbor.com`. A sandboxed session therefore needs no second endpoint. The command never uses `SSH_AUTH_SOCK`.

A session without an assignment can use nothing. The person names managers in the authority's configuration, by computer and session name. A session's name makes it a manager only when its broker vouches for how the session got the name:

- the restore unit of the computer restored that session, matched by its session record and not by its name;
- a running manager on the same computer started it explicitly in the manager role, which the broker recorded at launch;
- the person approved its `ah agent request-access` for the manager role, away from the agents' account. The authority records that approval itself. An `approved-by-person` origin that a broker reports counts as `unverified`.

A name a session chose itself names it in logs and nothing more. One session holds a manager's name at a time: a session the restore unit started, or one the person approved, takes the name over, and any other second claimant is refused. A take-over ends the old holder's assignment at once, not at its next certificate: its broker drops the session's key.
**After a restart** a session gets its name and assignment back in one way only.
The broker keeps, in its own state directory, a session record for each named
session. A record's id belongs to that one session: only a restore for the record
moves it to a new anchor, and a new session of the same name gets a record of its
own. The new record replaces an older one of that name only when the older
session is gone, is not waiting to be restored, and its name was not vouched for;
the record of a vouched name gives way only to a session whose name is vouched
for too. A session that ended while the computer ran on is not started again: the
broker marks a record of the current boot as ended once its anchor has been gone
for five minutes, and a restore passes over marked records. Sessions that ran
until the computer stopped, in order or not, are not marked. While the system
is stopping, however long that takes, no record is marked. Marked records stay
visible in the status for seven days. A **system** unit asks it for the list, starts each session with an
installed program the agents' account cannot change. That program, still in the
unit, asks the broker to be anchored for one session record. The broker reads from
the kernel that the process is in that unit, and gives the
record a restore id, which it reports to the authority with the name. The anchor helper, which is root, checks the unit, the account and the installed program on the process it is about to adopt, in the same step, so the broker needs no capability for it. The program is anchored before it starts anything else, and ends when that fails. Nothing is handed over that another process could steal. The unit's
cgroup belongs to the system manager, so no process of the user can join it. A
unit of the user's own service manager cannot vouch, because every process of
the user can join it. Where only such a unit exists, and on macOS, a restored
manager asks for its role and the person approves it once.

The authority records each target's host public keys when the target is set up,
from the target itself and never by scanning the network: a computer with a broker reports its own keys over its broker's connection. For a computer without one (one that runs CI jobs), the person copies the output of `ah keys target host-keys` to `ah keys authority record-target` on the authority. It returns them with
the certificate. A changed host key needs the person to confirm it, not a manager.

### SSH

_Serves: KBR-REQ1, KBR-REQ3, KBR-REQ5._

The broker speaks the
[SSH agent protocol](https://datatracker.ietf.org/doc/draft-ietf-sshm-ssh-agent/)
on one socket (a named pipe on Windows). The generated SSH configuration points
the targets, and only the targets, at it:

```
Match host <targets> localUser <served user> exec "<installed path>/ah-key-in-session"
    IdentityAgent /run/ah-key-broker/agent.sock
    IdentityFile none
    PreferredAuthentications publickey
    ForwardAgent no
    ProxyCommand none
    ProxyJump none
    StrictHostKeyChecking yes
    KnownHostsCommand <installed path>/ah-key-host-keys %h %H %n
    UserKnownHostsFile none
    GlobalKnownHostsFile none
    ControlMaster no
    ControlPath none
```

- **Only sessions use the broker.** `ah-key-in-session` succeeds only for a process
  inside a session anchor. So the person's own terminal, `root` and every other
  account keep logging in to the same targets as before, with the switch on or off.
  When the check fails, a session has what it had before the broker; `ah health`
  runs the check from inside a session and says so. The programs that set the block
  name every option a later part of the system's configuration could still set for a
  target.

- **The target's host keys come from the authority's record.** SSH asks
  `ah-key-host-keys` for them, and it asks the broker, which answers for the targets
  in the session's grant. It looks for the target by host name and then by the
  name as typed, because the person's configuration may give a target an address. So a sandbox, which hides the person's known hosts, needs
  no list of its own, and a line in the person's list vouches for no target. When the
  broker has no answer, the program fails with a sentence that says what to do, and SSH
  ends the connection.

- **One key pair per session, in memory only.** The broker creates it, and the
  authority certifies its public half. Nothing is written to disk. After a
  broker restart the session gets a new pair.
- **The certificate** names the session and computer as its key ID, carries one
  principal per assigned target (`host:<name>`), is valid for at most 24 hours,
  is bound to the computer's source addresses where they are fixed, and permits
  a terminal only. Agent and X11 forwarding are always off. Port forwarding is on only when the grant has the action `port-forward` on every host the certificate names, because the certificate's permission holds for all of them.
- **The target decides last.** Its `sshd` trusts the CA (`TrustedUserCAKeys`)
  and accepts, through `AuthorizedPrincipalsFile`, only the principal that names itself, and only for the one account named in the configuration. These settings and the revocation list stand in a `Match User` block for that account, so a damaged list never keeps `root` or another account out. The installer refuses `root` as that account. A stolen or mis-issued certificate for one target opens no other.
- **The broker decides first.** It signs a login only on a connection bound with
  [`session-bind@openssh.com`](https://www.openssh.org/agent-restrict.html)
  (OpenSSH 8.9) to the host key of an assigned target. It checks the server's
  signature in that message, refuses a binding made for forwarding, and refuses
  to add, remove, export or lock keys. An SSH signature request for anything
  other than a login is refused.
- **The binding is checked whole.** The broker accepts one binding per agent connection, from the session that later asks for the signature. It signs only login data of the method `publickey-hostbound-v00@openssh.com` whose session identifier and host key are the binding's, for the session's own certificate, and it lists that certificate alone.
- **The socket** has mode 0666, and its folder can be entered by everyone. The broker
  closes a connection from another account than the served user before it reads from
  it, by the credentials the kernel gives, and judges every message by the process
  that sent it. A group would keep out sessions started from a terminal server older
  than the installation, because a process gets its groups at login. Its folder outlives the broker's process, so a running sandbox that shows the folder reaches the broker again after a restart.
- **No shared connections.** A `ControlMaster` socket would let any process of
  the user reuse another session's login, so the generated configuration turns
  it off for targets.
- **The person's own SSH configuration comes first.** SSH reads it before the
  generated block, and the first value it finds for an option wins. So `ah keys on`
  asks `ssh -G` for every target, as the served user and with the block in force. It changes nothing and names
  the option and target where the person's configuration shares connections, uses
  another agent, key or certificate, names host keys of its own, forwards the agent,
  or goes through a proxy or jump host. It also refuses while a shared connection to a target is open.
  `ah health` repeats the check, because that file can change later.
- **What this does not stop:** a process of the same account can still open a shared
  connection on purpose and lend it to another session. Only a sandbox with a home
  of its own prevents that.
- **No onward hop.** A process started on a target through SSH has no anchor
  there.

### Commit signatures

_Serves: KBR-REQ3, KBR-REQ4, KBR-REQ7._

Git is configured with `gpg.format = ssh`, the public commit key as
`user.signingkey`, and `gpg.ssh.program` set to a small client of the broker.
The broker signs only an
[SSHSIG](https://github.com/openssh/openssh-portable/blob/master/PROTOCOL.sshsig)
message in the namespace `git`, with the computer's commit key, for a session
whose assignment allows signing. The commit key is stored in the broker's state
directory without a password (KBR-REQ8).

Each computer has one commit key, named `key:<computer>`, and a session's
assignment may name only the key of the computer the session runs on. A
manager's grant contains `commit sign` only where the configuration says so
(`commit-sign = true`). The manager may then give it to the sessions it assigns,
each with the key of its own computer. The authority gives the broker a signing
permit for the session, which names the key and lasts as long as a certificate.
The broker renews it at half its life and keeps it in memory only.

The launch path gives each session its Git settings, in Git's environment form
and after the pairs already there, because a repository's own configuration could
override a file. In a sandboxed session they are also in the session's home, for
steps that clear the environment. Nothing is written to `/etc/gitconfig` or to
the person's files, so the person's own commits stay as they were. The launch
path asks the broker (`signing@agent-harbor.com`) whether the session holds a
permit, and turns Git's
automatic signing of commits and tags on or off accordingly.
Off is
written explicitly: signatures always go to the broker's client program, so when
the person's own configuration signs every commit, the broker would refuse the
session's commits and they would fail. A session without a permit commits
unsigned.

A landing queue is an anchored service with an assignment of its own, and its
signatures use a key that no session's assignment names.
The broker names a queue as the origin of a request only for a process of the
system unit set up for that queue. The authority's configuration names each queue
of a computer with the public half of its key. For such a request the authority
answers a permit for exactly `key:<queue>@<computer>` and refuses every other
operation. It refuses an assignment, grant, claim code or access request of a
session that names a queue's key. The allowed signers list the key as
`<queue>@<computer>` while the computer is not blocked.

### GitHub requests

_Serves: KBR-REQ1, KBR-REQ3, KBR-REQ6, KBR-REQ13._

GitHub is a NAS service on
[Path B](../Negotiated-Access-Standard.md#path-b-a-broker-issued-credential): the
session gets a token issued by the broker, valid only at that session's broker,
and the broker makes the real request with the person's login. Rejected: a GitHub
App and extra personal tokens. Both are one more credential to protect, and
neither can express a branch.

**How the broker gets the login.** The person keeps their own login as it is and
hands a copy over once, with `ah keys github-login`. The command asks `gh` for the
present login and sends it through the broker's socket, never in an argument or
the environment. The broker takes it only from a process outside every session. It
asks GitHub whose login it is, and refuses any account but the configured one. The
copy lies in the broker's state folder, readable by the broker's account alone, and
the log names the account, never the value. When GitHub no longer accepts it, the
gates close and `ah health` asks for a new one. `ah keys github-login --forget`
removes the copy.

#### What restricts a session

The restriction holds **only while the session cannot read the login.** The
login lies in the person's home directory or keychain. A session with the
person's home, running as the person, can read it and go around the broker. So a
restricted session needs:

- the built-in sandbox profile `dev-session` (proposed for the [profile catalog](Sandbox-Profile-Catalog.md#built-in-profiles)), or a profile that extends it without widening it. The person's home and `/run` are hidden as wholes, each replaced by a place of the session's own, so that what is created there after the start is hidden too. The restriction never rests on a list of single paths: such a path is hidden only if it exists when the session starts, and not when it lies in the working copy. A login location is where the launch's own environment and configuration put it (`AH_HOME`, `XDG_CONFIG_HOME`, `GH_CONFIG_DIR` and the like), not only the usual place in the home; one outside the home and `/run` is hidden with its whole directory, or the session is not restricted. The session has a home of its own, not shared with another session of the same agent, in which the login, Nix's access token, Git's credential store and other sessions' sockets do not exist, and its developer caches are its own;
- its brokers outside that sandbox, reachable by nothing but their sockets.

A session without these gets no GitHub grant, and `ah` says that it is **not restricted**, naming the reason, instead of showing a grant that means nothing. The grant is registered with the broker only by the launch path that has just set up the sandbox and found all of this in place. It does not infer that from the settings: a probe inside the finished sandbox, before the agent starts, tries to open the person's home and every login location, and the grant is registered only once the probe has reported that it tried each of them and that none opens. A place counts as hidden only when it is missing, cannot be opened, is the null device (the way a single file is hidden), or is a folder that holds nothing but what this launch itself put there, such as the path to the working folder. Each login location is tried by itself, also below such a path. That its device or inode number differs from the host's proves nothing, because an overlay shows the same content under other numbers. A report that names no place it tried proves nothing and counts as a failed probe. Every other way in registers nothing and so gets nothing. No variable or marker, present or missing, leads to a grant. The reasons are closed: no session anchor; a way in that does not contain the agent (started behind ACP, by or under a planning or loop supervisor, inside a dev container, or on a backend other than the platform's local sandbox), whatever the profile; no sandbox; a sandbox mode that does not enforce hidden paths; a probe that failed, did not report or could open a hidden place; a host view that shows the person's home; the person's home as the session's home; a bound path that holds or contains a login location; a bound endpoint that can run a command outside the sandbox.

The working copy is the session's own clone, or a worktree of that clone. It is never a checkout the person uses outside a sandbox, nor a worktree of one, so a launch that works in such a checkout in place is refused under this profile. The clone shares no hooks and no configuration with a checkout used outside the sandbox.

Once the agent has started, no program outside the sandbox runs Git in that
clone, because the session can plant commands in its configuration and hooks.
Work leaves it as a push through the gate, or as a bundle the session writes
itself and that Git reads elsewhere. At the end, a check inside the sandbox
looks for uncommitted changes and for commits that are on no remote. The clone
is removed only when that check ran and found none. Otherwise it stays, and the
launcher prints where it is.

| Endpoint the session may need                                                  | Bound by `dev-session`                                                                                                                                                                                                                                                                     | Can it run a command outside, or read the person's home?                                                                                                                                                                     |
| ------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Nix daemon                                                                     | Through a `nix daemon --force-untrusted` per session, outside the session's sandbox and in one of its own: no home, no user settings of Nix, no access token, only the host daemon's socket. Where the installation provides it, it runs under an account the host's daemon does not trust | Builds stay in Nix's sandbox, with the settings of an untrusted user.                                                                                                                                                        |
| Resource leases (RunQuota)                                                     | Its socket, when configured                                                                                                                                                                                                                                                                | It starts nothing: the client starts the step. It moves the step into its lease's cgroup, out of the sandbox's own limits. Only the cgroup changes: the namespaces, the mounts and the hidden home stay the sandbox's.       |
| Agent Harbor REST server                                                       | The session listener, by token only                                                                                                                                                                                                                                                        | It must start no task or session for a session's token, and must deliver its prompts only to its own manager and the person. It never serves another session's data or the Manager's list of sessions to a restricted token. |
| User service manager, terminal multiplexers, container engines, libvirt, Incus | Never                                                                                                                                                                                                                                                                                      | Each starts processes outside the sandbox. Nested sandboxes use a delegated cgroup subtree, and containers run rootless inside.                                                                                              |
| The person's SSH and GPG agents, keyring and desktop bus                       | Never                                                                                                                                                                                                                                                                                      | They act with the person's own keys.                                                                                                                                                                                         |

#### How the stock tools reach the broker

| Tool                 | Reaches the broker by                                                                                                                                    | Presents                                                  |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------- |
| `gh`                 | Its own `http_unix_socket` setting, which sends plain HTTP over a Unix socket ([source](https://github.com/cli/go-gh/blob/trunk/pkg/api/http_client.go)) | `GH_TOKEN`, with the scheme `token`                       |
| `git` over HTTPS     | `http.proxy`, a SOCKS5 proxy on the session's Unix socket (`socks5h://localhost<absolute path>`), and `http.sslCAInfo`, both for `github.com`            | A credential helper's answer: any user, token as password |
| Nix `github:` inputs | A forwarder inside the session (below), in `https_proxy` of Nix's own process only, and the session's certificate bundle                                 | `access-tokens` in the session's Nix settings             |

The broker is the HTTP gate of
[Drop-In Gated Executors](../Department-SaaS-Connectors.md#surface-1-the-http-gate).
Its route map is closed: a request that no route lists is refused.

- **Two processes: one reads, one holds the login.** Everything a session sends
  is untrusted input: HTTP, GraphQL and Git packs. It is read in a sandbox of its
  own, without home, network or login, and within limits on size, depth and time.
  Each session also has a budget, a setting, for its requests to GitHub and for
  the data it sends. Beyond it the answer is 429, and no other session notices.
  What a refused push sent is removed.
  That process hands on only a checked description of the request. The process
  that holds the login builds GitHub's request from the description and never
  passes on the session's own bytes.
- **Route map for `gh`.** The first routes are those of `gh pr create`,
  `gh pr checks` and `gh pr edit`. `gh` uses GraphQL for most of them. A document is parsed whole, with its fragments, aliases and variables, and every field path it selects must be listed, because an allowed field can lead to another repository (`parent`, `forks`, `owner`). A mutation names a repository by its node ID, so the
  broker resolves the ID itself before it compares the repository. Its refusal names
  the field of the request, never what the ID stands for, and is the same whether the
  object lies outside the grant or does not exist: names of repositories and branches
  outside the grant are not the session's to learn.
- **Route map for Git.** `git-upload-pack` is `contents.read` and
  `git-receive-pack` is `contents.push`. Git LFS is not mapped, so it is refused.
  `CONNECT` is allowed to the listed hosts only, by name and on port 443. The
  broker's own advertisement asks for complete packs (`no-thin`), because the
  process that reads them holds none of GitHub's objects. A `git` that cannot use
  a proxy on a Unix socket gets no GitHub access, and the launch says so. The
  proxy's certificate authority belongs to one session. Its certificate names
  the listed hosts as the only ones it may vouch for (name constraints), which
  both `git` and Nix enforce. Its key stays with the gate, and the reading
  process gets only the key of the certificate it shows.
- **A reading process that cannot confine itself** ends before it reads anything
  from the session. The gate accepts no connection until the process has reported
  that it is confined. That is reported as a fault of the gate, never as a refused
  request.
- **A push is checked against GitHub's state, not the client's.**
  1. The broker refuses the push if any ref is outside the grant or is deleted.
  2. It fetches the real tip of each ref, and refuses the push if the client's old
     value differs.
  3. The reading process receives the pack. It checks every object, takes no more
     than a fixed size, and runs no hooks or filters. The push step takes over only
     the objects, into a repository whose configuration the broker wrote.
  4. A push that is not a fast-forward is refused. No action allows one.
  5. The broker compares `.github/` in the new commit with its state on GitHub,
     as described under workflow files. A new branch that shares no commit with a
     base branch is refused.
  6. It pushes all refs or none (`--atomic`), each with
     `--force-with-lease=<ref>:<tip>`, so a ref that moved meanwhile stops the push.
- **Workflow files.** The login may change them, so GitHub would accept such a
  push. So a push needs the action
  `contents.push-workflows` unless `.github/` in the new commit is exactly what
  it is at the branch's real tip, or at the present tip of a base branch. Base
  branches are the default branch and those the person lists for the repository.
  A push to a base branch may only match that branch's own tip. A new branch has
  no tip of its own, so it must match a base branch as it is now: the session
  chooses where a branch starts, and an old commit could bring back a workflow
  that was removed since. The refusal says to rebase. A link or a submodule at
  or under `.github` counts as a change. A root entry that some file system would
  open as `.github` (Unicode and case folding, a trailing dot or space, a short
  name such as `GITHUB~1`) is judged like `.github`. Nothing is sent to GitHub before this check, because
  a push to any branch can already start a workflow.
- **What a workflow runs lies outside `.github/` too:** scripts, build files and
  local actions of the repository. A path check cannot cover them. So the person
  lists the branches a grant may name, and lists one only if the workflows that a
  push to it, or a pull request from it, starts get no secret and no writing
  token, or get them from a protected environment. `ah health` shows the
  workflows it finds that contradict this; it cannot prove that there are none.
- **The login's other rights.** The login carries the person's own exceptions
  from branch rules, and it can merge. The broker reads the rules of a
  repository before its first write there. Where the person may bypass them for
  `dev` or `main`, only the broker's own check protects these branches, and
  `ah health` says so.
- **GitHub sees the person.** Pushes and pull requests appear under their name,
  and they cannot approve a pull request the broker opened. The log says which
  session asked.
- **Nix gets a forwarder of its own.** Nix has no proxy setting for one host, and
  `https_proxy` in the session's environment would send every tool's HTTPS to the
  broker. So the session's `PATH` starts with a `nix` that sets the variable for
  Nix alone. It names a forwarder that runs inside the session's sandbox: it sends
  the listed GitHub hosts to the broker's socket and opens every other connection
  itself, from inside, so the session's network rules apply to it unchanged. A Nix
  started by its absolute path gets no GitHub access through the broker.
- **A private `github:` input works unchanged,** updates included, because Nix
  sends its requests through the broker. An input that is locked and already in
  the store or in a binary cache needs no request at all (checked with Nix
  2.34.8). Nix asks `api.github.com` for the commit of a ref and for its archive.
  The broker answers the first with the commit and its tree only. It follows
  GitHub's redirect for the second itself, so the archive's signed address never
  reaches the session.
- **A commit asked for by its id** can come from another repository of the same
  fork network, because GitHub shares objects there. GitHub gives it to anybody who
  may read one of these repositories and knows the id, so the broker does not check
  where it comes from.

#### The route map for `gh`

_(Proposed with KBR-M4, `approval: pending`.)_ `gh` 2.95.0 sends every request
of `gh pr create`, `gh pr edit` and `gh pr checks` as `POST /graphql` to
`api.github.com`, with `Authorization: token <token>`. The map lists five root
fields. Every other root
field, a subscription, and every other route are refused as unmapped, without an
access hint. The log line names what was not mapped.

| Root field                   | Action         | Resources                                                                                            | What `gh` uses it for                                                       |
| ---------------------------- | -------------- | ---------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- |
| query `repository`           | `pulls.read`   | `repo:<owner>/<name>`                                                                                | the repository, the pull request of a branch or a number, its project items |
| query `node`                 | `pulls.read`   | `repo:` of the node's repository                                                                     | a pull request's checks                                                     |
| query `__type`               | `schema.read`  | `schema:graphql`                                                                                     | which fields GitHub's schema has; it names no repository                    |
| mutation `createPullRequest` | `pulls.create` | `repo:` of `input.repositoryId`, `head:<repo>#<headRefName>`, `base:<repo>#<baseRefName>`            | `gh pr create`                                                              |
| mutation `updatePullRequest` | `pulls.edit`   | `repo:`, `head:` and `base:` of the pull request, and `base:<repo>#<baseRefName>` when it is changed | `gh pr edit`                                                                |

- **Resources.** `repo:<owner>/<name>` is lowercase. The source and target branch
  are resources of their own, `head:<owner>/<name>#<branch>` and
  `base:<owner>/<name>#<branch>`, so a grant entry names them like any other
  resource, and `*` in an entry matches one whole segment between the
  separators `/`, `:` and `#` (`head:example/widgets#feature/*` matches
  `feature/x`, not `feature/x/y`). A value with `:`, `#`, `*`, whitespace or a
  control character, or longer than 255 bytes, makes no resource and is refused.
- **Node IDs.** Where a field names an object by its node ID, the process with
  the login asks GitHub, with its own request and the login, what the node is
  (`node(id:)` with `nameWithOwner`, and for a pull request its branches and
  repositories), and builds the resources from that answer. An ID that
  resolves to nothing, or to an object of another type, refuses the request.
  The session's own values for the repository or the branches are never used
  for such a field.
- **Arguments and selections are closed.** Each root field lists the argument
  paths it takes (`input.title`) and the field paths its result may select.
  Aliases are ignored, fragments are expanded before the comparison, inline
  fragments are looked through, `__typename` is allowed below a root field,
  and a refusal names the path that is not listed. The selection lists contain
  no path that reaches another repository or its contents: no `forks`, no
  `owner.repositories`, and below `parent` only its name and owner.
- **What reaches the process with the login.** The reading process sends the
  route, the placeholder token, the headers `accept`, `user-agent`,
  `graphql-features`, `x-github-api-version` and `time-zone`, and a
  description of the selected operation: its kind, name, variable definitions,
  directives, variables and selection, with every named fragment written as an
  inline fragment of its type condition. That process reads the description
  again, refusing an unknown member, a duplicate member, a name that is not a
  GraphQL name and anything deeper or larger than the reader accepts. It checks
  the description against the map itself and writes the document it sends
  from it. The written document must read back to the same description.
- **Limits.** A body over 1 MiB is refused before any of it is read, a head over
  16 KiB too, and a body with no `Content-Length` is refused. A document over
  256 KiB, bracket nesting deeper than 64 (counted before the parser runs),
  selections deeper than 32, more than 10,000 selections after expansion and
  more than 32 root fields are refused. A request not read within 10 seconds is
  refused with `408`.
- **The answer.** GitHub's answer returns to the session with its status, its
  `content-type` and at most 32 MiB of body. No other header of GitHub's
  reaches the session. An answer that contains the login is withheld (`502`).

#### Pull requests

`pulls.create` names the repository and the resources `head:` and `base:` of its
source and target branch, so an entry limits both by pattern
(`head:example/widgets#feature/*`, `base:example/widgets#agents`).

`pulls.merge` is always in mode `hold`. The person approves each merge on the
authority's computer; a manager may do so only if the person put `pulls.merge`
into its grant.

- **What is approved.** The request shows the pull request, its head commit and
  the target branch. The approval counts once, for ten minutes, and for that
  commit: a head that has moved since needs a new one.
- **What the broker checks after the approval,** at GitHub and not from the
  request: that the head is still the approved commit, and that the reviews and
  checks the target branch's rules require are there. It does so itself, because
  the person's login may be allowed to pass over those rules.
- **How it merges.** It asks for exactly that commit: `expectedHeadOid` in the
  GraphQL call that `gh pr merge` uses, `sha` in the
  [REST call](https://docs.github.com/en/rest/pulls/pulls#merge-a-pull-request). A
  call without it is refused.
- **What stays refused:** merging past a rule, automatic merging later, joining a
  merge queue, and deleting the branch along with the merge. None of these has a
  route, so no other call reaches them.

### Issuing, renewal and outages

_Serves: KBR-REQ5, KBR-REQ8, KBR-REQ9._

A broker reaches the authority over SSH, with a key of its own that opens one forced command and nothing else (`restrict,command=`). The forced command is `ah-key-authority serve --computer <name>`, a binary of its own with the same commands as `ah keys authority`. The computer name in the authority account's `authorized_keys` is who is asking, and a name inside the request only has to agree with it. That key is on the broker's disk without a
password, so a restart needs nobody.

When the authority has not answered for a session, the broker asks it again for that
session no sooner than 10 seconds later. Meanwhile the session's certificate serves
while it is valid, so an assignment that ends right after an outage ends in the
session up to 10 seconds later.

- **The CA key is apart from the code that reads requests.** A signer under an
  account of its own holds it, and accepts only a finished certificate
  description. The authority holds no key, and does not start without a signer.
- **What the signer checks itself.** It refuses a description that is valid for
  more than 24 hours or starts at another time than now (within the clock
  allowance), that names no principal or one not of the form `host:<target>`,
  that carries an extension other than `permit-pty` and
  `permit-port-forwarding`, or that is for one of its own keys. It builds the key
  ID from the computer, the session and the name. It takes the serial from a
  counter it saves before it signs, so no serial repeats, also after a crash.
- **Two keys in the signer.** The CA key signs certificates and nothing else. A
  list key signs the revocation list and the allowed commit signers, each in a
  namespace of its own (`ah-key-revocations@agent-harbor`,
  `ah-key-allowed-signers@agent-harbor`). A target checks a list with the list
  key only.
- **The authority keeps the signer's public keys.** At its first start the
  authority saves the public halves of the signer's CA key and list key in its
  own state. A signer that offers other keys later is refused, so a key made
  after a loss never reaches a certificate or a list unnoticed. When the
  change is meant, the person accepts it on the authority's computer with
  `ah keys authority forget-signer-keys`, which shows the old and the new
  fingerprints. Until then `ah health` there names the refusal. The signer
  makes its keys only when the person asks for it (`ah-key-signer init`), never at
  a start. That command refuses while any key, counter or saved public key is
  there. With `--with-existing-ca` it takes over a CA key that lies there alone and
  makes only the list key. It prints the CA's fingerprint and the public line for the targets.
  A missing key stops the signer.
- **The authority checks what the signer returns.** It passes on a certificate
  only if it is valid under the saved CA key and is exactly the one described:
  key, type, key ID, principals, times, extensions and source addresses. It
  writes a list only if its signature is valid under the saved list key.
- **Serials and versions never go back.** The authority tells the signer the
  lowest serial it accepts, above every serial it has recorded, and refuses a
  lower one. A CA key the signer did not make, found without a counter, starts
  counting above the present time in seconds. The signer records the highest
  version of each list before it signs and refuses any version not above it. A
  list's version is above the last one and at least the present time in seconds,
  so it rises also after the authority's state was lost or put back from a copy.
- **Only a protected process reads a key.** The signer's commands that read or
  make a key protect their memory first. The one that prints the public keys
  reads only the public halves.
- **Keys in memory** of the broker, the authority and the signer are locked
  against swapping and left out of core dumps. A service that cannot do this
  does not start.
- **Renewal** starts at half of the certificate's life. With 24-hour
  certificates, running sessions therefore keep SSH for at least 12 hours after
  the authority stops answering.
- **While the authority is down,** new sessions get neither SSH access nor
  commit signatures. Running sessions keep both until their certificate or
  permit ends, at least 12 hours. Pushes and downloads go on.
- **A second authority** may be configured. It has a CA key of its own, targets
  trust both, and assignments are copied to it, so losing one computer stops
  nothing.
- **When the second one is asked.** A broker asks the authority that answered it
  last. It turns to the other only when that one can't be reached. A refusal is
  final and is never put to the other, so nobody gets from one what the other
  denied. That holds for a session it refused also while it can't be reached.
- **What the two tell each other.** Each fetches the other's changes every
  minute, signed and numbered: assignments and removals, blocks, and the serial
  numbers of issued certificates with their computers and sessions. The later change of an
  entry wins, and where the order is not certain, the removal does. An authority
  that starts, or could not reach the other for a while, fetches these changes
  before it issues anything.
- **How they tell it.** Each publishes its changes as a file beside its lists,
  signed with its list key for this use only. Every change of an entry raises its
  counter above the highest either has seen, so no clock decides. A removed
  assignment stays in the file, and an older copy cannot bring it back. The file
  also names the version of the other's file that was taken in last. A version
  names one file: a different file at the version taken in before is refused.
  After a start of its computer, an authority fetches the other's changes before
  it issues anything, also when its copy is only minutes old.
- **What is taken in is logged.** Each assignment, removal and block from the other
  is a line of this authority's log that names the other. So is a file of the
  other's that it refused, with the reason. An authority that cannot write its log
  takes nothing in.
- **A block travels, its lifting does not.** The person lifts a block on each
  authority. One that was taken over can therefore not open what the person closed
  on the other.
- **What is not copied:** claim codes, access requests and the names of managers.
  The person approves managers on each authority.
- **While one is lost,** the other goes on with its last copy, however old, since
  that is what it is for, and `ah health` shows the copy's age. What the lost one
  changed in its last minute may be missing. That can only be a removal by a
  manager: a block says where it did not arrive.
- **No second authority without this.** The setting for one is refused until both
  exchange their changes.

### Blocking a computer

_Serves: KBR-REQ9._

`ah keys authority block <computer>` makes the authority refuse that computer's broker
and add every certificate issued to it to a key revocation list. The block reaches every configured authority within a minute. If one can't be reached, or has not taken it in after two minutes, the command fails visibly and names it. The block holds at the others, and the missing one takes it in at its next fetch. The computer's commit key leaves the list of allowed signers. The person blocks and unblocks on the authority's
computer (with `unblock` to take it back); no broker's
request does. The authority saves the refusal before it collects the
certificates, so none issued at that moment is missed, and a block it saved but
did not publish goes out at its next start.

One publication runs at a time, so the files on disk are always the newest
version taken. One that ran while a block was being saved does not count that
block as published. A computer taken out of the configuration can still be
blocked while certificates issued to it are valid. The lists are written to a
directory every account can read, outside the authority's private state.

After an unblock the computer may ask
for certificates again, but those the block revoked stay on the list until they
expire. Targets, those that run CI jobs included, fetch the list every minute into the file `sshd` names as `RevokedKeys`. The list carries a rising version number and is signed with a key used for nothing else. A target refuses a bad signature and an older version, so an old list cannot lift a block. With two authorities each has a list of its own, a target keeps both, and a certificate on either is refused. `sshd` reads one file, so the target builds
it anew from the last good list of every authority whenever one changes, and
applies each entry under the CA it names, which must be one of the configured authorities'. A list may
also name certificates of the other authority, by that one's CA and serial, so
that a block works while the other can't be reached. Entries only refuse: no
list can lift what another one refuses. A list is a text file that names its authority, its CA's
fingerprint, its version and its time of issue, with an SSH signature in a
namespace of its own. A target accepts it only when the signature is from that
authority's list key, the list names that authority and its CA, and the version
is above the last good one; the same version must be the same file. The
authority writes the file, and any web server may publish it. The authority's computer can do that itself: a server under an account of its own hands out the published files by their names, read-only and to the configured addresses only. That is the one service there besides the brokers' own connection. A target
that cannot reach the authority still refuses the certificates when they
expire, within 24 hours. The authority issues its list anew every 15 minutes, and
at once after every block or unblock and after a change that ends an assignment or
takes a target from it, each time with a higher version. On a
target, `ah health` warns when the last good list of an authority was issued more
than an hour ago, or when no fetch of it has succeeded for an hour, because the
published copy may then be stale and hide a newer list.

The person enters each computer's commit key in the authority's configuration.
The authority publishes the keys of every computer that is not blocked as an
`ssh-keygen` file of allowed signers, for Git signatures only. Its first line, a
comment, names the authority, the version and the time, and its signature lies
beside it.

Open connections of a blocked computer stay until they end, unless the person
blocks it with `ah keys authority block --disconnect`. The list then also names, among the
certificates it revokes, those whose connections end. Within a minute of installing
the list, each target ends every `sshd` connection whose login used one of them and
that it can confirm as that login's: the journal shows the login as logged by root's
`sshd` over syslog, and the process with the logged number is still that login's
privileged monitor. A connection it cannot confirm, or whose login line is gone from
the journal, stays open; the target reports it, `ah health` there counts such
connections until a round leaves none, and `ah keys authority block --disconnect`
says so. A login line written by another account than root's is ignored and only
counted. Processes the ended connection leaves behind, such as a terminal
multiplexer that serves other sessions, are not ended: the target names the login
session and how many processes it still has, and the person decides. A key ID in an
entry has no control character, no `#` and no space at either end.
A later block without `--disconnect` keeps these entries; an unblock removes them,
and the certificates stay revoked.

A target refuses a list with a line it does not know, keeps its last good one, and
`ah health` there says so. Targets are therefore updated before an authority sends
a new kind of line, and the authority offers such a line only when its
configuration says that the targets know it.

`sshd` refuses **every** public key of the account when the `RevokedKeys` file is
missing or is a damaged revocation list. A file that is no revocation list at all it
reads as a list of plain keys, and then every revoked certificate gets in. So the
fetcher keeps a copy of the last good list and loads the file in force at the start
of every round, before it asks any authority. When the file is missing, does not
load, or revokes something other than the last good lists do, it builds the file from
those lists again. A build that fails is tried again every round, and `ah health`
names it until one succeeds. Without a last good list, a missing file
becomes an empty list, a damaged one stays, and `ah health` reports either until a
list has been fetched. On every kind of Linux,
NixOS included, the target role sets up the fetcher and its timer itself, and only
the block for the target's account names the file, so a damaged one keeps no other
account out. `sshd` trusts an authority's CA only after a list of that authority
signed under that same CA key has been accepted, by a round that read the configuration
in force; a round already running with an older configuration does not count. Without
such a list the installation stops and names the authority. On NixOS, where activation
cannot wait for a list, `sshd` reads the CAs from a file that the fetcher keeps: a CA
enters it once its authority's list has been accepted, and leaves it at the start of the
first round after the configuration stops naming it. The
installer writes an empty list before it changes `sshd`'s
configuration, and never replaces a list that is already there, because an empty one would lift every revocation. On NixOS the list is `/var/lib/ah-key-broker/target/revoked-keys.krl`, since `/etc` is generated there, and the fetcher replaces the file by rename only after
`ssh-keygen` has read the new one.

### Assignments that end

_Serves: KBR-REQ5._

A session's manager often runs on another computer than the session, and its
certificate may be valid for a day, so its broker learns of a change from the
lists, not from the manager. When an assignment ends or loses a target, the
authority where the change is made adds every certificate it issued to that
session and that has not expired to its revocation list, by its CA and serial,
and issues the list at once. A narrowed assignment is revoked too, because the
old certificate names the target taken from it. Each entry says why: a block or
a changed assignment.

- **The target decides.** Targets fetch the list every minute, so one refuses
  the session's old certificate within a minute of the change.
- **The broker reads the same list.** Every minute it fetches each authority's
  list from the address the targets use, with the same checks: the list key,
  the authority and its CA, and a version above its last good one. When a
  certificate of its own is on the list, it drops that certificate and the
  session's signing permit, and fetches a new certificate at once. A session
  whose assignment lost one target thus keeps the others after at most a
  minute without any. When the change is made through the broker of the
  session's own computer, that broker drops the certificate at once.
- **The refusal names the cause.** Once the broker has found the entry, and
  until the new certificate is there, it refuses the session's logins with the
  sentence that its certificate was revoked because its assignment changed.
  `ah health` on the session's computer names the session and the time of the
  change. On a target, which refuses before the broker knows, `ah health`
  counts the refused logins of revoked certificates by their reason.
- **With two authorities** the change reaches the other one within a minute
  ("What the two tell each other"). A certificate that the other one issued
  to the session before it took the change in, it learns of by its serial in
  the next round, and puts on its own list. So every certificate of the session
  is on a list within two minutes of the change, and targets refuse it a
  minute later.
- **When a list cannot be fetched.** A target keeps its last good list, and a
  certificate revoked after it goes on serving there until it expires, within
  24 hours, as for a block. `ah health` on the target warns after an hour. A
  broker that cannot fetch the list keeps the session's certificate, as during
  an outage, because the targets decide.
- **Open connections** follow the rule for a block. They stay until they end,
  unless the manager gives `--disconnect` to `ah keys unassign` or
  `ah keys assign --session <id>`. The list then also names those
  certificates among the ones whose connections end, and each target ends the
  connections it can confirm, within a minute of installing the list. A
  narrowed assignment ends this way the connections to the targets the session
  keeps, too, because they used the same certificate.

### Keys with a password

_Serves: KBR-REQ8._

The person may add a key that is encrypted at rest. A request for a locked key
waits and is shown to the person over the sudo broker's
[approval transport](Sudo-Broker.md#approval-transport), with a password field.
The password goes from that prompt to the broker, is used once to decrypt the
key into the broker's memory, and is forgotten. The broker takes it from no argument, environment variable, file or session. Any program of the agents' account can imitate a prompt on its own computer, so the prompt goes to a device on which no agent runs. Where there is none, no prompt is sent: the person unlocks the key as root in a terminal, and `ah health` says so. The key stays unlocked until
the broker or the computer restarts, or `ah keys lock` is run.

The person can also unlock a key on the computer itself: `ah keys unlock <key>`,
run as root in a terminal, reads the password without showing it and hands it to
the broker over a socket that only root can open. It accepts no password that
does not come from a terminal. No socket a session can reach has a message for a
password. Several requests for one locked key wait for the same prompt, for at
most ten minutes, and they never take the places of requests for other keys.
Wrong passwords are answered more and more slowly.

**Which keys need one.** KBR-REQ8 sets the default: fleet and commit keys have no
password. The person may turn the other form on for any key.

|                                    | No password (default for fleet and commit keys)          | One-time password after each restart                                     |
| ---------------------------------- | -------------------------------------------------------- | ------------------------------------------------------------------------ |
| After a restart at night           | SSH and commits work again at once                       | That key is refused until a person types the password                    |
| A stolen disk or backup            | The key can be read, unless the disk itself is encrypted | The key cannot be read without the password                              |
| Someone becomes root while it runs | The key can be read                                      | The key can be read from memory once it is unlocked                      |
| On the authority                   | New sessions get SSH as soon as it is up                 | No renewal until a person comes; running sessions keep at least 12 hours |
| The person's effort                | None                                                     | One prompt for each computer and restart                                 |

### Log

_Serves: KBR-REQ2._

The broker and the authority each append one JSON line per decision to a file
only their own account can write: time, session, computer, the scope entry's service, action and resource (for a push each ref with its old and new commit), the certificate serial, and the outcome with its reason.
Key material, tokens and passwords are never logged. `ah agent audit list
--keys` reads the broker's log, and a session sees its own lines.

### Failure

Any error refuses the request. The broker never falls back to another key or
agent. Each refusal says what was refused and what to do, for example:
`ah keys: this session is not assigned to build-02. Ask your manager to run: ah
keys assign --session <id> --hosts build-02`.

The SSH agent protocol carries no message, so `ssh` shows only `Permission denied (publickey)`. The reason, with the `ah agent request-access` command to run, is in the log line, and a session sees its own lines.

### Platforms

_Serves: KBR-REQ12._

| Concern        | Linux                             | macOS                                         | Windows                             |
| -------------- | --------------------------------- | --------------------------------------------- | ----------------------------------- |
| Broker account | System user, systemd service      | System user, LaunchDaemon                     | Service with a virtual account      |
| Keys at rest   | State directory, mode 0700        | State directory, mode 0700                    | State directory, service-only ACL   |
| Anchor helper  | Root service that creates cgroups | The [privileged daemon](Privileged-Daemon.md) | A system service that makes anchors |
| Agent endpoint | Unix socket                       | Unix socket                                   | Named pipe                          |

## Alternatives considered

- **Forwarding or sharing an `ssh-agent`.** The key is not copied, but every
  process that reaches the socket can use it for any host. It cannot tell
  sessions apart.
- **`ssh-add -h` destination constraints.** They limit where a key is used, and
  the broker relies on the same session binding. They know nothing of sessions,
  and targets still accept the key from anywhere.
- **[Teleport](https://goteleport.com/docs/) and similar access platforms.**
  They issue short-lived certificates, but to a user or a machine identity, and
  need their own proxy and cluster. The part missing here, telling sessions of
  one user apart, would still have to be built.
- **[Epithet](https://github.com/epithet-ssh/epithet).** A certificate authority
  with a per-connection agent, close to this design. It authenticates a person
  through OIDC, which an unattended session cannot do.
- **Giving the agent a short-lived push token.** Simpler, but a misled agent
  could send it away and push from elsewhere until it expires.
- **One central service that makes every GitHub request.** No agent's computer
  would hold a login, but the person's login is on those computers anyway, and
  every push would depend on one computer.

## Open questions

1. **macOS logins.** How each agent that keeps its login in the keychain takes it
   from the launcher instead, and a run on a real Mac that confirms what the
   published source says about audit sessions (KBR-M7).
2. **Windows accounts.** Whether agents and developer tools work under an account
   per session, with access to the checkout only (KBR-M8). If they do not, an
   AppContainer per session is the next candidate.
3. **What a sandboxed session cannot do yet.** KBR-M12 lists it by running real
   work in the sandbox.

## Changes to other specs

_Proposed, for the developer's approval._

1. **[Negotiated Access Standard](../Negotiated-Access-Standard.md), "Which path a
   service takes".** "The path depends on the credential the broker holds, not
   only on the service. The broker takes Path V when the service is at N3 **and**
   the full credential it holds can mint a narrower one, and Path B otherwise."
2. **[Connector Credential Matrix](../Connector-Credential-Matrix.md), GitHub.**
   "V with a GitHub App's key; **B** with a person's login, which cannot mint a
   narrower token."
3. **[Drop-In Gated Executors](../Department-SaaS-Connectors.md#drop-in-gated-executors).**
   - A gate listener may be a Unix socket that speaks plain HTTP, for a tool that
     supports one.
   - The placeholder is also accepted with the scheme `token`, and as the
     password of `Basic` with any user name.
   - A GraphQL route may take a body of up to 1 MiB. The document in it stays at
     most 256 KiB.
   - A route may declare `body_format = "git-receive-pack"`. The gate receives
     the pack into a repository of its own and pushes from there, so the 256 KiB
     limit does not apply. Such a call is never held and replayed: outside the
     grant it is refused with the `request-access` hint.
4. **[Connector registry](../Department-SaaS-Connectors.md#the-connector-entries-of-the-registry).**
   Two capabilities for source hosts: `source.read` (read only) and
   `source.pull_request.open` (`outward`), both under `publication.approve`.
   An action the grant allows as unattended is not held.
5. **[Sandbox profile catalog](Sandbox-Profile-Catalog.md#built-in-profiles).** The
   built-in profile `dev-session`, with the fields `home` and `nix-daemon`.
6. **[Negotiated Access Standard](../Negotiated-Access-Standard.md), who approves.**
   A manager session may approve a request that its own grant contains, except one
   that adds `contents.push-workflows` or `pulls.merge`. Everything else, and a target's changed host key, needs the person.

## References

- [Sudo Broker](Sudo-Broker.md), [Egress Broker](Egress-Broker.md),
  [Privileged Daemon](Privileged-Daemon.md)
- [Sensitive Store Key Custody](../Sensitive-Store-Key-Custody.md)
- [Negotiated Access Standard](../Negotiated-Access-Standard.md)
- [OpenSSH certificates](https://github.com/openssh/openssh-portable/blob/master/PROTOCOL.certkeys),
  [`sshd_config`](https://man.openbsd.org/sshd_config)
- [GitHub rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets)
