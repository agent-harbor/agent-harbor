#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore runquota sha256sum
"""Generate the per-cluster review prompts and the per-wave ledgers.

Run it with ``python3 -I`` (stdlib only); every function is usable as a library
and raises ``PromptError`` instead of exiting. Only ``main`` talks to the
terminal.

    python3 -I make_prompts.py write --out DIR [--role-line verbatim|neutral]
    python3 -I make_prompts.py check --out DIR [--cluster NAME]
    python3 -I make_prompts.py ledgers
    python3 -I make_prompts.py sample --out DIR --to SAMPLE_DIR --cluster A --cluster B ...

What a prompt is (protocol section 4; Review-Methodology.md section 2):

1. The Role paragraph of the template, byte for byte. ``--role-line neutral``
   (decision D11, open) swaps only the words "a multi-tenant cloud platform"
   for "a software system".
2. One persona sentence from the cluster's ``persona`` field.
3. For a second-lens variant only, one more sentence (security, SRE or cost).
4. A **Material** paragraph: the delivery sentence of the format
   (``P`` packed file, ``F`` separate files, ``Z`` zip), then one line listing
   the cluster's neighboring clusters by name only, so the reviewer can name
   the owning specification when it flags an external dependency.
5. The rest of the template (the four lenses, the output format and the
   MANDATORY closing instruction), byte for byte, as one contiguous block.

The prompt is un-primed on purpose: it never says what share of findings to
expect, never mentions earlier rounds and never hints at a known defect.
``find_forbidden`` is the check for that and ``build_prompt`` refuses to
return a prompt that fails it.

Why the template is read from the platform repository on every run instead of
being copied into this file: the text is required to be verbatim, and a copy
would be a second source that can drift. The manifest records the sha256 of the
template that was read.

Output is deterministic: no timestamps, sorted keys, LF line endings, a
trailing newline on every file. The files are ``.txt`` so that no formatter
(prettier rewrites ``*...*`` to ``_..._``) ever touches the verbatim text.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import shutil
import sys
from pathlib import Path

DATA_DIR = Path(__file__).resolve().parent.parent
DEFAULT_MASTER_TABLE = DATA_DIR / "master-table.json"
DEFAULT_TEMPLATE = Path.home() / "ah/dev/platform/specs/Review-Methodology.md"
DEFAULT_LEDGER_DIR = DATA_DIR / "ledgers"

TIERS = ("A", "B")
FORMATS = ("P", "F", "Z")
# "base" is the prompt of round one; the others add one sentence for later rounds.
LENSES = ("base", "security", "sre", "cost")
MANIFEST_SCHEMA = "spec-review-prompts/1"

ROLE_PHRASE = "a multi-tenant cloud platform"
NEUTRAL_ROLE_PHRASE = "a software system"
ROLE_LINES = ("verbatim", "neutral")

# The three delivery sentences, as in protocol.md section 4. P describes the
# structure of the packed file; F and Z do not, and Z instructs an action. The
# asymmetry is accepted in the protocol.
DELIVERY = {
    "P": (
        "The material is the one attached file. It contains MANIFEST.md first, "
        "then every file listed in it, each under a ``## `<path>` `` heading; "
        "read every file listed in MANIFEST.md before answering."
    ),
    "F": (
        "The material is the attached files, one per document, including "
        "MANIFEST.md; read every file listed in MANIFEST.md before answering."
    ),
    "Z": (
        "The material is the attached archive; unpack it and read every file "
        "listed in MANIFEST.md before answering."
    ),
}

# One extra sentence each (Spec-Writing.md, "Reviewer diversity and isolation":
# the same model run with different framings, security, SRE or cost).
LENS_SENTENCES = {
    "security": (
        "Give particular weight to the viewpoint of a security reviewer: trust "
        "boundaries, a malicious actor, privilege escalation and data exposure."
    ),
    "sre": (
        "Give particular weight to the viewpoint of a site reliability "
        "engineer: failure modes, recovery, observability and operating the "
        "system under partial outage."
    ),
    "cost": (
        "Give particular weight to the viewpoint of a cost and finance "
        "reviewer: metering, quotas, spend limits and what grows with usage."
    ),
}

# Words that would prime the reviewer (protocol 3 and 4: no expected share, no
# earlier rounds, no hint of a known defect). Case-insensitive, whole prompt.
FORBIDDEN_PATTERNS = (
    r"previous round",
    r"earlier round",
    r"prior round",
    r"last round",
    r"next round",
    r"already",
    r"expect",
    r"converge",
    r"re-?review",
    r"known (defect|issue|bug|problem)",
    r"planted",
    r"\bround \d",
    r"percent|%",
)
_FORBIDDEN_RE = re.compile("|".join(FORBIDDEN_PATTERNS), re.IGNORECASE)


class PromptError(Exception):
    """Raised for any bad input or failed check; never ends the process."""


# --------------------------------------------------------------------------
# Template
# --------------------------------------------------------------------------


def read_template(path: Path = DEFAULT_TEMPLATE) -> dict:
    """Return the verbatim template blocks of Review-Methodology.md section 2.

    ``role`` is the Role paragraph; ``rest`` is everything from the lenses to
    the closing instruction as one block (blank lines inside it kept).
    ``sha256`` is the hash of the whole source file.
    """
    try:
        raw = Path(path).read_bytes()
    except OSError as err:
        raise PromptError(f"cannot read the template {path}: {err}") from err
    text = raw.decode("utf-8")
    start = text.find("## 2. The standard review-prompt template")
    if start < 0:
        raise PromptError(f"{path}: section 2 (standard review-prompt template) not found")
    quoted: list[str] = []
    started = False
    for line in text[start:].splitlines()[1:]:
        if line.startswith(">"):
            started = True
            quoted.append(line[2:] if line.startswith("> ") else line[1:])
        elif started:
            break
    block = "\n".join(quoted).strip("\n")
    parts = block.split("\n\n", 1)
    if len(parts) != 2 or not parts[0].startswith("**Role.**"):
        raise PromptError(f"{path}: the quoted template does not start with a Role paragraph")
    role, rest = parts
    if ROLE_PHRASE not in role:
        raise PromptError(f"{path}: the Role paragraph no longer says {ROLE_PHRASE!r}")
    if not rest.startswith("**Apply these four lenses") or "**MANDATORY closing instruction.**" not in rest:
        raise PromptError(f"{path}: the template lost its lenses or its closing instruction")
    return {"role": role, "rest": rest, "sha256": hashlib.sha256(raw).hexdigest()}


def role_paragraph(template: dict, role_line: str) -> str:
    """The Role paragraph for ``role_line`` (``verbatim`` or ``neutral``)."""
    if role_line == "verbatim":
        return template["role"]
    if role_line == "neutral":
        return template["role"].replace(ROLE_PHRASE, NEUTRAL_ROLE_PHRASE)
    raise PromptError(f"unknown role line {role_line!r}; use one of {ROLE_LINES}")


# --------------------------------------------------------------------------
# Clusters
# --------------------------------------------------------------------------


def load_clusters(master_table: Path = DEFAULT_MASTER_TABLE) -> tuple[list[dict], dict]:
    """Return (the tier A and B clusters in table order, the whole table)."""
    try:
        table = json.loads(Path(master_table).read_text(encoding="utf-8"))
    except (OSError, ValueError) as err:
        raise PromptError(f"cannot read {master_table}: {err}") from err
    all_clusters = table.get("clusters")
    if not isinstance(all_clusters, list):
        raise PromptError(f"{master_table}: no 'clusters' list")
    known = {c.get("name") for c in all_clusters}
    chosen = []
    for c in all_clusters:
        if c.get("tier") not in TIERS:
            continue
        for key in ("name", "persona", "wave"):
            if not isinstance(c.get(key), str) or not c[key].strip():
                raise PromptError(f"cluster {c.get('name')!r}: field {key!r} missing or empty")
        if not isinstance(c.get("seams"), list):
            raise PromptError(f"cluster {c['name']}: field 'seams' is not a list")
        for s in c["seams"]:
            if s not in known:
                raise PromptError(f"cluster {c['name']}: seam {s!r} is not a cluster of the table")
        if re.fullmatch(r"[a-z0-9][a-z0-9._-]*", c["name"]) is None:
            raise PromptError(f"cluster name {c['name']!r} is not a safe directory name")
        chosen.append(c)
    names = [c["name"] for c in chosen]
    if len(set(names)) != len(names):
        raise PromptError("duplicate cluster names in the table")
    return chosen, table


# --------------------------------------------------------------------------
# Prompts
# --------------------------------------------------------------------------


def persona_sentence(cluster: dict) -> str:
    """One persona sentence, taken from the cluster's ``persona`` field."""
    persona = " ".join(cluster["persona"].split()).rstrip(".")
    return f"Review as this kind of expert: {persona}."


