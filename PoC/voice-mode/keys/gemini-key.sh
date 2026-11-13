# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Where the voice PoC finds its Gemini API key, and how a process reads it
# back (VMP-M8; keys/README.md). Sourced by gemini-key-setup (which can
# write the file for a developer without infra access), with-gemini-key and
# conductor/run.sh (which read it). Bash 3.2 compatible: the operator may run
# it with macOS's /bin/bash.
#
# The key is one file in a standard location, the dev-credentials layout of
# metacraft-labs/infra (lib/dev-credentials.nix, services/dev-credentials/):
#
#   ${AGENT_HARBOR_VOICE_CREDENTIALS_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/metacraft/dev-credentials/agent-harbor-voice}/gemini-api-key
#
# The team gets it from infra's dev-credentials set `agent-harbor-voice`:
# the set is sealed there with age, and the home-manager module that
# ~/dotfiles imports links each file of the set into that directory on
# home-switch (the directory 0700, the link pointing at agenix's decrypted
# copy, 0600). A third-party developer, who cannot open the team's set,
# creates the same file with a key of their own (keys/README.md,
# "Third-party developers").
#
# The directory variable follows isonim-email's contract, the first consumer
# of dev-credentials: one variable per set, named after the set and ending in
# _CREDENTIALS_DIR (isonim-email reads ISONIM_EMAIL_CREDENTIALS_DIR), that
# replaces the set's whole directory and defaults to
# ${XDG_CONFIG_HOME:-$HOME/.config}/metacraft/dev-credentials/<set>. infra's
# module exports a set's `directoryVariable` when it deploys to a
# non-default directory, and `just dev-credentials-unlock <set>` prints it
# for a session-only copy, so this name is the one infra declares for the
# set.
#
# The reader follows the consumer contract of a metacraft-dev-guidelines
# policy, policies/dev-credentials.md §3 (Proposed, not yet approved): the
# variable names a directory, never the secret; links are followed; a set
# directory that is not 0700 or a file other users can access is refused; a
# missing file fails with its path, the variable and how to create it; and
# there is no fallback to another source.
#
# The key is handed over only through command substitution and the
# environment, never through argv: a process's argv is visible to every user
# in `ps`. Nothing here prints it.

VOICE_GEMINI_KEY_SET="agent-harbor-voice"
VOICE_GEMINI_KEY_FILE_NAME="gemini-api-key"
VOICE_GEMINI_KEY_DIR_VARIABLE="AGENT_HARBOR_VOICE_CREDENTIALS_DIR"

# Print the set's directory: the override variable, else the standard one.
voice_gemini_key_dir() {
  if [[ -n "${AGENT_HARBOR_VOICE_CREDENTIALS_DIR:-}" ]]; then
    printf '%s\n' "$AGENT_HARBOR_VOICE_CREDENTIALS_DIR"
  else
    printf '%s\n' "${XDG_CONFIG_HOME:-$HOME/.config}/metacraft/dev-credentials/${VOICE_GEMINI_KEY_SET}"
  fi
}

# Print the key file's path.
voice_gemini_key_path() {
  printf '%s/%s\n' "$(voice_gemini_key_dir)" "$VOICE_GEMINI_KEY_FILE_NAME"
}

# Status 0 when $1 has the charset and length of a Google API key. It also
# keeps quotes, spaces and backslashes out of the curl config that carries it.
voice_gemini_key_well_formed() {
  [[ "$1" =~ ^[A-Za-z0-9._-]{20,255}$ ]]
}

# Print the mode string `ls` shows for $1, following a symbolic link
# (`ls -L`), without the trailing ACL or extended-attribute marker macOS adds
# ("drwx------@"). Fails when $1 cannot be listed. An agenix-deployed key is
# a link (itself lrwxr-xr-x) to agenix's decrypted copy, 0600, so the
# target's mode is the one that matters.
voice_gemini_key_mode_of() {
  local listing
  listing="$(ls -ldL "$1" 2>/dev/null)" || return 1
  listing="${listing%% *}"
  printf '%s\n' "${listing:0:10}"
}

