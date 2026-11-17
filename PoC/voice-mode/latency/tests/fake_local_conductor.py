#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A stand-in for conductor.py on the local talker, for test_local_talker.py.

bench.run_one runs `<python> conductor.py --talker ws://127.0.0.1:8770 ...
--report-json R --input-wav ...` in the conductor's directory. This script
takes the same arguments and writes the report a local-talker run produces:
every stage from the true end of speech (the local talker acknowledges the
commit, as the gpu one does), the talker's URL in `meta.talker`, and its
client count (one: the conductor). It records the argv it was given, so the
test can check how the bench called it. Why it is a double:
test_local_talker.py's header.
"""

import argparse
import json
import sys
from pathlib import Path


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--talker", required=True)
    ap.add_argument("--report-json", required=True)
    ap.add_argument("--input-wav", action="append", default=[])
    args, _ = ap.parse_known_args(argv)
    n = len(args.input_wav)
    fte = {"vad_pause": 0.21, "turn_complete": 0.33, "commit_sent": 0.33, "talker_committed": 0.35,
           "talker_response_created": 0.35, "talker_first_audio_chunk": 0.9, "talker_first_audible_audio": 0.95,
           "audible_playback": 1.05, "stt_result": 0.6}
    report = {
        "meta": {"talker": args.talker, "talker_clients_max": 1, "feed_lag_max": 0.04, "prefill_echo": "commit",
                 "fake_seen": {"argv": argv}},
        "utterances": [{"utt": i + 1, "from_true_end": dict(fte), "from_true_start": {},
                        "talker_timing": [{"timing": "first_audio", "secs": 0.55}], "partials": []}
                       for i in range(n)],
        "events": [],
    }
    Path(args.report_json).write_text(json.dumps(report))
    print(f"talker {args.talker} connected; {n} utterance(s)", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
