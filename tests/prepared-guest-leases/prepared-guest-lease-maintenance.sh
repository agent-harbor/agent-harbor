#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_NAME=$(basename "$0")

if ! command -v python3 >/dev/null 2>&1; then
  printf '%s: missing required command: python3\n' "$SCRIPT_NAME" >&2
  exit 2
fi

exec python3 - "$SCRIPT_NAME" "$@" <<'PY'
import argparse
import datetime as dt
import fcntl
import json
import os
import re
import sys
from pathlib import Path


def now_utc():
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def safe_name(value):
    return re.sub(r"[^A-Za-z0-9_.-]", "_", value)


def load_json(path):
    with open(path, "r", encoding="utf-8") as f:
        return json.load(f)


def write_json_atomic(path, payload):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f"{path.name}.tmp.{os.getpid()}")
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(payload, f, indent=2, sort_keys=True)
        f.write("\n")
    os.replace(tmp, path)


def read_json_state(path):
    try:
        return load_json(path), None
    except Exception as err:  # noqa: BLE001 - operator summary must preserve parse failures.
        return None, str(err)


def normalize_pool(pool_path):
    pool = load_json(pool_path)
    if isinstance(pool, dict):
        guests = pool.get("guests")
    else:
        guests = pool
    if not isinstance(guests, list):
        raise SystemExit("pool JSON must be a list or an object with a guests list")

    records = []
    for record in guests:
        if not isinstance(record, dict):
            raise SystemExit("guest records must be JSON objects")
        guest_id = record.get("guest_id") or record.get("id")
        base_artifact_id = record.get("base_artifact_id")
        if not guest_id or not base_artifact_id:
            raise SystemExit("each guest record must have guest_id and base_artifact_id")
        labels = record.get("labels", {})
        if not isinstance(labels, dict):
            raise SystemExit(f"guest {guest_id} labels must be an object")
        normalized = {
            "guest_id": str(guest_id),
            "safe_guest_id": safe_name(str(guest_id)),
            "base_artifact_id": str(base_artifact_id),
            "resource_id": str(record.get("resource_id") or guest_id),
            "labels": {str(key): str(value) for key, value in labels.items()},
            "quarantined": bool(record.get("quarantined")),
        }
        records.append(normalized)
    records.sort(key=lambda item: item["guest_id"])
    return records


def probe_lock(lock_path):
    if not lock_path.exists():
        return {"lock_held": False, "lock_probe_error": None}
    fd = None
    try:
        fd = os.open(lock_path, os.O_RDWR)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return {"lock_held": True, "lock_probe_error": None}
        fcntl.flock(fd, fcntl.LOCK_UN)
        return {"lock_held": False, "lock_probe_error": None}
    except Exception as err:  # noqa: BLE001 - fail closed on lock-probe uncertainty.
        return {"lock_held": True, "lock_probe_error": str(err)}
    finally:
        if fd is not None:
            os.close(fd)


