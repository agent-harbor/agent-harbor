<!-- cspell:disable -->

# Review hosts survey: where `ah ask --deep-think` could run

Survey date: 2026-11-26. Read-only. Nothing was submitted to any service, no
login was opened, no credential, cookie or token was read. Everything below is
what the probes printed; "unknown" means not established.

## Method

- Hosts from `fleet-campaign hosts`. Skipped by rule: `m1-mini` (the guide
  `~/dotfiles/docs/old-school-tmux-home-fleet-development.md` marks it, with
  `win-ci-bare-001`, as kept out of campaigns; not probed even though the
  brief lists it as a workstation candidate), `eli-pc` and `eli-gpu-laptop`
  (Windows), `local` and `rpi2` (see below), `macbook-2009`.
- `ssh -o BatchMode=yes -o ConnectTimeout=15 <host> true`: `eli-gpu-laptop`,
  `macbook-2009` and `rpi2` did not answer, so they were not probed. `eli-pc`
  answered but is Windows (out of scope).
- Per host, over `ssh ... 'bash -l -s'` with a script that only runs `ah
--version`, `ah ask --help` (flag grep), `ah browser-profiles list`, `ah
browser-profiles show <name>` (prints per-service cookie presence only),
  `command -v`, `ps`, `tmux ls`, `git rev-parse`. `m4` (this machine) ran the
  same script locally.
- "Authenticated" below is the literal word `ah browser-profiles show` prints
  (`authenticated` versus `no session cookies`) for the named service. This
  was not checked against the service itself, and whether the account is
  eligible for ChatGPT "Pro Extended" or Gemini "Deep Think" is unknown.

## What `ah ask` offers (same on every probed host)

Every probed host reports `ah 0.6.17-dev (channel release)`. The `ah ask
--help` of that version lists `--deep-think` (alias `--pro`), `--service`,
`--browser-profile`, `--browser <NAME_OR_PATH>`, `--non-interactive`,
`--incognito`, `--session`, `--continue-session`, `--timeout`, `-o`,
`--prompt-file`, `--attach-bundle`. All of these were found by grep on every
host.

- `--browser <NAME_OR_PATH>` drives a real system Chromium (name resolved on
  PATH, or an absolute path) instead of the default Electron-hosted browser;
  the help says the real Chromium clears the Cloudflare challenge that
  Electron trips on ChatGPT. Opt-in.
- `--non-interactive` makes `ah ask` fail fast with `not_authenticated`
  instead of opening a login surface, which is what an unattended review
  wants.
- Profiles are listed with `ah browser-profiles list` and inspected with `ah
browser-profiles show <name>` (also `login`, `import-cookies`,
  `copy-cookies`, `discover`). Profile directories are under
  `~/.local/share/agent-browser-profiles` (Linux, observed in a warning
  message) and `~/Library/Application Support/agent-browser-profiles` (macOS,
  observed on m4).
- `ah browser doctor` exists (`ah browser --help`) and `specs/Browser-Automation/Browser-Command.md`
  says `ah health` calls it per configured profile. Not run: not needed to
  answer the questions, and not confirmed read-only.

## Per-host findings

Profile counts exclude the `lim-*` profiles (Claude/Codex/Grok limit
probes). Profile names that embed account identifiers are written as
`chatgpt-*`. "Chromium on PATH" means `command -v chromium|chrome|google-chrome`
found a binary in the login shell.

