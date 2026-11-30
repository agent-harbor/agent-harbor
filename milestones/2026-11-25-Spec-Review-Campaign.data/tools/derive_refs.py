# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:disable
# Derives each repository's mainline ref from its fragment/profile (see experiment/refs-derivation.md).
# Copied from the working scratch script that produced experiment/refs-mainline-v2.json; run with python3 -I.
import json, sys, tomllib, os
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))  # build_master_table lives beside this file
import build_master_table as b
H = Path.home()
prof_ah = tomllib.loads((H/"ah/dev/repro-workspace.toml").read_text()).get("profiles", {})
prof_m = tomllib.loads((H/"m/dev/repro-workspace.toml").read_text()).get("profiles", {})
none40 = json.load(open(sys.argv[1]))
# checkout -> (fragment path relative to home, profiles, fragment-name note)
def frag_for(co):
    name = os.path.basename(co)
    renamed = {"grip-specs": "grip-pm", "turing-db-specs": "turing-db-pm", "vivafolio-specs": "vivafolio-pm", "vm-harness": "gosti"}
    fn = renamed.get(name, name)
    if co.startswith("~/ah/dev/"):
        return H/"ah/dev/repos"/f"{fn}.toml", prof_ah, fn
    if co.startswith("~/m/"):
        return H/"m/dev/repos"/f"{fn}.toml", prof_m, fn
    return None, {}, fn
SOLE = {"~/blocksense/BlocksenseOS", "~/blocksense/block-explorer", "~/blocksense/blocksense-oracle-runtime"}
UNRES = {"~/blocksense/blocksense-specs"}
out = []
for co in none40:
    root = Path(co.replace("~", str(H), 1))
    rec = {"checkout": co}
    r = b._git_in(root, "remote", "get-url", "origin"); rec["origin_url"] = r.stdout.decode().strip()
    fp, profs, fn = frag_for(co)
    rec["fragment"] = None
    branch, why = None, ""
    if fp is not None and fp.exists():
        frag = tomllib.loads(fp.read_text())
        branch, why = b.fragment_mainline(frag, profs)
        rec["fragment"] = str(fp).replace(str(H), "~") + (f" (as {fn})" if fn != os.path.basename(co) else "")
        rec["fragment_url_prefix"] = frag["repo"].get("url_prefix") or frag["repo"].get("remote")
        rec["fragment_path"] = frag["repo"].get("path")
    if co in SOLE:
        branch, why = "main", "no fragment; sole trunk-like branch (inferred)"
    if co in UNRES:
        rec.update(status="unresolved", reason="no fragment; candidates origin/main (has spec/content, 15 files), origin/dev (no spec/content); checked-out branch spec has gone upstream"); out.append(rec); continue
    if not branch:
        rec.update(status="unresolved", reason=why); out.append(rec); continue
    rec["branch"], rec["evidence"] = branch, why
    rec["remote"] = "origin"
    ens = b.ensure_remote_branch(root, "origin", branch, fetch=True)
    rec["ensure"] = ens
    if not ens["present"]:
        rec.update(status="unresolved", reason=ens["error"]); out.append(rec); continue
    rec["describe"] = b.describe_mainline(root, "origin", branch)
    oh = rec["describe"]["origin_head"]
    if oh and oh != f"origin/{branch}":
        r1 = b._git_in(root, "rev-parse", "--verify", "-q", f"refs/remotes/{oh}")
        if r1.returncode == 0:
            ah = b._git_in(root, "rev-list", "--count", f"refs/remotes/origin/{branch}..refs/remotes/{oh}").stdout.decode().strip()
            bh = b._git_in(root, "rev-list", "--count", f"refs/remotes/{oh}..refs/remotes/origin/{branch}").stdout.decode().strip()
            hv = {"origin_head": oh, "origin_head_only": int(ah), "mainline_only": int(bh)}
            if int(ah):
                ch = b._git_in(root, "cherry", f"origin/{branch}", oh).stdout.decode().split("\n")
                hv["unique_commits"] = sum(1 for l in ch if l.startswith("+"))
                files = b._git_in(root, "diff", "--name-only", f"origin/{branch}...{oh}").stdout.decode().split()
                hv["files_changed"] = len(files)
                hv["docs_changed"] = sum(1 for f in files if f.lower().endswith((".md", ".org", ".mdx", ".rst", ".txt")))
                hv["sample"] = files[:5]
            rec["head_vs_mainline"] = hv
        else:
            rec["head_vs_mainline"] = {"origin_head": oh, "not_tracked": True}
    hv = rec.get("head_vs_mainline") or {}
    if hv.get("unique_commits") and hv.get("docs_changed"):
        rec.update(status="unresolved", reason=f"declared mainline origin/{branch} lacks {hv['unique_commits']} commit(s) that the default branch {hv['origin_head']} has ({hv['files_changed']} files, {hv['docs_changed']} docs); either could be the intended content")
        out.append(rec); continue
    rec["status"] = "resolved"
    rec["unpushed"] = b.unpushed_commits(root)
    out.append(rec)
json.dump(out, open(sys.argv[2], "w"), indent=1)
print(len(out), sum(r["status"]=="resolved" for r in out))
