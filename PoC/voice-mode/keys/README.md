# API keys for the voice prototypes

The cloud talker path (VMP-M8 in
`milestones/2026-11-02-Voice-Mode-Prototypes.milestones.org`) needs a Gemini
API key. The bench reads it from one file at a standard location, the way
tests across our repositories read their development credentials. The
pattern is a metacraft-dev-guidelines policy (Proposed):
`policies/dev-credentials.md` in metacraft-dev-guidelines. Zahary Karadjov
decided on 2026-11-12 that the key is kept there, sealed in infra for the
team, and that the earlier macOS Keychain store is removed.

| File               | What it does                                                                                         |
| ------------------ | ---------------------------------------------------------------------------------------------------- |
| `gemini-key-setup` | `just voice-gemini-key-setup`: get or reuse a key, verify it, seal it into infra (or write the file) |
| `with-gemini-key`  | Run one command with the key from the key file in its environment (`GEMINI_API_KEY`)                 |
| `gemini-key.sh`    | Where the key file is, and the reader both scripts and `conductor/run.sh` share                      |
| `tests/`           | The scripts end to end with a fake key, a local stub API, a stub sealing script and recording shims  |

## Where the key is read from

```text
${AGENT_HARBOR_VOICE_CREDENTIALS_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/metacraft/dev-credentials/agent-harbor-voice}/gemini-api-key
```

That is `~/.config/metacraft/dev-credentials/agent-harbor-voice/gemini-api-key`
unless you set `XDG_CONFIG_HOME` or `AGENT_HARBOR_VOICE_CREDENTIALS_DIR`. The
variable names the directory, never the key. The file holds the key on one
line.

The reader (`gemini-key.sh`) follows symbolic links and checks the file they
point to. It refuses, naming the path and the mode it found:

- a key directory that is not `0700` (owner-only);
- a key file that its group or other users can read, write or execute
  (anything but `0600` or stricter);
- a missing, empty or malformed file, or a link to a file that does not
  exist.

It never falls back to another source. A `GEMINI_API_KEY` or
`GOOGLE_API_KEY` already in the environment is replaced, with a note that
names the variable but not its value.

## Team

The key is sealed in metacraft-labs/infra's dev-credentials set
`agent-harbor-voice` (`lib/dev-credentials.nix`,
`secrets/dev-credentials/agent-harbor-voice/gemini-api-key.age`). It is
encrypted with age to the set's members' keys. The dev-credentials
home-manager module, which `~/dotfiles` imports, deploys it after
`home-switch` once `~/dotfiles` lists the set in `mcl.devCredentials.sets`.
The module makes the set directory `0700` and links `gemini-api-key` to
agenix's decrypted copy, `0600`, which the reader accepts as it is.

To use the key in one session without `home-switch`, run
`just dev-credentials-unlock agent-harbor-voice` in infra. It prints the
`AGENT_HARBOR_VOICE_CREDENTIALS_DIR` to export.

To seal a new or replacement key, run `just voice-gemini-key-setup` (below).
It pipes the verified key into infra's sealing script. Sealing needs only
the set's public recipients, not anyone's age identity, so whoever runs the
recipe can seal. The resulting `.age` file is then only in that infra
working tree: commit it and open a pull request into infra's `live`, which
is PR-gated. The recipe prints this as its next step and automates none of
it.

## Third-party developers