def seams_line(cluster: dict) -> str:
    """The neighboring clusters by name only; empty when there are none."""
    seams = sorted(cluster["seams"])
    if not seams:
        return ""
    return (
        "Neighboring clusters, by name only, so that you can name the owning "
        "spec when you flag an external dependency: " + ", ".join(seams) + "."
    )


def find_forbidden(text: str) -> list[str]:
    """Return the priming words found in ``text`` (empty when clean)."""
    return sorted({m.group(0).lower() for m in _FORBIDDEN_RE.finditer(text)})


def build_prompt(template: dict, cluster: dict, fmt: str, lens: str = "base", role_line: str = "verbatim") -> str:
    """Return the full prompt text of one cluster in one format and lens."""
    if fmt not in FORMATS:
        raise PromptError(f"unknown format {fmt!r}; use one of {FORMATS}")
    if lens not in LENSES:
        raise PromptError(f"unknown lens {lens!r}; use one of {LENSES}")
    material = "**Material.** " + DELIVERY[fmt]
    seams = seams_line(cluster)
    if seams:
        material += " " + seams
    paragraphs = [role_paragraph(template, role_line), persona_sentence(cluster)]
    if lens != "base":
        paragraphs.append(LENS_SENTENCES[lens])
    paragraphs += [material, template["rest"]]
    text = "\n\n".join(paragraphs) + "\n"
    bad = find_forbidden(text)
    if bad:
        raise PromptError(f"cluster {cluster['name']} {fmt}/{lens}: priming words {bad} in the prompt")
    return text