| Host              | OS                   | `ah`       | Browser binary on PATH (for `--browser`)                                | Display at probe time                              | ChatGPT-cookied profiles                                                                                                                            | Gemini-cookied profiles                                                           | Checkouts (`~/m/dev`, `~/ah/dev`)                                                                                          |
| ----------------- | -------------------- | ---------- | ----------------------------------------------------------------------- | -------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| m4 (this host)    | macOS arm64          | 0.6.17-dev | `google-chrome`, `/Applications/Google Chrome.app`                      | macOS session (no `DISPLAY` var, normal for macOS) | 14: 7 `chatgpt-*`, 6 `profile-N`, `zahary@agent-harbor.com`; plus `claude-minted`                                                                   | 21: 19 `profile-N`, `zahary`, `zahary@agent-harbor.com`                           | `~/m/dev`: only metacraft-dev-guidelines (branch `docs/promotion-external-reds`); `~/ah/dev/agent-harbor` `dev` d99fdcbdc6 |
| m1                | macOS arm64          | 0.6.17-dev | `google-chrome`, Google Chrome.app                                      | macOS                                              | `default`, 7 `chatgpt-*`, 6 `profile-N`, `zahary@agent-harbor.com`, `claude-minted`                                                                 | `default`, 19 `profile-N`, `zahary@agent-harbor.com`                              | `~/m/dev/agent-harbor` `record` 41c3467c6f; `~/ah/dev/agent-harbor` `agents` a479ac9602                                    |
| m3                | macOS arm64          | 0.6.17-dev | `google-chrome`, Google Chrome.app, `Xvfb`                              | macOS                                              | same set as m1                                                                                                                                      | same set as m1                                                                    | `~/m/dev`: only guidelines; `~/ah/dev/agent-harbor` `agents` 31811685356                                                   |
| home-pc           | Linux x86_64 (NixOS) | 0.6.17-dev | `chromium`, `google-chrome`, `google-chrome-stable`, `electron`, `Xvfb` | none set in the ssh shell                          | `default`, 7 `chatgpt-*`, 6 `profile-N`, `zahary@agent-harbor.com`, `claude-minted`                                                                 | `default`, 19 `profile-N`, `gemini-main`, `dev-all-services`, `claude-*` profiles | `~/m/dev`: only guidelines; `~/ah/dev/agent-harbor` `dev` 1df2b82ee7                                                       |
| arch              | Linux x86_64         | 0.6.17-dev | `chromium`                                                              | none set                                           | `ah browser-profiles list` failed to print: "Disk quota exceeded" on the host; first listing showed `default` with ChatGPT and Gemini authenticated | see left                                                                          | `~/m/dev`: only guidelines; `~/ah/dev/agent-harbor` `agents` 78edaed166                                                    |
| high-mem-server   | Linux x86_64         | 0.6.17-dev | none                                                                    | none (no Xvfb seen)                                | `default`, `profile-1`, `claude-minted`                                                                                                             | `default`, 4 `profile-N`, `gemini`                                                | `~/m/dev/agent-harbor` `gosti/sandbox-selectable`; `~/ah/dev/agent-harbor` `agents` a477d8726b                             |
| gpu-server-001    | Linux x86_64         | 0.6.17-dev | none                                                                    | several `Xvfb` processes running                   | `default`, `profile-1`, `claude-minted`                                                                                                             | `default`, 6 `profile-N`                                                          | `~/m/dev`: only guidelines; `~/ah/dev/agent-harbor` `dev` da09dbc54c                                                       |
| gpu-server-002    | Linux x86_64         | 0.6.17-dev | none                                                                    | none                                               | same as gpu-server-001                                                                                                                              | same as gpu-server-001                                                            | `~/m/dev/agent-harbor` `dev` d99fdcbdc6; `~/ah/dev/agent-harbor` `agents` e370102223a                                      |
| nixos-ci-bare-001 | Linux x86_64         | 0.6.17-dev | none                                                                    | none                                               | `default`, `profile-1`, `claude-minted`                                                                                                             | `default`, `claude-minted`, 6 `profile-N`                                         | `~/m/dev` exists, no repos found; `~/ah/dev/agent-harbor` `feat/subscription-model` 20bad81b6c                             |
| nixos-ci-bare-002 | Linux x86_64         | 0.6.17-dev | none on PATH; a Playwright chromium is in the nix store and running     | none                                               | `default`, `profile-1`, `claude-minted`                                                                                                             | `default`, 6 `profile-N`                                                          | `~/m/dev` missing; `~/ah/dev/agent-harbor` `importer-wip-preserve-20261121`                                                |
| nixos-ci-bare-003 | Linux x86_64         | 0.6.17-dev | none                                                                    | none                                               | `default`, `profile-1`, `claude-minted`                                                                                                             | `default`, `claude-minted`, 6 `profile-N`                                         | `~/m` and `~/ah/dev` missing                                                                                               |
| nixos-ci-bare-004 | Linux x86_64         | 0.6.17-dev | none                                                                    | none                                               | `default`, `profile-1`, `claude-minted`                                                                                                             | `default`, 6 `profile-N`                                                          | `~/m/dev`, `~/ah/dev` missing                                                                                              |
| xps-nixos         | Linux x86_64         | 0.6.17-dev | none                                                                    | none (headless by design per guide)                | 7 `chatgpt-*`, `claude-minted`                                                                                                                      | none                                                                              | `~/ah/dev/agent-harbor` `agents` 3d8bb962c0                                                                                |
| macbook-2012      | Linux x86_64         | 0.6.17-dev | none                                                                    | none                                               | `claude-minted` only                                                                                                                                | none                                                                              | no `~/m/dev`, no `~/ah/dev`                                                                                                |