# Refuse, with the path and the mode found, a set directory ($1) that is not
# 0700 or a key file ($2) that its group or other users can access (the
# dev-credentials policy's "Read safely": the set directory is 0700 and no
# file in it is group- or world-readable). infra's module makes the set
# directory 0700 and links the file to a 0600 copy, so a deployed key
# passes. Any group or other bit on the file is refused, not only read: a
# key file others can write could be swapped for theirs.
voice_gemini_key_check_modes() {
  local dir="$1" file="$2" mode
  mode="$(voice_gemini_key_mode_of "$dir")" || mode="unreadable"
  if [[ "$mode" != "drwx------" ]]; then
    echo "error: the key directory ${dir} must be 0700 (drwx------); it is ${mode}. Fix it with: chmod 700 \"${dir}\"" >&2
    return 1
  fi
  mode="$(voice_gemini_key_mode_of "$file")" || mode="unreadable"
  if [[ "${mode:4:6}" != "------" ]]; then
    echo "error: the key file ${file} must be accessible only to you (0600); it is ${mode}. Fix it with: chmod 600 \"${file}\"" >&2
    return 1
  fi
}

# Print, on stderr, how to provide the key file: where it is read from, the
# variable that moves the directory, and how to create the file (the
# policy's "Fail clearly when a file is missing").
voice_gemini_key_remedy() {
  local dir path
  dir="$(voice_gemini_key_dir)"
  path="$(voice_gemini_key_path)"
  cat >&2 <<EOF
The voice PoC reads its Gemini API key only from ${path}
(\$${VOICE_GEMINI_KEY_DIR_VARIABLE} replaces the directory). To provide it
(PoC/voice-mode/keys/README.md):
  - Team: the key is sealed in metacraft-labs/infra's dev-credentials set
    "${VOICE_GEMINI_KEY_SET}"; ~/dotfiles deploys it there on home-switch
    (the README's "Team" section).
  - Third-party developers: put a key of your own there (the README's
    "Third-party developers" section):
      mkdir -p -m 0700 "${dir}"
      ( umask 077; cat > "${path}" )   # paste the key, then Ctrl-D
    or let \`just voice-gemini-key-setup --store local-file\` get, verify
    and write it.
EOF
}

# Print the key on stdout (for command substitution only). Returns 1 with a
# message on stderr, and nothing on stdout, when the file is missing, empty,
# open to other users, in a directory that is not 0700, or does not hold one
# well-formed key. There is no fallback to another source.
voice_gemini_key_read() {
  local path key
  path="$(voice_gemini_key_path)"
  if [[ -L "$path" && ! -e "$path" ]]; then
    echo "error: ${path} is a link to $(readlink "$path"), which does not exist." >&2
    echo "A dev-credentials link dangles when this host's age identity could not decrypt the set at home-switch; check home-manager's activation output." >&2
    voice_gemini_key_remedy
    return 1
  fi
  if [[ ! -e "$path" ]]; then
    echo "error: no Gemini API key at ${path}." >&2
    voice_gemini_key_remedy
    return 1
  fi
  if [[ ! -f "$path" || ! -r "$path" ]]; then
    echo "error: ${path} is not a readable file." >&2
    voice_gemini_key_remedy
    return 1
  fi
  voice_gemini_key_check_modes "$(voice_gemini_key_dir)" "$path" || return 1
  # $(< file) is bash's builtin read of a file: no child process, so the key
  # is in no argv. It drops trailing newlines; a CR or trailing blanks from an
  # editor are trimmed below.
  key="$(<"$path")"
  key="${key//$'\r'/}"
  key="${key#"${key%%[![:space:]]*}"}"
  key="${key%"${key##*[![:space:]]}"}"
  if [[ -z "$key" ]]; then
    echo "error: ${path} is empty." >&2
    voice_gemini_key_remedy
    return 1
  fi
  if ! voice_gemini_key_well_formed "$key"; then
    echo "error: ${path} does not hold one Gemini API key (20 or more letters, digits, '-', '_' or '.', on one line)." >&2
    voice_gemini_key_remedy
    return 1
  fi
  printf '%s\n' "$key"
}

# Export GEMINI_API_KEY from the key file, the only source: a GEMINI_API_KEY
# or GOOGLE_API_KEY already in the environment is replaced (GOOGLE_API_KEY is
# unset, since talkers.py would read it when GEMINI_API_KEY is empty), with
# a note naming the variable, never its value. The dev-credentials policy
# has a consumer take the secret from the set directory only, so the tests
# exercise the one route the bench uses. Returns 1 with a message on stderr,
# leaving the environment unchanged, when the file cannot be used.
voice_gemini_key_export() {
  local key name
  key="$(voice_gemini_key_read)" || return 1
  for name in GEMINI_API_KEY GOOGLE_API_KEY; do
    if [[ -n "${!name:-}" ]]; then
      echo "note: ignoring ${name} from the environment; the key comes from $(voice_gemini_key_path)." >&2
    fi
  done
  unset GOOGLE_API_KEY
  export GEMINI_API_KEY="$key"
}
