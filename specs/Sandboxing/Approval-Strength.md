<!-- cspell:words Yubi YubiKey -->

# Approval Strength and Second Factors

> **Status:** ☐ Planned (approval: pending). This spec carries out the
> operator's decision of 2026-12-27: how strong a yes must be is a setting, the
> weaker levels stay supported, and a weaker level is the default where the
> person has set up no second factor. The design is a draft under review. The
> [Sudo Broker](Sudo-Broker.md) and the [Key Broker](Key-Broker.md) both use
> these levels, factors and enrolment.

## Overview

A person approves what an agent may do: a privileged command through the sudo
broker, a key's use or a GitHub action through the key broker. This spec decides
what counts as that person's yes. Three **levels** say how strong the yes must
be. **Second factors** are the things the person sets up to reach the strongest
level. A program that runs under the agents' account cannot produce a second
factor's proof.

Nothing that works today is taken away. A person who sets up nothing keeps
today's approvals, and the product tells them what those do not protect
against.

## Terminology

| Term         | Meaning                                                                                                                                                 |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Level**    | How strong a yes must be on one computer: `standard`, `os-prompt` or `strict`.                                                                          |
| **Factor**   | Something the person holds that can prove a yes: the Agent Harbor app on a phone, a one-time password generator, a passkey, or a security key.          |
| **Proof**    | What a factor gives for one request: a signature, an assertion or a code. Its **kind** names the factor kind, or the surface where there was no factor. |
| **Verifier** | The component that acts on the yes and checks the proof itself: the root daemon for sudo, the key broker's authority for keys and GitHub.               |
| **Request**  | What the person is asked to approve, as the verifier holds it. Its hash covers every byte shown to the person.                                          |

## Requirements

### ASF-REQ1: Three levels; the weakest needs nothing set up

| Level       | What counts as a yes                                                                                                                                                                                                            | What it protects against                                                                                                                                      | What it does not protect against                                                                                                                                                                        | What must be set up                                                                            |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| `standard`  | Today's approvals: a decision in the TUI, the WebUI, the CLI or the REST API, including "allow for this session", "always allow" and the launch allowlist (`--allowed-sudo-commands`).                                          | An agent that runs a command nobody allowed. A mistake an agent makes on its own. Every run is logged.                                                        | A program under the person's account that answers the approval itself, or that shows the person a misleading request.                                                                                   | Nothing.                                                                                       |
| `os-prompt` | A confirmation in the operating system's own prompt that shows the request's command whole. Each run needs its own confirmation; nothing is allowed for the session.                                                            | A program under the account that answers through the Agent Harbor surfaces: it has no way to answer the system's prompt.                                      | A program that can drive the screen or the keyboard (X11, accessibility permission), or that shows a look-alike prompt and reads what the person types. The proof stays on the computer that showed it. | An operating system whose prompt names the request (macOS, Windows; Linux with such a prompt). |
| `strict`    | A proof of an enrolled factor, bound to this request, or the key broker authority's own terminal (`authority-terminal`). Each run needs its own proof, except entries for unattended runs that the person signed with a factor. | A program under the account that answers the request itself, imitates a prompt, or changes what the person saw (with a factor that shows the request itself). | A computer where the agents' account becomes root without a password, or is a Nix trusted user: there nothing on that computer holds. A one-time password typed into a look-alike prompt.               | At least one factor, enrolled on the computer of the verifier (ASF-REQ5).                      |

The levels are ordered: `standard` < `os-prompt` < `strict`. A yes that counts at
a level counts at every lower level.

### ASF-REQ2: The default follows what is set up

Where the person has enrolled no factor, the level is `standard`. Once a factor
is enrolled for a computer, the level of that computer is `strict`. The person
may then choose a weaker level for that computer, explicitly and per computer
(ASF-REQ4). So that nothing that ran unattended stops, the enrolment shows the
level change before it takes effect, lists the commands this computer runs
without a decision at the time (the launch allowlist and "always allow"), and
offers to sign them as entries for unattended runs with the new factor in the
same step; the person may instead keep the current level. _Observed:_ a computer without a factor runs sudo with today's
approvals; after the person enrols a passkey, the next sudo request asks for it.

### ASF-REQ3: Every factor through one interface

The factors are kinds of one interface, which both brokers call. A factor:

- is **enrolled** for a person and a computer, and gets an id, a kind and a
  label the person chose;
- answers a **challenge** made from the request's hash, the verifier's own
  random value for this request, and an end time;
- returns a **proof** that the verifier checks itself, against the enrolled
  record it holds.

The person may enrol several factors of several kinds at once; any one of them
counts. New kinds join through the same interface.

| Factor kind                                       | The proof                                                                                                                                                                                                                            | Bound to the request                         | An authority on another computer can check it itself                                                                    |
| ------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `phone-app` (the Agent Harbor app on a phone)     | The device key's signature over the challenge and the answer; the app shows the request the verifier signed.                                                                                                                         | Yes                                          | Yes: it holds the enrolled public key.                                                                                  |
| `passkey`                                         | A WebAuthn assertion whose challenge is the challenge above.                                                                                                                                                                         | Yes                                          | Yes: it holds the enrolled credential's public key and checks the relying party.                                        |
| `security-key` (YubiKey, other FIDO2 keys)        | A FIDO2 assertion over the challenge, made through the browser or directly over CTAP.                                                                                                                                                | Yes                                          | Yes, as for a passkey.                                                                                                  |
| `totp` (one-time passwords)                       | A six-digit code, used once per time step.                                                                                                                                                                                           | No: a code fits any request of its time step | Only where the authority asks for the code itself, in its own prompt; a code another computer passes on does not count. |
| _no factor:_ `authority-terminal`                 | The verifier's own terminal, on its own computer where no agent runs, shows the request and takes the answer (`ah keys authority approve <request>`). The key broker's authority only: the root daemon runs on the agents' computer. | Shown by the verifier itself                 | Not needed: the verifier asks itself. It counts at `strict`, also after a factor is enrolled.                           |
| _no factor:_ OS prompt (`os-prompt` level)        | None that leaves the computer.                                                                                                                                                                                                       | Shown, not provable                          | No: only the computer that showed the prompt.                                                                           |
| _no factor:_ an Agent Harbor surface (`standard`) | None.                                                                                                                                                                                                                                | No                                           | No.                                                                                                                     |

