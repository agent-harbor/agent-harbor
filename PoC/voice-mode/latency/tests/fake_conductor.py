#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A stand-in for conductor.py in file mode, for test_brain_limit.py.

brain_bench.run_one runs `<python> conductor.py --brain URL --report-json R
--input-wav .../brain-<utt>.wav [--brain-early] ...`. This script takes the
same arguments, asks the brain the question once over its real
/v1/brain/events (as the conductor's BrainClient does: a conversation start
and the user's words, partial when --brain-early) and writes a report with the
fields brain_bench.measure and guard read: the utterance's true end of speech,
from_true_end.brain_first_note, and the request's id, times, stream, status
and note. Why it is a double: test_brain_limit.py's header.
"""

import argparse
import json
import sys
import time
import urllib.request
from pathlib import Path

QUESTIONS = {"branch": "Which branch is the platform repo on?",
             "repos": "Which repositories are in this workspace?"}


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--brain", required=True)
    ap.add_argument("--report-json", required=True)
    ap.add_argument("--input-wav", required=True)
    ap.add_argument("--brain-early", action="store_true")
    args, _ = ap.parse_known_args(argv)
    utt = Path(args.input_wav).stem.removeprefix("brain-")
    text = QUESTIONS[utt]
    eos = time.time()
    rid = "fake-conductor-1"
    sent = time.time()
    body = {"id": rid, "events": [{"type": "conversation_start"},
                                  {"type": "user", "text": text, **({"partial": True} if args.brain_early else {})}]}
    req = urllib.request.Request(args.brain + "/v1/brain/events", data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=60) as r:
        done = json.loads(r.read())
    t = time.time()
    note = done.get("note")
    stream = [{"event": "accepted", "t": sent}] + ([{"event": "note", "t": t, "note": note}] if note else []) + [
        {"event": "done", "t": t, "status": done.get("status"), "note": note}]
    report = {
        "meta": {"talker_clients_max": 1, "feed_lag_max": 0.02},
        "utterances": [{"utt": 1, "true_speech_end": eos, "transcript": text,
                        "from_true_end": {"brain_first_note": round(t - eos, 4) if note else None,
                                          "stt_result": round(sent - eos + 0.5, 4)},
                        "early": {"text": text, "confirmed": True, "superseded": False, "change": None}
                        if args.brain_early else None}],
        "brain_requests": [{"id": rid, "sent": sent, "early": args.brain_early, "amends": None, "change": None,
                            "events": body["events"], "stream": stream, "first": sent,
                            "first_note": t if note else None, "done": t, "status": done.get("status"),
                            "note": note}],
    }
    Path(args.report_json).write_text(json.dumps(report))
    print(f"brain answered {note!r} ({done.get('status')})")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