Authenticated state, from `ah browser-profiles show` (single reads, not an
exhaustive sweep):

- `default`: ChatGPT and Gemini both "authenticated" on m1, m3, home-pc, arch,
  high-mem-server, gpu-server-001/002 and nixos-ci-bare-001..004 (all created
  2026-10-15T10:50:59Z, the same timestamp on every host). On m4 `default`
  shows "no session cookies" for both.
- `claude-minted`: ChatGPT authenticated on all hosts; Gemini not, except on
  nixos-ci-bare-001 and nixos-ci-bare-003.
- m4: `profile-1`, `profile-2`, `profile-4` show ChatGPT and Gemini both
  authenticated; `zahary@agent-harbor.com` both; `zahary` Gemini only;
  `chatgpt-03-21-00-...` ChatGPT only. The other `chatgpt-*` and `profile-N`
  profiles were not each shown.
- `profile-1` on gpu-server-001 and nixos-ci-bare-001: both authenticated.
- Identical creation timestamps on `default` across hosts suggest the profiles
  were copied between hosts. That is an inference; how they were created was
  not checked.

Activity in flight: no `ah ask` / `ah research` / `ah spec` / `ah plan`
process on any probed host (`ps` count 0 each). Present instead:
`playwright-mcp` Chromium helpers on several hosts, and on m4 a long-running
`ah browser internal-host` (started 13 Nov) from
`~/ah/browser-durable-instances`; on arch a live `/usr/lib/chromium/chromium`
(Wayland flag, started 01:30, about 27 CPU-minutes). Whether those use any
review profile is unknown. tmux window counts (information only): m4 23 (`ai`)
plus 19 (`bastion`) plus 52 (`management`), m3 13, arch 29, high-mem-server
31, gpu-server-001 16, gpu-server-002 15, nixos-ci-bare-002 65, -003 47.

## Ranking by readiness for browser reviews

