# API keys for the voice prototypes

The cloud talker path (VMP-M8 in
`milestones/2026-11-02-Voice-Mode-Prototypes.milestones.org`) needs a Gemini
API key. This directory gets one, seals it and hands it to the bench. The
recipe was decided on 2026-11-04 by Zahary Karadjov, who left the choice of
store to the implementation; the store and the reasons for it are below.

| File               | What it does                                                                                  |
| ------------------ | --------------------------------------------------------------------------------------------- |
| `gemini-key-setup` | `just voice-gemini-key-setup`: get a key, verify it, seal it                                  |
| `with-gemini-key`  | Run one command with the sealed key in its environment (`GEMINI_API_KEY`)                     |
| `gemini-key.sh`    | The store's item name and the read/export functions both scripts and `conductor/run.sh` share |
| `tests/`           | The scripts end to end with a fake key, a local stub API and recording shims                  |

## Getting the key

The operator runs this from a terminal at the repository root:

```bash
just voice-gemini-key-setup                 # asks which route
just voice-gemini-key-setup --route gcloud  # or --route url [--no-open]
```

It explains what it does, then offers two routes:

- **gcloud**: `gcloud services api-keys create` in project `zahary-sandbox`
  (`--project` changes it), with an API target restricted to
  `generativelanguage.googleapis.com`. Before creating anything it shows the
  active gcloud account, the project and whether the project has billing,
  warns that a key in a project with billing enabled can incur charges (the
  free tier applies only without billing), and asks for `yes`. It stops
  without creating a key when the Gemini API is not enabled in the project,
  and prints the `gcloud services enable` command instead. It takes the new key
  from `gcloud services api-keys get-key-string`, so nothing is pasted.
  Before any of that it checks gcloud's login without prompting
  (`gcloud auth print-access-token --quiet`, stdin from `/dev/null`, the
  token discarded). When the login is missing, has expired or needs
  reauthentication, the recipe stops with exit status 3 before any other
  gcloud call, and asks you to run `gcloud auth login` and rerun it, or to
  take `--route url`. A login that fails in a later step (the billing
  check, the services check, the create) stops the same way.
- **url**: opens <https://aistudio.google.com/apikey> (`--no-open` only
  prints it), with short instructions, and reads the pasted key with hidden
  input (`read -s`; it refuses to run without a terminal, so a key cannot be
  piped in from shell history or a file).

Either way it then verifies the key with one request to the Gemini API, listing
one model (`GET /v1beta/models?pageSize=1`), with the key in the
`x-goog-api-key` header. A key that Google rejects is never sealed. The URL
route lets the operator paste up to three times. The gcloud route retries for
about a minute, because a new key can take that long to work. If it still
fails, the script prints the `gcloud services api-keys delete` command for the
key it created.

The key never appears in an argv, on stdout or stderr, in a log or in a file
in the repository. It moves only through bash variables, the `read` and
`printf` builtins, and pipes into the stdin of curl (`--config -`) and of
`security -i`. gcloud's file logging is turned off for the script's gcloud
calls (its `core/disable_file_logging` property), because gcloud copies
everything it prints, the create's result with the key string included, into
`~/.config/gcloud/logs/`. The create's own output is shown only when it fails,
with any key string redacted.

## The store: the macOS login Keychain

The key is sealed as a generic password, service
`agent-harbor.voice-poc.gemini-api-key` and account `GEMINI_API_KEY`, in the
user's default (login) Keychain. Running the recipe again replaces it.

Why this store:

- **The bench runs on m4, a Mac**, and the conductor and bench read the key
  from the environment (`talkers.py`). The Keychain encrypts the key at rest
  under the user's login, and `/usr/bin/security` hands it to a process with
  no new tool and no prompt: the item trusts `security`, which created it.
- **Agent Harbor already relies on it.** The `ah` vault can be unlocked by the
  same OS keystore (`ah credentials unlock-method set os-keychain`,
  `specs/CLI/credentials.md`), and `crates/ah-macos-keychain` and the agents'
  credential readers use it.
- **The `ah` vault cannot be the store yet.** The vault can seal the key as a
  service credential, but `ah` hands a vault secret only to an agent it
  launches. It has no command that runs an arbitrary process, such as the
  bench, with a vault secret in its environment. Adding one
  (`ah credentials exec`) is a CLI change that needs a spec change approved
  by a human (VMP-M8 Implementation Details).
- **agenix, which infra's script uses, does not fit.** It encrypts a secret
  into a file committed to a repository for CI hosts to decrypt. This key
  serves one operator's bench on one Mac, and it must not land in the
  repository, even encrypted.

The store is macOS only. On another host, set `GEMINI_API_KEY` in the
environment for one run.

## Using the key

```bash
PoC/voice-mode/keys/with-gemini-key -- <command> [args...]
PoC/voice-mode/keys/with-gemini-key conductor/run.sh pytest tests/test_live_cloud.py
PoC/voice-mode/conductor/run.sh --talker gemini --input-wav q.wav   # loads it itself
```

`with-gemini-key` exports `GEMINI_API_KEY` from the Keychain and `exec`s the
command. `conductor/run.sh` does the same when it is given `--talker gemini`.
Both keep a `GEMINI_API_KEY` or `GOOGLE_API_KEY` that is already set, and
both fail, running nothing, when no key is sealed. The key reaches the command
only through its environment. Like any environment variable, the key is
readable by processes of the same user (`ps -E`), but it is never on a command
line, which every user can read.

## Tests

```bash
python3 -m unittest discover -s PoC/voice-mode/keys/tests
```

They run both scripts with a fake key, stdin on a real pseudo-terminal, the
real curl against a local stub of the Gemini API, and recording shims for
`security`, `gcloud` and `open`. The test file's header justifies each stub.
They check:

- the hidden input is not echoed;
- the key is absent from stdout, stderr, every child's argv and every file but
  the simulated Keychain;
- a rejected or malformed key is not sealed;
- the gcloud route shows the account, project and billing warning, and
  creates nothing without confirmation;
- the gcloud route creates a key restricted to the Gemini API, with file
  logging off, and refuses a key string that fails the format check;
- a missing, expired or reauthentication-requiring gcloud login stops the
  gcloud route up front (and in the billing, services and create steps) with
  exit status 3 and the `gcloud auth login` / `--route url` message, and the
  url route does not need gcloud at all;
- a seal that does not read back is reported as a failure;
- sealing writes the documented item, and `with-gemini-key` reads it back.
