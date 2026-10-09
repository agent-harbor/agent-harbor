# The Gemini question capability is claimed from an archive outside its own version window

|             |                                                       |
| ----------- | ----------------------------------------------------- |
| Status      | open                                                  |
| Recorded    | 2026-10-01                                            |
| Observed in | agent-harbor `7542464d6` (`agents-to-dev-2026-09-30`) |
| Area        | agent-question capability registry; agent archives    |

## Observed

The registry claims Gemini has the `ask_user` question tool for **every**
version (`VersionScope::Any`,
`crates/ah-scenario-format/src/agent_question/capabilities.rs`). The only
archive that supports that claim is outside the rolling version window, and the
one archive inside the window contradicts it:

```sh
# 16 tools, including ask_user
python3 -c "import json;print(sorted(t['name'] for t in json.load(open('agent-requests/gemini-cli/0.40.1/tools.json'))))"
# 15 tools — the same list minus ask_user
python3 -c "import json;print(sorted(t['name'] for t in json.load(open('agent-requests/gemini/0.54.0/tools.json'))))"
```

The two lists are otherwise identical, so this is a single tool's presence, not
two unrelated captures.

`gemini-default` is `0.59.0`; the window lives under the `gemini` slug, and
`0.54.0` is its in-window baseline anchor. `0.40.1` is a `gemini-cli` capture
from before the window.

## Why no test catches it

`QuestionAgent::Gemini.fixture_key()` returns `"gemini-cli"`, but the rolling
window and its archives use the `"gemini"` slug. The fixture survey therefore
reads `agent-requests/gemini-cli/` — finds 0.40.1, finds `ask_user`, and reports
agreement. It never reads `agent-requests/gemini/` at all. Two slugs for one
agent is the blind spot; the registry claim and the evidence that would refute
it are filed under different names.

This is a structural gap, not a missing assertion: the new
`every_in_window_agent_version_resolves_to_a_question_capability` test passes
here, because Gemini's `Any` entry does resolve for every in-window version. It
resolves to a claim no in-window archive supports.

## Expected

A capability claim is grounded in an archive for a version **inside** the window
the claim covers, and the survey reads the same slug the window uses.

**Not decided.** Two readings fit the evidence and the corpus cannot separate
them, because `tools.json` is a bare tool list with no capture metadata:

1. `ask_user` was genuinely removed in a Gemini release between 0.40.1 and
   0.54.0, and the registry over-claims for the whole current window.
2. The 0.54.0 capture was taken in a mode that does not offer `ask_user`, the
   way every committed Claude archive is a `cc_entrypoint=sdk-cli` capture while
   the native-TUI path drives `cli`. An absence in a foreign-mode capture
   confirms nothing about the driven surface.

**Proposed**: capture an in-window Gemini version through the surface AH
actually drives, then either re-ground the entry on it or replace `Any` with a
`From` change point that records the removal. Separately, make
`fixture_key()` agree with the window slug, or have the survey read both, so the
contradiction cannot hide behind the naming again.

## Impact

`7542464d6` added an over-claim guard: when the registry says Supported but the
live request declares none of the family's tools, playback now refuses the turn
instead of proceeding. So a Gemini question scenario against an in-window build
will now fail **loudly** where it previously mis-ran in silence. That is the
intended direction, but it means Gemini question coverage is expected to go red
until this is decided — the failure is the pre-existing defect becoming visible,
not a regression introduced by that commit.

## Investigation

Found while reviewing the change-point capability work in `7542464d6`, which
deliberately left Gemini alone and recorded it as the next instance of the same
class. `grok` is a third, milder instance: its entry is grounded on the devshell
0.2.x build while nix tracks a 1.0.x window whose only archive is a
`session_title` capture. It resolves to the no-tool fallback, so it is not a
hole, but it has no in-window evidence.