class GuardLock:
    def __init__(self, path):
        self.path = Path(path)
        self.fd = None

    def __enter__(self):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.fd = os.open(self.path, os.O_RDWR | os.O_CREAT, 0o666)
        try:
            fcntl.flock(self.fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as err:
            os.close(self.fd)
            self.fd = None
            raise RuntimeError("helper lock is currently held") from err
        return self

    def __exit__(self, exc_type, exc, tb):
        if self.fd is not None:
            fcntl.flock(self.fd, fcntl.LOCK_UN)
            os.close(self.fd)
            self.fd = None


class ActionLog:
    def __init__(self, path):
        self.path = Path(path)
        self.path.parent.mkdir(parents=True, exist_ok=True)

    def write(self, event, **fields):
        payload = {"at": now_utc(), "event": event, **fields}
        with open(self.path, "a", encoding="utf-8") as f:
            f.write(json.dumps(payload, sort_keys=True) + "\n")


def json_files(directory):
    if not directory.exists():
        return []
    return sorted(path for path in directory.iterdir() if path.is_file() and path.suffix == ".json")


def lease_summary(path, payload, lock_path, pool_by_guest):
    guest_id = str(payload.get("guest_id") or path.stem)
    lock_probe = probe_lock(lock_path)
    return {
        "guest_id": guest_id,
        "safe_guest_id": safe_name(guest_id),
        "lease_file": str(path),
        "lock_file": str(lock_path),
        "lock_held": lock_probe["lock_held"],
        "lock_probe_error": lock_probe["lock_probe_error"],
        "run_id": payload.get("run_id"),
        "owner_pid": payload.get("owner_pid"),
        "base_artifact_id": payload.get("base_artifact_id"),
        "resource_id": payload.get("resource_id"),
        "acquired_at": payload.get("acquired_at"),
        "heartbeat_at": payload.get("heartbeat_at"),
        "state": payload.get("state"),
        "pool_record_present": guest_id in pool_by_guest,
        "record": payload,
    }


def quarantine_summary(path, payload, pool_by_guest):
    guest_id = str(payload.get("guest_id") or path.stem)
    return {
        "source": "state",
        "guest_id": guest_id,
        "safe_guest_id": safe_name(guest_id),
        "quarantine_file": str(path),
        "run_id": payload.get("run_id"),
        "owner_pid": payload.get("owner_pid"),
        "base_artifact_id": payload.get("base_artifact_id"),
        "resource_id": payload.get("resource_id"),
        "quarantined_at": payload.get("quarantined_at"),
        "reason": payload.get("reason"),
        "pool_record_present": guest_id in pool_by_guest,
        "record": payload,
    }


def archive_summary(path):
    payload, error = read_json_state(path)
    summary = {
        "archive_file": str(path),
        "archive_type": path.parent.name,
        "json_valid": error is None,
    }
    if error is not None:
        summary["error"] = error
        return summary
    summary.update(
        {
            "guest_id": payload.get("guest_id"),
            "resource_id": payload.get("resource_id"),
            "base_artifact_id": payload.get("base_artifact_id"),
            "state": payload.get("state"),
            "run_id": payload.get("run_id"),
            "record": payload,
        }
    )
    return summary


def build_inventory(pool_file, state_dir):
    pool_records = normalize_pool(pool_file)
    pool_by_guest = {record["guest_id"]: record for record in pool_records}
    state_dir = Path(state_dir)
    locks_dir = state_dir / "locks"
    leases_dir = state_dir / "leases"
    quarantine_dir = state_dir / "quarantine"
    lease_archive_dir = state_dir / "lease-archive"
    quarantine_archive_dir = state_dir / "quarantine-archive"

    active_leases = []
    stale_active_leases = []
    malformed_state = []
    for path in json_files(leases_dir):
        payload, error = read_json_state(path)
        if error is not None:
            malformed_state.append({"path": str(path), "error": error})
            continue
        guest_id = str(payload.get("guest_id") or path.stem)
        entry = lease_summary(path, payload, locks_dir / f"{safe_name(guest_id)}.lock", pool_by_guest)
        if entry["lock_probe_error"] is not None:
            active_leases.append(entry)
        elif entry["lock_held"]:
            active_leases.append(entry)
        else:
            stale_active_leases.append(entry)

    quarantined_resources = []
    for path in json_files(quarantine_dir):
        payload, error = read_json_state(path)
        if error is not None:
            malformed_state.append({"path": str(path), "error": error})
            continue
        quarantined_resources.append(quarantine_summary(path, payload, pool_by_guest))
    for record in pool_records:
        if record.get("quarantined"):
            quarantined_resources.append(
                {
                    "source": "pool",
                    "guest_id": record["guest_id"],
                    "safe_guest_id": record["safe_guest_id"],
                    "base_artifact_id": record["base_artifact_id"],
                    "resource_id": record["resource_id"],
                    "pool_record_present": True,
                    "record": record,
                }
            )

    archives = []
    for directory in [lease_archive_dir, quarantine_archive_dir]:
        for path in json_files(directory):
            archives.append(archive_summary(path))
    archives.sort(key=lambda item: item["archive_file"])

    failures = []
    if stale_active_leases:
        guests = ", ".join(entry["guest_id"] for entry in stale_active_leases)
        failures.append(
            "stale active leases require explicit --clear-stale with matching restore evidence: "
            + guests
        )
    if quarantined_resources:
        guests = ", ".join(
            f"{entry['guest_id']}({entry['source']})" for entry in quarantined_resources
        )
        failures.append(
            "quarantined resources require explicit --clear-quarantine with matching cleanup/restore evidence: "
            + guests
        )
    if malformed_state:
        failures.append("malformed state JSON requires operator inspection before reuse")
    lock_errors = [
        entry
        for entry in active_leases
        if entry.get("lock_probe_error") is not None
    ]
    if lock_errors:
        guests = ", ".join(entry["guest_id"] for entry in lock_errors)
        failures.append("lock probe errors require operator inspection before reuse: " + guests)

    status = "blocked" if failures else "passed"
    return {
        "status": status,
        "generated_at": now_utc(),
        "pool_file": str(Path(pool_file)),
        "state_dir": str(state_dir),
        "pool_records": pool_records,
        "active_leases": active_leases,
        "stale_active_leases": stale_active_leases,
        "quarantined_resources": quarantined_resources,
        "archives": archives,
        "malformed_state": malformed_state,
        "counts": {
            "pool_records": len(pool_records),
            "active_leases": len(active_leases),
            "stale_active_leases": len(stale_active_leases),
            "quarantined_resources": len(quarantined_resources),
            "archives": len(archives),
            "malformed_state": len(malformed_state),
        },
        "failures": failures,
    }


def validate_record_matches_pool(record, pool_record):
    failures = []
    if pool_record is None:
        return failures
    for key in ["guest_id", "resource_id", "base_artifact_id"]:
        if str(record.get(key)) != str(pool_record.get(key)):
            failures.append(
                f"state record {key}={record.get(key)!r} does not match pool {key}={pool_record.get(key)!r}"
            )
    return failures


def validate_evidence(evidence_path, expected, allowed_actions):
    failures = []
    try:
        evidence = load_json(evidence_path)
    except Exception as err:  # noqa: BLE001 - user-facing validation failure.
        return None, [f"restore evidence is not valid JSON: {err}"]
    if not isinstance(evidence, dict):
        return None, ["restore evidence must be a JSON object"]

    required = ["guest_id", "resource_id", "base_artifact_id", "action", "status", "evidence_dir"]
    for key in required:
        if not evidence.get(key):
            failures.append(f"restore evidence is missing {key}")
    for key in ["guest_id", "resource_id", "base_artifact_id"]:
        if str(evidence.get(key)) != str(expected.get(key)):
            failures.append(
                f"restore evidence {key}={evidence.get(key)!r} does not match expected {expected.get(key)!r}"
            )
    if evidence.get("status") != "passed":
        failures.append(f"restore evidence status must be 'passed', got {evidence.get('status')!r}")
    if evidence.get("action") not in allowed_actions:
        actions = ", ".join(sorted(allowed_actions))
        failures.append(f"restore evidence action must be one of {actions}, got {evidence.get('action')!r}")
    evidence_dir = evidence.get("evidence_dir")
    if evidence_dir and not Path(str(evidence_dir)).is_dir():
        failures.append(f"restore evidence_dir does not exist or is not a directory: {evidence_dir}")
    return evidence, failures


def maintenance_archive_payload(original, operation, evidence_path, evidence, action_log):
    payload = dict(original)
    payload["state"] = f"maintenance-{operation}"
    payload["maintenance"] = {
        "operation": operation,
        "cleared_at": now_utc(),
        "restore_evidence_file": str(evidence_path),
        "restore_evidence": evidence,
        "action_log": str(action_log),
    }
    return payload


def archive_name(safe_guest_id, operation):
    stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ")
    return f"{safe_guest_id}-{operation}-{stamp}-{os.getpid()}.json"


def write_summary(path, payload):
    write_json_atomic(path, payload)
    return payload


def failure_summary(args, operation, inventory, action_log, summary_path, failures, extra=None):
    payload = {
        "status": "failed",
        "operation": operation,
        "generated_at": now_utc(),
        "pool_file": str(args.pool),
        "state_dir": str(args.state_dir),
        "evidence_dir": str(args.evidence_dir),
        "action_log": str(action_log),
        "summary_file": str(summary_path),
        "failures": failures,
        "inventory": inventory,
    }
    if extra:
        payload.update(extra)
    write_summary(summary_path, payload)
    return payload


def find_by_guest(entries, guest_id):
    matches = [entry for entry in entries if entry.get("guest_id") == guest_id]
    return matches[0] if matches else None


def clear_stale(args, inventory, action_log, summary_path):
    guest_id = args.clear_stale
    action_log.write("clear_stale_requested", guest_id=guest_id)
    if not args.restore_evidence:
        return failure_summary(
            args,
            "clear-stale",
            inventory,
            action_log.path,
            summary_path,
            ["--restore-evidence is required for --clear-stale"],
            {"guest_id": guest_id},
        ), 1

    active_entry = find_by_guest(inventory["active_leases"], guest_id)
    if active_entry is not None and active_entry.get("lock_held"):
        return failure_summary(
            args,
            "clear-stale",
            inventory,
            action_log.path,
            summary_path,
            [f"refusing to clear stale lease for {guest_id}: helper lock is currently held"],
            {"guest_id": guest_id},
        ), 1

    stale_entry = find_by_guest(inventory["stale_active_leases"], guest_id)
    if stale_entry is None:
        return failure_summary(
            args,
            "clear-stale",
            inventory,
            action_log.path,
            summary_path,
            [f"no stale active lease file found for {guest_id}"],
            {"guest_id": guest_id},
        ), 1

    pool_by_guest = {record["guest_id"]: record for record in inventory["pool_records"]}
    pool_record = pool_by_guest.get(guest_id)
    record = stale_entry["record"]
    expected = {
        "guest_id": guest_id,
        "resource_id": record.get("resource_id"),
        "base_artifact_id": record.get("base_artifact_id"),
    }
    failures = validate_record_matches_pool(record, pool_record)
    evidence, evidence_failures = validate_evidence(
        args.restore_evidence,
        expected,
        {"restore", "cleanup_restore", "cleanup-and-restore", "cleanup_and_restore"},
    )
    failures.extend(evidence_failures)
    if failures:
        return failure_summary(
            args,
            "clear-stale",
            inventory,
            action_log.path,
            summary_path,
            failures,
            {"guest_id": guest_id, "restore_evidence_file": str(args.restore_evidence)},
        ), 1

    lease_path = Path(stale_entry["lease_file"])
    lock_path = Path(stale_entry["lock_file"])
    safe_guest_id = stale_entry["safe_guest_id"]
    try:
        with GuardLock(lock_path):
            if not lease_path.exists():
                raise RuntimeError(f"stale lease disappeared before archival: {lease_path}")
            current_record = load_json(lease_path)
            current_guest_id = str(current_record.get("guest_id") or guest_id)
            if current_guest_id != guest_id:
                raise RuntimeError(
                    f"stale lease guest changed before archival: {current_guest_id} != {guest_id}"
                )
            archive_path = Path(args.state_dir) / "lease-archive" / archive_name(
                safe_guest_id, "maintenance-clear-stale"
            )
            archive_payload = maintenance_archive_payload(
                current_record,
                "clear-stale",
                args.restore_evidence,
                evidence,
                action_log.path,
            )
            write_json_atomic(archive_path, archive_payload)
            os.unlink(lease_path)
            action_log.write(
                "stale_lease_archived",
                guest_id=guest_id,
                lease_file=str(lease_path),
                archive_file=str(archive_path),
            )
    except Exception as err:  # noqa: BLE001 - fail closed after logging.
        return failure_summary(
            args,
            "clear-stale",
            inventory,
            action_log.path,
            summary_path,
            [str(err)],
            {"guest_id": guest_id, "restore_evidence_file": str(args.restore_evidence)},
        ), 1

    after_inventory = build_inventory(args.pool, args.state_dir)
    payload = {
        "status": "passed",
        "operation": "clear-stale",
        "generated_at": now_utc(),
        "pool_file": str(args.pool),
        "state_dir": str(args.state_dir),
        "evidence_dir": str(args.evidence_dir),
        "action_log": str(action_log.path),
        "summary_file": str(summary_path),
        "guest_id": guest_id,
        "resource_id": expected["resource_id"],
        "base_artifact_id": expected["base_artifact_id"],
        "restore_evidence_file": str(args.restore_evidence),
        "archive_file": str(archive_path),
        "inventory": after_inventory,
        "failures": [],
    }
    write_summary(summary_path, payload)
    return payload, 0


def clear_quarantine(args, inventory, action_log, summary_path):
    guest_id = args.clear_quarantine
    action_log.write("clear_quarantine_requested", guest_id=guest_id)
    if not args.restore_evidence:
        return failure_summary(
            args,
            "clear-quarantine",
            inventory,
            action_log.path,
            summary_path,
            ["--restore-evidence is required for --clear-quarantine"],
            {"guest_id": guest_id},
        ), 1

    pool_only = [
        entry
        for entry in inventory["quarantined_resources"]
        if entry.get("guest_id") == guest_id and entry.get("source") == "pool"
    ]
    if pool_only:
        return failure_summary(
            args,
            "clear-quarantine",
            inventory,
            action_log.path,
            summary_path,
            [f"refusing to clear pool-defined quarantine for {guest_id}; edit maintained pool source"],
            {"guest_id": guest_id},
        ), 1

    quarantine_entry = next(
        (
            entry
            for entry in inventory["quarantined_resources"]
            if entry.get("guest_id") == guest_id and entry.get("source") == "state"
        ),
        None,
    )
    if quarantine_entry is None:
        return failure_summary(
            args,
            "clear-quarantine",
            inventory,
            action_log.path,
            summary_path,
            [f"no state quarantine record found for {guest_id}"],
            {"guest_id": guest_id},
        ), 1

    pool_by_guest = {record["guest_id"]: record for record in inventory["pool_records"]}
    pool_record = pool_by_guest.get(guest_id)
    record = quarantine_entry["record"]
    expected = {
        "guest_id": guest_id,
        "resource_id": record.get("resource_id"),
        "base_artifact_id": record.get("base_artifact_id"),
    }
    failures = validate_record_matches_pool(record, pool_record)
    evidence, evidence_failures = validate_evidence(
        args.restore_evidence,
        expected,
        {"cleanup", "restore", "cleanup_restore", "cleanup-and-restore", "cleanup_and_restore"},
    )
    failures.extend(evidence_failures)
    if failures:
        return failure_summary(
            args,
            "clear-quarantine",
            inventory,
            action_log.path,
            summary_path,
            failures,
            {"guest_id": guest_id, "restore_evidence_file": str(args.restore_evidence)},
        ), 1

    quarantine_path = Path(quarantine_entry["quarantine_file"])
    lock_path = Path(args.state_dir) / "locks" / f"{quarantine_entry['safe_guest_id']}.lock"
    safe_guest_id = quarantine_entry["safe_guest_id"]
    try:
        with GuardLock(lock_path):
            if not quarantine_path.exists():
                raise RuntimeError(f"quarantine record disappeared before archival: {quarantine_path}")
            current_record = load_json(quarantine_path)
            current_guest_id = str(current_record.get("guest_id") or guest_id)
            if current_guest_id != guest_id:
                raise RuntimeError(
                    f"quarantine guest changed before archival: {current_guest_id} != {guest_id}"
                )
            archive_path = Path(args.state_dir) / "quarantine-archive" / archive_name(
                safe_guest_id, "maintenance-clear-quarantine"
            )
            archive_payload = maintenance_archive_payload(
                current_record,
                "clear-quarantine",
                args.restore_evidence,
                evidence,
                action_log.path,
            )
            write_json_atomic(archive_path, archive_payload)
            os.unlink(quarantine_path)
            action_log.write(
                "quarantine_archived",
                guest_id=guest_id,
                quarantine_file=str(quarantine_path),
                archive_file=str(archive_path),
            )
    except Exception as err:  # noqa: BLE001 - fail closed after logging.
        return failure_summary(
            args,
            "clear-quarantine",
            inventory,
            action_log.path,
            summary_path,
            [str(err)],
            {"guest_id": guest_id, "restore_evidence_file": str(args.restore_evidence)},
        ), 1

    after_inventory = build_inventory(args.pool, args.state_dir)
    payload = {
        "status": "passed",
        "operation": "clear-quarantine",
        "generated_at": now_utc(),
        "pool_file": str(args.pool),
        "state_dir": str(args.state_dir),
        "evidence_dir": str(args.evidence_dir),
        "action_log": str(action_log.path),
        "summary_file": str(summary_path),
        "guest_id": guest_id,
        "resource_id": expected["resource_id"],
        "base_artifact_id": expected["base_artifact_id"],
        "restore_evidence_file": str(args.restore_evidence),
        "archive_file": str(archive_path),
        "inventory": after_inventory,
        "failures": [],
    }
    write_summary(summary_path, payload)
    return payload, 0


def parse_args():
    script_name = sys.argv[1]
    parser = argparse.ArgumentParser(
        prog=script_name,
        description="Inventory and evidence-gated maintenance for prepared guest lease state.",
    )
    parser.add_argument("--pool", required=True, type=Path, help="prepared guest pool JSON")
    parser.add_argument("--state-dir", required=True, type=Path, help="lease helper state directory")
    parser.add_argument(
        "--evidence-dir",
        type=Path,
        help="directory for action logs and summary JSON",
    )
    parser.add_argument("--summary", type=Path, help="summary JSON path")
    parser.add_argument("--clear-stale", metavar="GUEST_ID", help="archive a stale active lease")
    parser.add_argument(
        "--clear-quarantine",
        metavar="GUEST_ID",
        help="archive a state-directory quarantine record",
    )
    parser.add_argument(
        "--restore-evidence",
        type=Path,
        help="cleanup or restore evidence JSON required by clear actions",
    )
    args = parser.parse_args(sys.argv[2:])

    if args.clear_stale and args.clear_quarantine:
        parser.error("--clear-stale and --clear-quarantine are mutually exclusive")
    if not args.pool.is_file():
        parser.error(f"--pool does not exist: {args.pool}")
    args.state_dir.mkdir(parents=True, exist_ok=True)

    run_stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    if args.evidence_dir is None:
        args.evidence_dir = args.state_dir / "maintenance-evidence" / f"{run_stamp}-{os.getpid()}"
    args.evidence_dir.mkdir(parents=True, exist_ok=True)

    operation = "inventory"
    guest_component = "all"
    if args.clear_stale:
        operation = "clear-stale"
        guest_component = safe_name(args.clear_stale)
    elif args.clear_quarantine:
        operation = "clear-quarantine"
        guest_component = safe_name(args.clear_quarantine)
    if args.summary is None:
        args.summary = args.evidence_dir / f"{operation}-{guest_component}-summary-{run_stamp}-{os.getpid()}.json"
    return args, operation, guest_component


def main():
    args, operation, guest_component = parse_args()
    action_log = ActionLog(
        args.evidence_dir
        / "logs"
        / f"{operation}-{guest_component}-{dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')}-{os.getpid()}.jsonl"
    )
    action_log.write("started", operation=operation, pool_file=str(args.pool), state_dir=str(args.state_dir))

    inventory = build_inventory(args.pool, args.state_dir)
    action_log.write("inventory_scanned", counts=inventory["counts"], status=inventory["status"])

    if args.clear_stale:
        payload, status = clear_stale(args, inventory, action_log, args.summary)
    elif args.clear_quarantine:
        payload, status = clear_quarantine(args, inventory, action_log, args.summary)
    else:
        inventory["operation"] = "inventory"
        inventory["evidence_dir"] = str(args.evidence_dir)
        inventory["action_log"] = str(action_log.path)
        inventory["summary_file"] = str(args.summary)
        write_summary(args.summary, inventory)
        payload = inventory
        status = 0 if inventory["status"] == "passed" else 1

    action_log.write("finished", operation=operation, status=payload.get("status"), exit_status=status)
    json.dump(payload, sys.stdout, indent=2, sort_keys=True)
    sys.stdout.write("\n")
    if status != 0:
        print(f"{Path(sys.argv[1]).name}: failed; summary: {args.summary}", file=sys.stderr)
        for failure in payload.get("failures", [])[:5]:
            print(f"{Path(sys.argv[1]).name}: {failure}", file=sys.stderr)
    return status


if __name__ == "__main__":
    sys.exit(main())
PY
