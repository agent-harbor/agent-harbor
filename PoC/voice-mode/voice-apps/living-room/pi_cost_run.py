#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P1 cost run on the living-room Pi (approved by the operator, 2026-11-29).

Each candidate processes the same first 60 s of the frozen corpus's neutral set
U (say -o, 16 kHz mono; u10.wav holds its first 603 s) from a file: no microphone, no sound, nothing installed. CPU cost
is the child's user+sys seconds per audio second, i.e. the share of one core
the candidate would need in real time. Every run is niced to 19 so Kodi keeps
priority, and the run stops if Kodi starts playing anything.
"""
import json, os, resource, socket, subprocess, sys, time, threading
HERE = os.path.dirname(os.path.abspath(__file__))
import wave
# The first full run showed one candidate needing more than a core for the whole
# 603 s, so each candidate now gets the corpus's first 60 s, to stay near the
# approved 10 minutes.
SLICE = "u60.wav"
with wave.open(os.path.join(HERE, "u10.wav")) as r, wave.open(os.path.join(HERE, SLICE), "wb") as w:
    w.setparams(r.getparams()); w.writeframes(r.readframes(60 * r.getframerate()))
AUDIO_SECS = 60.0

def kodi_players():
    try:
        with socket.create_connection(("127.0.0.1", 9090), timeout=3) as s:
            s.sendall(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "Player.GetActivePlayers"}).encode())
            return json.loads(s.recv(65536).decode()).get("result")
    except Exception as e:
        return f"error {type(e).__name__}"

def proc_cpu(name):
    """Total jiffies of processes whose comm starts with name (for Kodi's own load)."""
    t = 0
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            st = open(f"/proc/{pid}/stat").read()
            comm = st[st.index("(")+1:st.rindex(")")]
            if comm.startswith(name):
                f = st[st.rindex(")")+2:].split(); t += int(f[11]) + int(f[12])
        except Exception: pass
    return t

def run(label, argv):
    if kodi_players() not in ([],):
        return {"label": label, "skipped": f"kodi players: {kodi_players()}"}
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    k0, l0, t0 = proc_cpu("kodi"), os.getloadavg(), time.time()
    p = subprocess.Popen(["nice", "-n", "19"] + argv, cwd=HERE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    stop = {"why": None}
    def watch():
        while p.poll() is None:
            pl = kodi_players()
            if pl not in ([],) and not str(pl).startswith("error"):
                stop["why"] = f"kodi started playing: {pl}"; p.terminate(); return
            time.sleep(5)
    threading.Thread(target=watch, daemon=True).start()
    out = p.communicate()[0].decode("utf-8", "replace")
    wall = time.time() - t0
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    cpu = (after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime)
    hz = os.sysconf("SC_CLK_TCK")
    return {"label": label, "rc": p.returncode, "stopped": stop["why"], "wall_s": round(wall, 1),
            "cpu_s": round(cpu, 1), "pct_of_one_core_realtime": round(100 * cpu / AUDIO_SECS, 1),
            "max_rss_mb": round(after.ru_maxrss / 1024, 1),
            "kodi_pct_of_one_core_during": round(100 * (proc_cpu("kodi") - k0) / hz / wall, 1),
            "load_before": l0, "hits": out.count("PANSION"),
            "tail": out.strip().splitlines()[-2:]}

kws = ["--tokens=kws/tokens.txt", "--decoder=kws/decoder-epoch-13-avg-2-chunk-16-left-64.onnx",
       "--keywords-file=keywords.txt", "--num-threads=1", "--provider=cpu"]
# The prebuilt armv7 binaries need glibc 2.34; the Pi has 2.31. Debian 12's
# libc6 (2.36-9+deb12u14, armhf) is carried in ./glibc and used through its own
# loader, so nothing on the Pi's system is touched.
LD = ["./glibc/ld-linux-armhf.so.3", "--library-path", "./glibc"]
# The 2026-11-29 runs: the int8 and fp32 spotters with --num-threads=1 (run 2),
# then the list below (run 3); results/pi2-cost-2026-11-29.json holds both.
cands = [
  ("C1 KWS zh-en 3M int8, 2 threads", [*LD, "./sherpa-onnx-keyword-spotter", *kws[:3], "--num-threads=2", "--provider=cpu",
     "--encoder=kws/encoder-epoch-13-avg-2-chunk-16-left-64.int8.onnx",
     "--joiner=kws/joiner-epoch-13-avg-2-chunk-16-left-64.int8.onnx", SLICE]),
  ("VAD Silero (the endpoint half of C2-C4)", [*LD, "./sherpa-onnx-vad",
     "--silero-vad-model=silero_vad.onnx", SLICE, "vad-out.wav"]),
]
info = {"model": open("/proc/device-tree/model").read().strip("\x00"), "kodi_players_at_start": kodi_players(),
        "meminfo_avail_mb": int([l for l in open("/proc/meminfo") if l.startswith("MemAvailable")][0].split()[1]) // 1024}
res = [run(l, a) for l, a in cands]
print(json.dumps({"info": info, "results": res}, ensure_ascii=False, indent=1))