def prompt_relpath(cluster: str, fmt: str, lens: str) -> str:
    """Path of a prompt below the output directory."""
    return f"{cluster}/{fmt}.txt" if lens == "base" else f"{cluster}/{fmt}.{lens}.txt"


def plan_prompts(template: dict, clusters: list[dict], role_line: str = "verbatim") -> dict[str, dict]:
    """Return {relpath: {text, cluster, format, lens}} for every prompt."""
    plan: dict[str, dict] = {}
    for c in clusters:
        for fmt in FORMATS:
            for lens in LENSES:
                rel = prompt_relpath(c["name"], fmt, lens)
                plan[rel] = {
                    "text": build_prompt(template, c, fmt, lens, role_line),
                    "cluster": c["name"],
                    "format": fmt,
                    "lens": lens,
                }
    return plan


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def build_manifest(plan: dict[str, dict], template: dict, role_line: str, master_table: Path) -> dict:
    """The manifest (sha256 per prompt file); deterministic."""
    return {
        "schema": MANIFEST_SCHEMA,
        "role_line": role_line,
        "template_sha256": template["sha256"],
        "master_table_sha256": hashlib.sha256(Path(master_table).read_bytes()).hexdigest(),
        "prompt_count": len(plan),
        "files": [
            {
                "path": rel,
                "cluster": e["cluster"],
                "format": e["format"],
                "lens": e["lens"],
                "sha256": sha256_text(e["text"]),
                "bytes": len(e["text"].encode("utf-8")),
            }
            for rel, e in sorted(plan.items())
        ],
    }