Outside the team you cannot open the team's set, so use a Gemini API key of
your own (free tier: <https://aistudio.google.com/apikey>). Put it in the
same place:

```bash
mkdir -p -m 0700 ~/.config/metacraft/dev-credentials/agent-harbor-voice
( umask 077; cat > ~/.config/metacraft/dev-credentials/agent-harbor-voice/gemini-api-key )
# paste the key, press Enter, then Ctrl-D
```

You can also keep it in another directory (mode `0700`, the file `0600`) and
point `AGENT_HARBOR_VOICE_CREDENTIALS_DIR` at that directory. Or let the
recipe get the key, verify it and write the file:

```bash
just voice-gemini-key-setup --route url --store local-file
```

Use `cat` or the recipe, not `echo <key> > file`. A key on a command line
lands in your shell history.

## Getting the key: `just voice-gemini-key-setup`

Run it from a terminal at the repository root:

```bash
just voice-gemini-key-setup                         # asks which route; seals into infra
just voice-gemini-key-setup --route gcloud --project agent-harbor-voice-poc
just voice-gemini-key-setup --route url [--no-open]
just voice-gemini-key-setup --store local-file      # write the key file instead of sealing
```

`--help` lists every option and the exit statuses.

### Routes

- **gcloud**: first checks gcloud's login without prompting
  (`gcloud auth print-access-token --quiet`, stdin from `/dev/null`, the
  token discarded). A login that is missing, has expired or needs
  reauthentication stops the recipe with exit status 3 before any other
  gcloud call. The recipe then asks you to run `gcloud auth login` and rerun
  it, or to take `--route url`. A login that fails in a later step (billing,
  services, the key listing, the create) stops the same way. The recipe then
  shows the active account, the project (`zahary-sandbox` unless `--project`
  says otherwise) and whether the project has billing. It warns that a key in
  a project with billing enabled can incur charges, because the free tier
  applies only without billing. It stops when the Gemini API is not enabled
  in the project, and prints the `gcloud services enable` command.
  - **Reuse first.** It lists the project's API keys
    (`gcloud services api-keys list`, which returns no key strings) and looks
    for one whose display name starts with `Agent Harbor voice PoC`, the name
    this recipe gives the keys it creates. If it finds exactly one, it reads
    that key with `gcloud services api-keys get-key-string` and creates
    nothing. `--key-id <ID>` names the key to reuse, skipping the listing:
    for the key that exists, `--project agent-harbor-voice-poc --key-id
ah-voice-poc-gemini-20261112180407`. If several keys match, the recipe
    stops and lists their IDs for `--key-id`.
  - **Create** only when no key matches, or with `--new-key`. It asks for
    `yes` first, then runs `gcloud services api-keys create` with an API
    target restricted to `generativelanguage.googleapis.com`.
- **url**: opens <https://aistudio.google.com/apikey> (`--no-open` only
  prints it), with short instructions, and reads the pasted key with hidden
  input (`read -s`). It refuses to run without a terminal, so a key cannot
  be piped in from shell history or a file.

Either way it then verifies the key with one request to the Gemini API,
listing one model (`GET /v1beta/models?pageSize=1`), with the key in the
`x-goog-api-key` header. A key that Google rejects is never sealed or
written. The URL route lets you paste up to three times. The gcloud route
retries for about a minute, because a new key can take that long to work.
If a new key still fails, it prints the `gcloud services api-keys delete`
command for it.

### Where the verified key goes (`--store`)