### ASF-REQ4: Only the person lowers a level, with the current proof

A level is lowered only by the person with a proof at the current level: a
factor's proof at `strict`, the system's prompt at `os-prompt`. A repository's
settings, a configuration file, an environment variable or an agent never
lower it; a weaker value found there is ignored and named in `ah health`. No
session enrols, changes or removes a factor, and no session lowers a level, by
its token, as a Manager session or by any other route. Raising a level needs no
proof. _Why:_ otherwise a program under the account simply switches the
protection off.

### ASF-REQ5: Enrolment needs the person

The verifier keeps its enrolled factors and each computer's level where only
root (or the authority's own account) writes. The first factor is enrolled only
after an operating-system authentication that names the enrolment, given as an
administrator; every later one also with a proof of a factor already enrolled.
Enrolment shows the factor's label and kind on both sides. A person who lost
every factor enrols a new one, or lowers the level, as an administrator at the
verifier's own computer: at the key broker authority's terminal
(`authority-terminal`), or for sudo after the operating system's administrator
authentication (ASF-REQ5). A factor of one
computer counts on another only once enrolled there too. _Why:_ a factor that a
program of the agents' account enrolled would make `strict` its own.

### ASF-REQ6: Each decision records its level and proof

Each decision records the level that was in force, the proof's kind and the
factor's id, beside the request's hash. A weaker yes is never shown as a
stronger one: the surfaces, the audit log and `ah agent audit list` name the
kind. A proof counts once, for the request whose hash it covers, and not after
its end time or the request's, by the verifier's own clock. A one-time password
carries no hash: the verifier asks for it on its own surface beside the request
it shows, and counts it for that request only.

### ASF-REQ7: The product says which level is on

`ah health`, the WebUI's settings and each approval prompt name the level of the
computer. At `standard` and `os-prompt` they say in one sentence what the level
does not protect against (ASF-REQ1). Where the agents' account becomes root
without a password, or is a Nix trusted user, `ah health` says that no level
holds there.

### ASF-REQ8: An organization may set a minimum

An organization may set a minimum level for its own servers and the computers
they manage. Below it, a decision does not count, and the person cannot choose a
lower level there.

### ASF-REQ9: A minimum level per kind of request

A verifier may require a minimum level for a kind of request, above the
computer's level. Work inside an existing grant needs no new proof, however the
grant was given: at launch, by a manager or by the person. _Why:_ a restart at
night stops no work ([KBR-REQ8](Key-Broker.md)). The key broker's kinds are listed under
[Key broker](#key-broker).

## Sudo broker

- At `standard` the sudo broker works as [Sudo-Broker.md](Sudo-Broker.md)
  describes it today.
- At `os-prompt` the broker asks the system's prompt for each run. `AllowPersist`
  is refused.
- At `strict` the root daemon (`RunElevated`) checks the proof itself before it
  runs a command. `AllowPersist` is refused, the launch allowlist narrows what an
  agent may ask for and approves nothing, and the local dialog never counts. A
  command runs without a proof at the time only on an entry for unattended runs
  that the person signed with a factor: it names the command pattern, the
  computer, the account the command runs as, the agents' account, and when it was
  written and ends. The root daemon checks the entry's signature at each use.

## Key broker

The key broker's authority is the verifier. It checks every proof itself.
Another computer's word that a person said yes is never a proof. At `standard` it
counts as a `standard` yes, and the authority records it as that; it never counts
for a request that needs `os-prompt` or `strict`. A one-time password counts only
where the authority itself asks for it.

- Each decision carries its level and the proof's kind (ASF-REQ6).
- The proof is bound to the request's hash, counts once, and ends (ASF-REQ3,
  ASF-REQ6).
- A minimum level per kind of request (ASF-REQ9):
  - more access for a session: the computer's level;
  - the Manager role, merging a pull request (`pulls.merge`), pushing workflow
    changes (`contents.push-workflows`) and accepting a target's changed host
    key: `strict`. Until the person has enrolled a factor, these kinds
    _(open: the operator's question)_ either need a command on the authority's
    computer (`authority-terminal`), or run at the weaker level with a warning.
- The password of a protected key is a secret, not a yes: no level replaces it,
  and [Key-Broker.md](Key-Broker.md#keys-with-a-password) says where it may be
  typed.
- A decision a Manager session may make under its own grant is not a person's
  approval, and this spec does not change it.
- No session enrols or changes a factor, or lowers a level (ASF-REQ4).
- Work inside an existing grant needs no new proof (ASF-REQ9).

## Build order

Each step is its own milestone, with its own tests.

1. The levels and their records: the per-computer level, lowering with the
   current proof, the proof's kind in every decision, `ah health`.
2. Passkeys and security keys (FIDO2), which the hosted service already has.
3. One-time passwords.
4. The Agent Harbor app on a phone.

## References

- [Sudo Broker](Sudo-Broker.md), [Key Broker](Key-Broker.md),
  [Privileged Daemon](Privileged-Daemon.md)
- [Interactive Login Requests](../Interactive-Login-Requests.md)
