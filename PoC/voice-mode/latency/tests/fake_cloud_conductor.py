#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A stand-in for conductor.py on a cloud talker, for test_cloud_talker.py.

bench.run_one runs `<python> conductor.py --talker gemini ... --report-json R
--input-wav ...` in the conductor's directory, with the Gemini key in the
environment. This script takes the same arguments and writes the report a
Gemini Live run produces: the stages from the true end of speech, without
`talker_committed` (Gemini Live acknowledges no commit), the talker's name in
`meta.talker` and no client count. It also records what it was given (its
argv and whether the key was in its environment, never the key) so the test
can check how the bench called it. Why it is a double: test_cloud_talker.py's
header.

FAKE_CLOUD_CONDUCTOR=quota makes it fail the way the conductor fails when
Gemini Live refuses the session for quota (talker connect, exit 1);
FAKE_CLOUD_CONDUCTOR=no-created leaves out `talker_response_created`, a stage
Gemini Live does have, so the checker must miss it.
"""

import argparse
import json
import os
import sys
from pathlib import Path


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--talker", required=True)
    ap.add_argument("--report-json", required=True)
    ap.add_argument("--input-wav", action="append", default=[])
    args, _ = ap.parse_known_args(argv)
    seen = {"argv": argv, "key_in_env": bool(os.environ.get("GEMINI_API_KEY"))}
    if os.environ.get("FAKE_CLOUD_CONDUCTOR") == "quota":
        print("talker gemini:gemini-live-fake: Gemini Live closed: received 1011 (internal error) "
              "You exceeded your current quota (RESOURCE_EXHAUSTED)", flush=True)
        Path(args.report_json).write_text(json.dumps({"meta": {"fake_seen": seen}, "utterances": [],
                                                      "events": []}))
        return 1
    n = len(args.input_wav)
    fte = {"vad_pause": 0.21, "turn_complete": 0.45, "commit_sent": 0.46, "talker_response_created": 0.9,
           "talker_first_audible_audio": 0.95, "audible_playback": 1.1, "stt_result": 0.6}
    if os.environ.get("FAKE_CLOUD_CONDUCTOR") == "no-created":
        del fte["talker_response_created"]
    report = {
        "meta": {"talker": "gemini:gemini-live-fake", "talker_clients_max": None, "feed_lag_max": 0.03,
                 "prefill_echo": None, "fake_seen": seen},
        "utterances": [{"utt": i + 1, "from_true_end": dict(fte), "from_true_start": {}, "talker_timing": [],
                        "partials": []} for i in range(n)],
        "events": [],
    }
    Path(args.report_json).write_text(json.dumps(report))
    print(f"talker {args.talker} connected; {n} utterance(s)", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