- **`infra`** (the default): the key is piped, as one newline-terminated
  line on stdin with no arguments, into infra's sealing script
  `scripts/dev-credentials/seal-agent-harbor-voice.sh`, run in the infra
  checkout. The checkout is `$MCL_INFRA_DIR`, by default `~/m/dev/infra`, the
  metacraft workspace's development checkout of metacraft-labs/infra. The
  script (metacraft-labs/infra#2305) accepts only a key matching
  `^AIza[0-9A-Za-z_-]{35}$`, writes
  `secrets/dev-credentials/agent-harbor-voice/gemini-api-key.age` (the bare
  key, sealed to the set's public recipients) and prints only that path and
  the key's length, which is not a secret: every Gemini key has 39
  characters. Its output is shown with any copy of the key replaced by
  `<redacted>`. Before it gets a key, the recipe stops:
  - with exit status 4 when the script is missing or not executable,
    printing the command to run with `MCL_INFRA_DIR` set and the
    `--store local-file` alternative;
  - with exit status 4 when `age`, `jq` or `nix-instantiate`, which the
    script runs, is not on `PATH`, printing the command that reruns it from
    infra's dev shell (`nix develop $MCL_INFRA_DIR -c ...`);
  - with exit status 1 when `gemini-api-key.age` already exists and `FORCE`
    is not `1`, as the script itself would. After a key rotation, rerun with
    `FORCE=1`, which reaches the script through the environment.

  Nothing has been created or read at that point. After a seal, the recipe
  prints the next step: commit the `.age` file in infra and open a pull
  request into `live`; once it merges, `~/dotfiles` needs the set in
  `mcl.devCredentials.sets` and its `mcl-infra` input moved to that
  revision, and `home-switch` deploys the key.

- **`local-file`**: writes the key file itself, with the directory `0700`
  and the file `0600`. It writes a temporary file in the same directory and
  renames it into place. Then it reads the file back through the bench's
  reader and compares. It never replaces an existing file or link, such as
  one infra's module deployed.

### Exit status

| Status | Meaning                                                                                                                                         |
| ------ | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| 0      | A verified key was sealed into infra, or written to the key file                                                                                |
| 1      | Any other failure, such as a rejected key, a declined confirmation, a failed seal, or an existing `.age` without `FORCE=1`. Nothing was stored. |
| 3      | gcloud's login is missing, expired or needs reauthentication. Nothing was created or stored.                                                    |
| 4      | `--store infra`, and infra's sealing script was not found or `age`, `jq` or `nix-instantiate` is missing. Nothing was created, read or stored.  |

### Keeping the key secret

The key never appears in an argv, on stdout or stderr, or in a log. It moves
only through bash variables, the `read` and `printf` builtins, and pipes
into the stdin of curl (`--config -`) and of infra's sealing script. The
only file it is written to is the key file of `--store local-file`. gcloud's
file logging is turned off for the script's gcloud calls (its
`core/disable_file_logging` property), because gcloud copies everything it
prints into `~/.config/gcloud/logs/`, including the create's result with the
key string. The create's own output is shown only when it fails, with any
key string redacted.

## Using the key

```bash
PoC/voice-mode/keys/with-gemini-key -- <command> [args...]
PoC/voice-mode/keys/with-gemini-key conductor/run.sh pytest tests/test_live_cloud.py
PoC/voice-mode/conductor/run.sh --talker gemini --input-wav q.wav   # loads it itself
```

`with-gemini-key` exports `GEMINI_API_KEY` from the key file and `exec`s the
command. `conductor/run.sh` does the same when it is given `--talker gemini`.
Both fail with exit status 1, running nothing, when the reader refuses the
file. The message names the full path and `AGENT_HARBOR_VOICE_CREDENTIALS_DIR`,
and gives the commands that create the file. The key reaches the command
only through its environment. Like any environment variable, the key can be
read by processes of the same user (`ps -E`), but it is never on a command
line, which every user can read.

## Tests

```bash
python3 -m unittest discover -s PoC/voice-mode/keys/tests
```

They run the scripts with a fake key, stdin on a real pseudo-terminal, the
real curl against a local stub of the Gemini API, and the real filesystem
for the key file. A stub stands in for infra's sealing script. Recording
shims stand in for `gcloud` and `open`, and tripwires stand in for
`security` and for the sealing script's tools (`age`, `jq`,
`nix-instantiate`). The test file's header justifies each stub. The tests check:

- the hidden input is not echoed;
- the key is absent from stdout, stderr, every child's argv, the request URL
  and every file but the `--store local-file` key file;
- the sealing script runs in the infra checkout with no arguments and gets
  the key as exactly one newline-terminated line on stdin; the stub keeps
  the real script's contract (no arguments, the key format, refusing an
  existing `.age` without `FORCE=1`, printing only the path and length);
  its output is redacted; a failing script is reported; a missing script or
  a missing `age` stops with exit status 4, and an existing `.age` without
  `FORCE=1` with exit status 1, before any tool runs; `FORCE=1` reaches the
  script and replaces the seal; the next step names the `.age` file and the
  pull request into `live`;
- a rejected or malformed key is neither sealed nor written;
- the gcloud route reuses the key it made before, by display name or
  `--key-id`, without creating one; several matches stop with the IDs;
  `--new-key` creates; an unrelated key is ignored;
- the gcloud route shows the account, project and billing warning, creates
  nothing without confirmation, and creates a key restricted to the Gemini
  API, with file logging off;
- a missing, expired or reauthentication-requiring gcloud login stops the
  gcloud route with exit status 3 at every step, and the url route does not
  need gcloud at all;
- `--store local-file` writes `0600` in a `0700` directory, honours the
  override directory, and never replaces an existing file or link;
- the reader: the default path, `XDG_CONFIG_HOME` and the override variable;
  a deployed link to a `0600` file accepted; a group- or world-accessible
  file, a link to one, a directory that is not `0700`, a missing, empty or
  malformed file and a dangling link refused, with the path; an environment
  key replaced, never used as a fallback; the key never printed;
- nothing runs `security`, and no script names the Keychain.
