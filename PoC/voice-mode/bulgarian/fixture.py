#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian voice fixture: 30 Bulgarian-only sentences (B-mono), 40
Bulgarian sentences mixed with English code identifiers (B-mix, 15 of them
with a Bulgarian ending on an English word) and 10 English controls (E-ctl,
B-mix sentences in English), each with its reference text, the text `say`
speaks and its identifiers in canonical Latin spelling.

    python3 fixture.py --freeze     # render every WAV, write the manifest (once)
    python3 fixture.py --check      # the corpus on disk against the manifest
    python3 fixture.py --restore    # re-render missing WAVs, then --check

Governing text: the research ~/.local/state/voice-mgr/vuc-bulgarian-2026-11-26.md
§ 6 and the operator's decision of 2026-11-26 (Zahary Karadjov) in
vuc-first-wave-answers-2026-11-25-addendum.md, "Bulgarian and gpu-server-001".
preregistration.md in this directory is the design this module implements.

The sentences are organised as ten groups that reuse VUC-T1's ten call
briefs (../latency/vuc_t1_corpus.CALL_BRIEFS, imported, not copied): each
group has 3 B-mono, 4 B-mix and 1 E-ctl sentence, and its STT prompt is the
brief's own prompt, built the one way the conductor builds it
(vuc_t1_corpus.material_prompt).

Audio: macOS `say -v Daria -o <id>.aiff`, then
`afconvert -f WAVE -d LEI16@16000 -c 1` to a 16 kHz mono PCM16 WAV. Daria is
the stock bg_BG synthetic voice; no real person's voice is used. Nothing is
played aloud. Daria reads Latin identifiers with Bulgarian letter rules
(a pre-registered limitation). The secondary set E-ctl-Samantha speaks the
same ten English texts with the stock en_US voice Samantha, so the English
baseline is not only Daria's accent; it is not part of the 80.

`say` and `afconvert` are deterministic on one macOS build (two renders were
byte-identical on 2026-11-26), so the manifest records the macOS version
beside each WAV's sha256 (../latency/corpus_manifest.py, whose hashing and
checks are reused).

Spoken forms follow VUC-T1's convention: an identifier is said the way a
person reads it aloud (words separated, "dot" and "slash" said in English),
in Latin script. A Bulgarian ending is written after a hyphen in the
reference ("MAX_REPLAY_BATCH-а", "merge-ни") and spoken attached.