| Rank | Host                                                        | Ready now?                                                                                                                                                                                             | What it lacks                                                                                                                                                                                                         | Operator action                                                                                                                                        |
| ---- | ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 1    | m4 (this host)                                              | Closest: `ah` 0.6.17-dev, `google-chrome` for `--browser`, a desktop session, ChatGPT and Gemini authenticated profiles (`profile-1/2/4`, `zahary@agent-harbor.com`), `~/ah/dev/agent-harbor` on `dev` | `default` profile has no cookies; `~/m/dev` has no agent-harbor checkout; it is the primary management bastion with many sessions, so browser windows compete for the operator's screen                               | None for the profiles named. Confirm which profile's subscription includes Pro Extended / Deep Think.                                                  |
| 2    | m1, m3                                                      | `ah`, Chrome, `default` has both services authenticated, same profile set as m4 plus `default`                                                                                                         | m1 is also a bastion; m3 is the macOS CI host and runs local LLM inference. m1 `~/m/dev/agent-harbor` is on branch `record`; neither is the campaign worktree                                                         | None if `default` is acceptable.                                                                                                                       |
| 3    | home-pc                                                     | `ah`, `chromium`/Chrome, `Xvfb`, ChatGPT and Gemini profiles, extra `gemini-main` / `chatgpt-main` names                                                                                               | The operator's occasional desktop (guide: agents run at low priority); profile listing is large (595 lines incl. test profiles)                                                                                       | None known.                                                                                                                                            |
| 4    | gpu-server-001/002, nixos-ci-bare-001..004, high-mem-server | `ah` and `default`/`profile-N` profiles with both services authenticated; Xvfb processes exist on gpu-server-001                                                                                       | No `chromium`/Chrome on PATH (so `--browser chromium` fails unless an absolute path is given; the default Electron browser on a headless host is untested here); no display seen; several have no `~/ah/dev` checkout | Install or point at a Chromium; verify headless works with a test that does not submit a question. Hosts are CI/shared; guide asks for care with load. |
| 5    | arch                                                        | `ah`, `chromium`                                                                                                                                                                                       | `ah browser-profiles list` hit "Disk quota exceeded"; a Chromium process burning CPU; Wayland desktop                                                                                                                 | Free disk space first.                                                                                                                                 |
| 6    | xps-nixos                                                   | `ah`, 7 `chatgpt-*` profiles                                                                                                                                                                           | No Gemini profile; no browser on PATH                                                                                                                                                                                 | Gemini login via `fleet-campaign ask-creds`.                                                                                                           |
| 7    | macbook-2012                                                | `ah` only                                                                                                                                                                                              | Only `claude-minted`; no checkouts; a 2-core service host                                                                                                                                                             | Not a candidate.                                                                                                                                       |

Never headless credential extraction: any missing login would be an
interactive one by the operator, for example
`fleet-campaign ask-creds <host> <window> <dir> ah browser-profiles login <profile>`
(the helper splits a tmux pane and focuses it so the operator enters
credentials; its argument shape was read from its usage line, not run).

## Recommendation for D4

Run the browser reviews on m4 (this workstation) first. It is the only host
that combines the needed binary, a desktop session, authenticated ChatGPT
and Gemini profiles, a checkout of agent-harbor and the existing worktree used
by this campaign. Use `--browser google-chrome --non-interactive
--browser-profile <name>` so a stale login fails fast instead of waiting for a
human. Keep m3 and home-pc as fallbacks; they have equivalent profile sets.
The Linux CI and GPU hosts are not ready for browser reviews without a
Chromium on PATH, and the guide treats them as shared capacity.

Parallelism, known versus assumed:

- Known (spec): `specs/Browser-Automation/Browser-Command.md` and
  `specs/Automation-Session-Lifecycle.md` say a browser profile allows one
  alive instance, guarded by `<profile-root>/.ah-browser.lock`, and a second
  `--new` for the same profile fails with exit 75; different profiles run
  concurrently. That text governs `ah browser`.
- Unknown: whether `ah ask` takes that same lock or may reuse an instance, so
  two simultaneous `ah ask` runs on one profile are not known to be safe.
  Neither run was attempted. Whether one account tolerates concurrent
  deep-think requests, and any service rate limits, are also unknown.
- Plausible plan: one review session per distinct profile. m4 has many
  ChatGPT-cookied and Gemini-cookied profiles, but these are different
  accounts, and whether each has the Pro Extended / Deep Think entitlement
  is unknown. Start with two concurrent runs (one ChatGPT profile, one Gemini
  profile), then try a second ChatGPT profile before scaling out.
- The `ah ask --help` default timeout is 120 s; a deep-think review needs an
  explicit `--timeout` (the spec says 1200 in an example and 3600 for
  reviews).

## Gaps

- Profile counts for hosts with many `lim-*` profiles come from a second
  probe that dropped `lim-*`; arch's second probe failed on quota.
- `ah browser doctor` and `ah health` were not run.
- m1-mini was not probed (kept out of campaigns by the guide), although the
  brief named it as a candidate workstation; the operator can lift that.