def manifest_json(manifest: dict) -> str:
    return json.dumps(manifest, indent=1, sort_keys=True, ensure_ascii=False) + "\n"


def manifest_sha256_lines(manifest: dict) -> str:
    """The same hashes in ``sha256sum -c`` format."""
    return "".join(f"{f['sha256']}  {f['path']}\n" for f in manifest["files"])


def write_prompts(out: Path, template_path: Path = DEFAULT_TEMPLATE, master_table: Path = DEFAULT_MASTER_TABLE, role_line: str = "verbatim") -> dict:
    """Write every prompt and the manifest below ``out``; return the manifest."""
    template = read_template(template_path)
    clusters, _ = load_clusters(master_table)
    plan = plan_prompts(template, clusters, role_line)
    manifest = build_manifest(plan, template, role_line, master_table)
    out = Path(out)
    for rel, e in plan.items():
        target = out / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(e["text"].encode("utf-8"))
    (out / "manifest.json").write_text(manifest_json(manifest), encoding="utf-8")
    (out / "manifest.sha256").write_text(manifest_sha256_lines(manifest), encoding="utf-8")
    return manifest


def check_prompts(out: Path, template_path: Path = DEFAULT_TEMPLATE, master_table: Path = DEFAULT_MASTER_TABLE, cluster: str | None = None) -> int:
    """Verify the files under ``out`` against a fresh generation and the
    manifest on disk; return the number of files checked. Raises on any
    difference or missing file for the cluster (or for every cluster)."""
    out = Path(out)
    try:
        on_disk = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
    except (OSError, ValueError) as err:
        raise PromptError(f"cannot read {out / 'manifest.json'}: {err}") from err
    role_line = on_disk.get("role_line")
    template = read_template(template_path)
    clusters, _ = load_clusters(master_table)
    if cluster is not None:
        clusters = [c for c in clusters if c["name"] == cluster]
        if not clusters:
            raise PromptError(f"{cluster!r} is not a tier A or B cluster")
    plan = plan_prompts(template, clusters, role_line)
    recorded = {f["path"]: f["sha256"] for f in on_disk.get("files", [])}
    for rel, e in plan.items():
        want = sha256_text(e["text"])
        if recorded.get(rel) != want:
            raise PromptError(f"{rel}: manifest hash differs from a fresh generation (template, table or role line changed?)")
        path = out / rel
        try:
            have = hashlib.sha256(path.read_bytes()).hexdigest()
        except OSError as err:
            raise PromptError(f"{rel}: cannot read: {err}") from err
        if have != want:
            raise PromptError(f"{rel}: file content differs from its manifest hash")
    return len(plan)


def copy_sample(out: Path, to: Path, clusters: list[str]) -> list[str]:
    """Copy the prompts of ``clusters`` and a manifest slice to ``to``."""
    out, to = Path(out), Path(to)
    try:
        manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
    except (OSError, ValueError) as err:
        raise PromptError(f"cannot read {out / 'manifest.json'}: {err}") from err
    wanted = set(clusters)
    files = [f for f in manifest["files"] if f["cluster"] in wanted]
    missing = wanted - {f["cluster"] for f in files}
    if missing:
        raise PromptError(f"clusters not in the manifest: {sorted(missing)}")
    for f in files:
        target = to / f["path"]
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(out / f["path"], target)
    sliced = dict(manifest, files=files, prompt_count=len(files))
    (to / "manifest.json").write_text(manifest_json(sliced), encoding="utf-8")
    (to / "manifest.sha256").write_text(manifest_sha256_lines(sliced), encoding="utf-8")
    return [f["path"] for f in files]


# --------------------------------------------------------------------------
# Ledgers
# --------------------------------------------------------------------------


def wave_slug(wave: str) -> str:
    """File-name slug of a wave name: lower case, runs of other characters to '-'."""
    slug = re.sub(r"[^a-z0-9]+", "-", wave.lower()).strip("-")
    if not slug:
        raise PromptError(f"wave name {wave!r} has no usable characters")
    return slug