Standard library only (with the conductor's screen.py, through vuc_t1_corpus).
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
LATENCY = HERE.parent / "latency"
for _p in (LATENCY, HERE.parent / "conductor"):
    if str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

import corpus_manifest as cm  # noqa: E402
import vuc_t1_corpus as t1  # noqa: E402

SCHEMA = "voice-poc.bulgarian.fixture.v1"
MANIFEST = HERE / "corpora" / "bg-fixture-manifest.json"
WAV_DIR = Path(os.environ.get("VUC_BG_WAVS", Path.home() / "vuc-work.noindex/bg/wavs"))
WAV_DIR_NOTE = "the bg track writes only under ~/vuc-work.noindex/bg/ (its brief); VUC_BG_WAVS moves the WAVs"
AFCONVERT_ARGS = ("-f", "WAVE", "-d", "LEI16@16000", "-c", "1")
VOICE = "Daria"  # bg_BG, the only Bulgarian voice on m4 (research § 6)
CONTROL_VOICE = "Samantha"  # en_US, the secondary English baseline only

# The pre-registered counts (brief and research § 6).
COUNTS = {"mono": 30, "mix": 40, "en": 10}
INFLECTED_COUNT = 15
SECONDARY_SET = "en-samantha"

# The Bulgarian hint of the third prompt variant. It goes after the
# identifier list: faster-whisper keeps the last 223 prompt tokens
# (get_prompt in
# https://github.com/SYSTRAN/faster-whisper/blob/master/faster_whisper/transcribe.py),
# so a hint in front could be cut, and the text nearest the audio weighs most.
BG_HINT = "Говорим на български, а имената от кода пишем на латиница."
PROMPTS = ("none", "ids", "ids+bg")

# Each group: the VUC-T1 call brief it reuses, then its sentences as
# (id, set, reference, spoken, identifiers, inflected). `identifiers` are the
# canonical Latin forms recall looks for; `inflected` are the English words
# written with a Bulgarian ending, as written in the reference.
GROUPS = [
    ("ledger-sync", [
        ("bm01", "mono", "Пусни тестовете отново и ми кажи кои паднаха.", None, [], []),
        ("bm02", "mono", "Сесията чака решението ти от сутринта.", None, [], []),
        ("bm03", "mono", "Не променяй нищо, докато не прегледам грешката.", None, [], []),
        ("mx01", "mix", "Избери втория вариант и остави LedgerWriter еднонишков.",
         "Избери втория вариант и остави Ledger Writer еднонишков.", ["LedgerWriter"], []),
        ("mx02", "mix", "Първо пусни пак test_ledger_replay_after_crash.",
         "Първо пусни пак test ledger replay after crash.", ["test_ledger_replay_after_crash"], []),
        ("mx03", "mix", "Не вдигай MAX_REPLAY_BATCH-а още.",
         "Не вдигай max replay batch-а още.", ["MAX_REPLAY_BATCH"], ["MAX_REPLAY_BATCH-а"]),
        ("mx04", "mix", "Push-ни fix/ledger-sync-retry, когато мине.",
         "Push-ни fix slash ledger sync retry, когато мине.", ["fix/ledger-sync-retry"], ["Push-ни"]),
        ("en01", "en", "Pick the second option and keep LedgerWriter single-threaded.",
         "Pick the second option and keep Ledger Writer single threaded.", ["LedgerWriter"], []),
    ]),
    ("webui-e2e", [
        ("bm04", "mono", "Тестът пада понякога, но не винаги.", None, [], []),
        ("bm05", "mono", "Изглежда, че връзката се прекъсва твърде рано.", None, [], []),
        ("bm06", "mono", "Искам да видя целия изход от последното пускане.", None, [], []),
        ("mx05", "mix", "Не добавяй PLAYWRIGHT_RETRIES, оправи waitForReadBack.",
         "Не добавяй playwright retries, оправи wait for read back.", ["PLAYWRIGHT_RETRIES", "waitForReadBack"], []),
        ("mx06", "mix", "Само voice-panel.spec.ts ли се проваля?",
         "Само voice panel dot spec dot ts ли се проваля?", ["voice-panel.spec.ts"], []),
        ("mx07", "mix", "Провери дали useVoiceSession-ът се свързва два пъти.",
         "Провери дали use Voice Session-ът се свързва два пъти.", ["useVoiceSession"], ["useVoiceSession-ът"]),
        ("mx08", "mix", "Rerun-ни webui-playwright на agents.",
         "Rerun-ни webui playwright на agents.", ["webui-playwright", "agents"], ["Rerun-ни"]),
        ("en02", "en", "Don't add PLAYWRIGHT_RETRIES, fix waitForReadBack.",
         "Don't add playwright retries, fix wait for read back.", ["PLAYWRIGHT_RETRIES", "waitForReadBack"], []),
    ]),
    ("disk-guard", [
        ("bm07", "mono", "Дискът почти се напълни, изчисти старите файлове.", None, [], []),
        ("bm08", "mono", "Колко свободно място остана на външния диск?", None, [], []),
        ("bm09", "mono", "Спри компилацията, докато не освободим място.", None, [], []),
        ("mx09", "mix", "Пусни cargo clean само за ah-cli.", "Пусни cargo clean само за ah cli.", ["ah-cli"], []),
        ("mx10", "mix", "Насочи CARGO_TARGET_DIR към външния диск.",
         "Насочи cargo target dir към външния диск.", ["CARGO_TARGET_DIR"], []),
        ("mx11", "mix", "Остави CARGO_MIN_FREE_GIB-а както е.",
         "Остави cargo min free gib-а както е.", ["CARGO_MIN_FREE_GIB"], ["CARGO_MIN_FREE_GIB-а"]),
        ("mx12", "mix", "Блокира ли guard-ът и voice-campaign?",
         "Блокира ли guard-ът и voice campaign?", ["voice-campaign"], ["guard-ът"]),
        ("en03", "en", "Point CARGO_TARGET_DIR at the external disk.",
         "Point cargo target dir at the external disk.", ["CARGO_TARGET_DIR"], []),
    ]),
    ("landing-queue", [
        ("bm10", "mono", "Опашката за сливане пак е спряла.", None, [], []),
        ("bm11", "mono", "Изчакай всички проверки да минат, преди да сливаш.", None, [], []),
        ("bm12", "mono", "Кой е последният зелен резултат от днес?", None, [], []),
        ("mx13", "mix", "Защо lint-specs е червен?", "Защо lint specs е червен?", ["lint-specs"], []),
        ("mx14", "mix", "Изчакай nix-flake-check, преди да сливаш.",
         "Изчакай nix flake check, преди да сливаш.", ["nix-flake-check"], []),
        ("mx15", "mix", "Merge-ни dev в клона и пусни отново prek-all.",
         "Merge-ни dev в клона и пусни отново prek all.", ["dev", "prek-all"], ["Merge-ни"]),
        ("mx16", "mix", "Счупената котва е в specs/Voice-Channel.md, commit-ни поправката.",
         "Счупената котва е в specs slash Voice Channel dot md, commit-ни поправката.",
         ["specs/Voice-Channel.md"], ["commit-ни"]),
        ("en04", "en", "Why is lint-specs red?", "Why is lint specs red?", ["lint-specs"], []),
    ]),
    ("talker-oom", [
        ("bm13", "mono", "Гласовият модел остана без памет два пъти тази нощ.", None, [], []),
        ("bm14", "mono", "Намали контекста и опитай пак.", None, [], []),
        ("bm15", "mono", "Не рестартирай нищо, докато не погледна логовете.", None, [], []),
        ("mx17", "mix", "Намали MAX_CONTEXT_TOKENS наполовина.",
         "Намали max context tokens наполовина.", ["MAX_CONTEXT_TOKENS"], []),
        ("mx18", "mix", "Остави oom_recovery включен и записвай повторенията.",
         "Остави oom recovery включен и записвай повторенията.", ["oom_recovery"], []),
        ("mx19", "mix", "Дали chunked_generate-ът се срина?",
         "Дали chunked generate-ът се срина?", ["chunked_generate"], ["chunked_generate-ът"]),
        ("mx20", "mix", "Не рестартирай voice-talker-а, докато не погледна.",
         "Не рестартирай voice talker-а, докато не погледна.", ["voice-talker"], ["voice-talker-а"]),
        ("en05", "en", "Keep oom_recovery on and log the replays.",
         "Keep oom recovery on and log the replays.", ["oom_recovery"], []),
    ]),
    ("spec-review", [
        ("bm16", "mono", "Прочети спецификацията и ми кажи какво липсва.", None, [], []),
        ("bm17", "mono", "Третият въпрос още е отворен.", None, [], []),
        ("bm18", "mono", "Да го обсъдим утре сутринта.", None, [], []),
        ("mx21", "mix", "Засега остави end_silence_ms без промяна.",
         "Засега остави end silence ms без промяна.", ["end_silence_ms"], []),
        ("mx22", "mix", "Добави „давай“ към confirm_words.", "Добави давай към confirm words.", ["confirm_words"], []),
        ("mx23", "mix", "Изключи low_confidence_asks по време на разговор.",
         "Изключи low confidence asks по време на разговор.", ["low_confidence_asks"], []),
        ("mx24", "mix", "Link-ни Voice-Read-Back.md от плана.",
         "Link-ни Voice Read Back dot md от плана.", ["Voice-Read-Back.md"], ["Link-ни"]),
        ("en06", "en", "Turn low_confidence_asks off during a call.",
         "Turn low confidence asks off during a call.", ["low_confidence_asks"], []),
    ]),
    ("runner-fleet", [
        ("bm19", "mono", "Задачата чака в опашката вече почти час.", None, [], []),
        ("bm20", "mono", "Откажи я, ако не тръгне скоро.", None, [], []),
        ("bm21", "mono", "Провери дали някой друг заема машината.", None, [], []),
        ("mx25", "mix", "Спри windows-build на nixos-ci-bare-004.",
         "Спри windows build на nixos ci bare 004.", ["windows-build", "nixos-ci-bare-004"], []),
        ("mx26", "mix", "RunQuota-та ли държи слота?", "Run Quota-та ли държи слота?", ["RunQuota"], ["RunQuota-та"]),
        ("mx27", "mix", "Премести задачата на macos-arm64, ако чака.",
         "Премести задачата на macos arm64, ако чака.", ["macos-arm64"], []),
        ("mx28", "mix", "Първо прочети Ephemeral-Runner-Fleet.runbook.md.",
         "Първо прочети Ephemeral Runner Fleet dot runbook dot md.", ["Ephemeral-Runner-Fleet.runbook.md"], []),
        ("en07", "en", "Move the job to macos-arm64 if it waits.",
         "Move the job to macos arm64 if it waits.", ["macos-arm64"], []),
    ]),
    ("release", [
        ("bm22", "mono", "Изданието е готово освен една проверка.", None, [], []),
        ("bm23", "mono", "Не пускай нищо публично, преди да съм потвърдил.", None, [], []),
        ("bm24", "mono", "Кой отговаря за подписването на пакетите?", None, [], []),
        ("mx29", "mix", "Сложи таг v0.9.3 след проверката.", "Сложи таг v0.9.3 след проверката.", ["v0.9.3"], []),
        ("mx30", "mix", "Има ли ah-linux-arm64.tar.gz двоичния файл за release-channel?",
         "Има ли ah linux arm64 dot tar dot gz двоичния файл за release channel?",
         ["ah-linux-arm64.tar.gz", "release-channel"], []),
        ("mx31", "mix", "Edit-ни release.yml да изисква arm64.",
         "Edit-ни release dot yml да изисква arm64.", ["release.yml"], ["Edit-ни"]),
        ("mx32", "mix", "Кой поддържа publish_linux_tarballs?",
         "Кой поддържа publish linux tarballs?", ["publish_linux_tarballs"], []),
        ("en08", "en", "Who maintains publish_linux_tarballs?",
         "Who maintains publish linux tarballs?", ["publish_linux_tarballs"], []),
    ]),
    ("semantic-index", [
        ("bm25", "mono", "Преизграждането на индекса отнема твърде много време.", None, [], []),
        ("bm26", "mono", "Нека го правим само при сливане, а не при всяко подаване.", None, [], []),
        ("bm27", "mono", "Запази старото поведение като резервен вариант.", None, [], []),
        ("mx33", "mix", "Пускай rebuild_vocabulary само при сливане.",
         "Пускай rebuild vocabulary само при сливане.", ["rebuild_vocabulary"], []),
        ("mx34", "mix", "Запази BM25 като резерва, когато липсва sqlite-vec.",
         "Запази BM25 като резерва, когато липсва sqlite vec.", ["BM25", "sqlite-vec"], []),
        ("mx35", "mix", "Включва ли ah-semantic-index-ът FTS5?",
         "Включва ли ah semantic index-ът FTS5?", ["ah-semantic-index", "FTS5"], ["ah-semantic-index-ът"]),
        ("mx36", "mix", "Сложи таблицата с речника в index.sqlite.",
         "Сложи таблицата с речника в index dot sqlite.", ["index.sqlite"], []),
        ("en09", "en", "Run rebuild_vocabulary only on merge.",
         "Run rebuild vocabulary only on merge.", ["rebuild_vocabulary"], []),
    ]),
    ("acp-bridge", [
        ("bm28", "mono", "Мостът губи част от съобщенията.", None, [], []),
        ("bm29", "mono", "Препращай ги, вместо да ги пренебрегваш.", None, [], []),
        ("bm30", "mono", "Отвори файла там, където започва ръкостискането.", None, [], []),
        ("mx37", "mix", "Препращай session/update към AcpSession.",
         "Препращай session slash update към Acp Session.", ["session/update", "AcpSession"], []),
        ("mx38", "mix", "Губи ли ah-acp-bridge tool_call_update?",
         "Губи ли ah acp bridge tool call update?", ["ah-acp-bridge", "tool_call_update"], []),
        ("mx39", "mix", "Остави AcpBridgeConfig по подразбиране.",
         "Остави Acp Bridge Config по подразбиране.", ["AcpBridgeConfig"], []),
        ("mx40", "mix", "Отвори acp_bridge.rs-а при ръкостискането.",
         "Отвори acp bridge dot rs-а при ръкостискането.", ["acp_bridge.rs"], ["acp_bridge.rs-а"]),
        ("en10", "en", "Keep the AcpBridgeConfig default.", "Keep the Acp Bridge Config default.", ["AcpBridgeConfig"], []),
    ]),
]


def brief_material(name: str) -> list[str]:
    """The VUC-T1 call brief's material lines, by name."""
    for b in t1.CALL_BRIEFS:
        if b["name"] == name:
            return list(b["material"])
    raise KeyError(f"no VUC-T1 call brief named {name!r}")


def group_prompts(name: str) -> dict:
    """The three pre-registered prompt variants for a group."""
    ids = t1.material_prompt(brief_material(name))
    return {"none": None, "ids": ids, "ids+bg": f"{ids}. {BG_HINT}" if ids else BG_HINT}


def items() -> list[dict]:
    """Every fixture item in order (80), then the secondary E-ctl-Samantha set (10)."""
    out, secondary = [], []
    for g, rows in GROUPS:
        for uid, kind, ref, spoken, ids, inflected in rows:
            it = {"id": uid, "set": kind, "group": g, "voice": VOICE, "ref": ref,
                  "spoken": spoken if spoken is not None else ref, "identifiers": list(ids), "inflected": list(inflected)}
            out.append(it)
            if kind == "en":
                secondary.append({**it, "id": uid.replace("en", "es", 1), "set": SECONDARY_SET, "voice": CONTROL_VOICE})
    return out + secondary


def prompt_table() -> dict:
    return {g: {"material": brief_material(g), "prompts": group_prompts(g)} for g, _ in GROUPS}


def structure_problems(its: list[dict]) -> list[str]:
    """The pre-registered shape: counts per set, 15 inflected B-mix, 1-3
    identifiers per B-mix sentence, no Latin letter in B-mono, unique ids,
    and each identifier and inflected word present in its reference."""
    problems = []
    for kind, n in COUNTS.items():
        got = sum(1 for i in its if i["set"] == kind)
        if got != n:
            problems.append(f"{kind}: {got} sentences, pre-registered {n}")
    infl = sum(1 for i in its if i["set"] == "mix" and i["inflected"])
    if infl != INFLECTED_COUNT:
        problems.append(f"{infl} B-mix sentences carry a Bulgarian ending, pre-registered {INFLECTED_COUNT}")
    ids = [i["id"] for i in its]
    if len(set(ids)) != len(ids):
        problems.append("duplicate item ids")
    for i in its:
        if i["set"] == "mix" and not 1 <= len(i["identifiers"]) <= 3:
            problems.append(f"{i['id']}: {len(i['identifiers'])} identifiers, pre-registered 1-3")
        if i["set"] == "mono" and any("a" <= c.lower() <= "z" for c in i["ref"] + i["spoken"]):
            problems.append(f"{i['id']}: a B-mono sentence contains a Latin letter")
        for w in i["identifiers"] + i["inflected"]:
            if w not in i["ref"]:
                problems.append(f"{i['id']}: {w!r} is not in its reference")
    return problems


def render(path: Path, voice: str, text: str) -> None:
    """`say -o` to AIFF, then afconvert to 16 kHz mono PCM16 WAV. Never to the speakers."""
    path.parent.mkdir(parents=True, exist_ok=True)
    aiff = path.with_suffix(".tmp.aiff")
    tmp = path.with_suffix(".tmp.wav")
    try:
        subprocess.run(["say", "-v", voice, "-o", str(aiff), text], check=True)
        subprocess.run(["afconvert", *AFCONVERT_ARGS, str(aiff), str(tmp)], check=True)
        tmp.replace(path)
    finally:
        aiff.unlink(missing_ok=True)
        tmp.unlink(missing_ok=True)


def generate(its: list[dict], wav_dir: Path, regenerate: bool = False) -> list[dict]:
    out = []
    for it in its:
        p = wav_dir / cm.wav_name(it)
        if regenerate or not p.exists():
            render(p, it["voice"], it["spoken"])
        out.append({**it, "wav": p.name, "sha256": cm.sha256_of(p), "bytes": p.stat().st_size,
                    "audio_secs": cm.audio_secs(p)})
    return out


def build_manifest(wav_dir: Path) -> dict:
    entries = generate(items(), wav_dir)
    return {"schema": SCHEMA, "macos": cm.macos_version(), "render": ["say -v <voice> -o <id>.aiff <spoken>",
            "afconvert " + " ".join(AFCONVERT_ARGS) + " <id>.aiff <id>-<voice>.wav"],
            "wav_dir": str(wav_dir), "wav_dir_note": WAV_DIR_NOTE, "counts": COUNTS,
            "inflected_count": INFLECTED_COUNT, "secondary_set": SECONDARY_SET, "bg_hint": BG_HINT,
            "groups": prompt_table(), "count": len(entries), "corpus_sha256": cm.corpus_sha256(entries),
            "items": entries}


def check(manifest_path: Path = MANIFEST, wav_dir: Path | None = None) -> list[str]:
    """Why the corpus (code and WAVs) is not the committed manifest's."""
    manifest = cm.load_manifest(manifest_path)
    wav_dir = Path(wav_dir or manifest.get("wav_dir") or WAV_DIR)
    problems = structure_problems(items())
    problems += cm.text_problems(manifest, items(), SCHEMA)
    if manifest.get("groups") != prompt_table():
        problems.append("the manifest's group prompts are not the code's")
    if manifest.get("macos") != cm.macos_version():
        problems.append(f"manifest rendered on macOS {manifest.get('macos')}, this is {cm.macos_version()}")
    problems += cm.wav_problems(manifest, wav_dir)
    return problems


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--freeze", action="store_true")
    g.add_argument("--check", action="store_true")
    g.add_argument("--restore", action="store_true")
    ap.add_argument("--wav-dir", default=str(WAV_DIR))
    a = ap.parse_args(argv)
    if a.freeze:
        problems = structure_problems(items())
        if problems:
            print("\n".join(problems), file=sys.stderr)
            return 1
        cm.write_manifest(build_manifest(Path(a.wav_dir)), MANIFEST)
        print(f"wrote {MANIFEST}")
        return 0
    if a.restore:
        manifest = cm.load_manifest(MANIFEST)
        by = {e["id"]: e for e in manifest["items"]}
        for it in items():
            p = Path(a.wav_dir) / cm.wav_name(it)
            if not p.exists():
                render(p, it["voice"], it["spoken"])
                print(f"restored {p.name} ({'matches' if cm.sha256_of(p) == by[it['id']]['sha256'] else 'DIFFERS'})")
    problems = check(wav_dir=Path(a.wav_dir))
    print("\n".join(problems) if problems else "corpus matches the manifest")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