ROUND_TEMPLATE = """\
    Every review round of a unit is one `**** Round <n>` entry below this
    paragraph, written by `ah spec record-round` (Spec-Writing.md, "The round
    record"). Copy this block, remove the example markers and fill in what the
    round observed. Nothing here is a verdict: the writer re-derives
    `:rounds_since_new_must_fix:` and `:convergence_verdict:` from the history.
    Raw reviewer answers go to `reviews/<cluster>/round-<n>/`, the findings
    document to `findings/<cluster>.round-<n>.findings.org`.

    #+begin_example
    **** Round 1
         :PROPERTIES:
         :reviewers: none
         :new_must_fix_count: 0
         :contradictions_introduced: 0
         :frame_challenge_open_count: 0
         :rounds_since_new_must_fix: 0
         :consolidation_passes: 0
         :convergence_verdict: none
         :checkpoint_commit: none
         :END:
    #+end_example

    - `:reviewers:` reviewers whose verdicts could be READ (by identity,
      deduplicated), `none` when there were none. An unreadable answer is left
      out.
    - `:new_must_fix_count:` genuinely new must-fix findings accepted in triage.
    - `:contradictions_introduced:` contradictions the apply step created.
    - `:frame_challenge_open_count:` open challenges of the frame-challenge
      lens; an unreadable lens counts as one.
    - `:rounds_since_new_must_fix:` derived by the writer.
    - `:consolidation_passes:` consolidation passes run in the round.
    - `:convergence_verdict:` derived by the writer; `none` until a round ran.
    - `:checkpoint_commit:` commit of the applied edits, or `none`."""


def render_ledger(wave: str, clusters: list[dict], last_updated: str) -> str:
    """Render one wave ledger (a milestones file) from the wave's clusters.

    A unit depends on its seam neighbors in the same wave, but only those
    listed EARLIER in the file: Milestones-Files.md "Dependency Validation
    Rules" item 1 allows only earlier milestones, and seams are not
    symmetric and can form cycles. Every same-wave neighbor is kept in
    ``:seam_neighbors_in_wave:`` so no edge is lost.
    """
    if not clusters:
        raise PromptError(f"wave {wave!r} has no clusters")
    ids = {c["name"]: f"M{i}" for i, c in enumerate(clusters, 1)}
    names = list(ids)
    lines = [
        "# cspell:disable",
        f"#+TITLE: Spec-Review Wave {wave} Milestones",
        "",
        "* Document",
        "  :PROPERTIES:",
        "  :next_steps: Wait for submissions to be approved, then run round 1 of the first unit with the prompts generated by make_prompts.py, using at least two independent reviewers, and record the round under that unit's Implementation Details (Rounds)",
        f"  :last_updated: {last_updated}",
        "  :current_milestone: M1",
        "  :END:",
        "",
        "* Introduction",
        "  :PROPERTIES:",
        f"  :initiative_goals: Converge the {len(clusters)} spec clusters of wave {wave} under the convergence gate of Spec-Writing.md, with at least two independent reviewers per round.",
        "  :related_specs: [[file:../../../specs/Spec-Writing.md][Spec-Writing]], [[file:../../../specs/Milestones-Files.md][Milestones-Files]], [[file:../../2026-11-25-Spec-Review-Campaign.milestones.org][Spec-Review-Campaign]]",
        "  :END:",
        "",
        f"  Refinement ledger of wave {wave}: one tracked unit per cluster, in the",
        "  order of the master table. A unit's `:status:` is `planned` until its first",
        "  round, `in_progress` while rounds run, and `completed` only when the",
        "  convergence gate holds. Generated by `tools/make_prompts.py ledgers`;",
        "  rounds are recorded under each unit, not by regenerating this file.",
        "",
        "* Milestones",
        "",
    ]
    for c in clusters:
        same_wave = [s for s in sorted(c["seams"]) if s in ids]
        earlier = [s for s in same_wave if names.index(s) < names.index(c["name"])]
        mid = ids[c["name"]]
        lines += [
            f"** {mid}: {c['name']}",
            "   :PROPERTIES:",
            "   :status: planned",
            f"   :depends_on: {' '.join(ids[s] for s in earlier)}".rstrip(),
            f"   :seam_neighbors_in_wave: {' '.join(same_wave)}".rstrip(),
            f"   :persona: {c['persona']}",
            "   :END:",
            "",
            "*** Deliverables",
            f"    - [ ] Round records for {c['name']} until the convergence gate holds",
            "    - [ ] Accepted findings filed as provisional issues in the owning repository",
            "",
            "*** Implementation Details (Rounds)",
            ROUND_TEMPLATE,
            "",
            "*** Verification",
            f"    - test_name: python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/make_prompts.py check --out <prompts-dir> --cluster {c['name']}",
            f"      description: The generated prompts of {c['name']} exist and match their manifest hashes",
            "      status: pending",
            "",
        ]
    return "\n".join(lines).rstrip("\n") + "\n"


def write_ledgers(master_table: Path = DEFAULT_MASTER_TABLE, ledger_dir: Path = DEFAULT_LEDGER_DIR, last_updated: str = "2026-11-26") -> list[Path]:
    """Write one ledger per wave that has tier A or B clusters."""
    if re.fullmatch(r"\d{4}-\d{2}-\d{2}", last_updated) is None:
        raise PromptError(f"last_updated {last_updated!r} is not YYYY-MM-DD")
    clusters, table = load_clusters(master_table)
    wave_order = [w for w in table.get("waves", []) if any(c["wave"] == w for c in clusters)]
    stray = sorted({c["wave"] for c in clusters} - set(wave_order))
    if stray:
        raise PromptError(f"clusters name waves missing from the table's wave list: {stray}")
    slugs = [wave_slug(w) for w in wave_order]
    if len(set(slugs)) != len(slugs):
        raise PromptError("two waves have the same slug")
    ledger_dir = Path(ledger_dir)
    ledger_dir.mkdir(parents=True, exist_ok=True)
    written = []
    for wave, slug in zip(wave_order, slugs):
        members = [c for c in clusters if c["wave"] == wave]
        path = ledger_dir / f"{slug}.milestones.org"
        path.write_text(render_ledger(wave, members, last_updated), encoding="utf-8")
        written.append(path)
    return written


# --------------------------------------------------------------------------
# Command line
# --------------------------------------------------------------------------


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--template", type=Path, default=DEFAULT_TEMPLATE)
    parser.add_argument("--master-table", type=Path, default=DEFAULT_MASTER_TABLE)
    sub = parser.add_subparsers(dest="command", required=True)
    w = sub.add_parser("write", help="write every prompt and the manifest")
    w.add_argument("--out", type=Path, required=True)
    w.add_argument("--role-line", choices=ROLE_LINES, default="verbatim")
    c = sub.add_parser("check", help="verify written prompts against a fresh generation")
    c.add_argument("--out", type=Path, required=True)
    c.add_argument("--cluster")
    led = sub.add_parser("ledgers", help="write the per-wave ledgers")
    led.add_argument("--ledger-dir", type=Path, default=DEFAULT_LEDGER_DIR)
    led.add_argument("--last-updated", default="2026-11-26")
    s = sub.add_parser("sample", help="copy the prompts of some clusters")
    s.add_argument("--out", type=Path, required=True)
    s.add_argument("--to", type=Path, required=True)
    s.add_argument("--cluster", action="append", required=True)
    args = parser.parse_args(argv)
    try:
        if args.command == "write":
            m = write_prompts(args.out, args.template, args.master_table, args.role_line)
            print(f"wrote {m['prompt_count']} prompts and the manifest to {args.out}")
        elif args.command == "check":
            n = check_prompts(args.out, args.template, args.master_table, args.cluster)
            print(f"ok: {n} prompts match their manifest")
        elif args.command == "ledgers":
            for p in write_ledgers(args.master_table, args.ledger_dir, args.last_updated):
                print(p)
        else:
            for rel in copy_sample(args.out, args.to, args.cluster):
                print(rel)
    except PromptError as err:
        print(f"error: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
