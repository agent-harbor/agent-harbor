# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The test script of ah-key-revocation-target-test.nix (KBR-M2 and KBR-M9). Each check
# is recorded, pass or fail, in $out/results.tsv; see the .nix file.

import os
import re
import shlex

TEST = "e2e_damaged_revocation_list_never_locks_out_a_target"
DISCONNECT = "e2e_block_with_disconnect_ends_open_connections"
OTHER_CA = "e2e_target_applies_another_authority_s_entries_under_its_ca"
FORGED = "e2e_a_forged_login_line_ends_nobody"
LISTENER = "e2e_a_listener_that_logs_to_stderr_survives"
INETD = "e2e_a_socket_activated_connection_ends_too"
PUT_BACK = "e2e_a_damaged_revocation_file_is_put_back"
CA_FILE = "e2e_sshd_trusts_a_ca_only_once_its_list_is_in"
KEYS = "/var/lib/ah-test/keys"
LISTS = "/srv/lists"
REVOKED = "/var/lib/ah-key-broker/target/revoked-keys.krl"
STATE = "/var/lib/ah-key-broker/target"
TRUSTED = "/var/lib/ah-key-broker/target/trusted-user-ca-keys.pub"
NAMESPACE = "ah-key-revocations@agent-harbor"

results = []


def check(name, ok, detail="", test=TEST):
    flat = " | ".join(str(detail).replace("\t", " ").splitlines())
    results.append(f"{test}\t{name}\t{'PASS' if ok else 'FAIL'}\t{flat}")
    print(f"{'PASS' if ok else 'FAIL'} {test} {name}: {flat}")


def save():
    with open(os.path.join(os.environ.get("out", "."), "results.tsv"), "w") as handle:
        handle.write("\n".join(results) + "\n")


def key(name):
    machine.succeed(f"ssh-keygen -q -t ed25519 -N '' -C {name} -f {KEYS}/{name}")


def certificate(name, ca, serial, user="alice"):
    key(name)
    machine.succeed(
        f"ssh-keygen -q -s {KEYS}/{ca} -I {shlex.quote(f'ah-session target-test/{name}')} "
        f"-n {user} -z {serial} {KEYS}/{name}.pub"
    )


SSH = ("ssh -F none -o BatchMode=yes -o StrictHostKeyChecking=no "
       "-o UserKnownHostsFile=/dev/null -o IdentitiesOnly=yes -o IdentityAgent=none "
       "-o ConnectTimeout=10")


def logs_in(name, user="alice", port=22):
    """Whether `user` logs in with the certificate of key `name`."""
    status, output = machine.execute(
        f"{SSH} -p {port} -i {KEYS}/{name} {user}@127.0.0.1 true 2>&1"
    )
    return status == 0


def open_session(name, user="alice", port=22, options="", command="sleep 900"):
    """An ssh connection of `user` with the certificate of key `name` that
    stays open; the pid of its client."""
    return machine.succeed(
        f"{SSH} -p {port} {options} -i {KEYS}/{name} {user}@127.0.0.1 {shlex.quote(command)} "
        f"</dev/null >/tmp/session-{name}.log 2>&1 & echo $!"
    ).strip()


def ended_soon(pid):
    for _ in range(20):
        if not is_open(pid):
            return True
        machine.succeed("sleep 0.5")
    return False


def journal_entries(match):
    """The journal entries of this boot whose MESSAGE contains `match`, as
    dicts."""
    import json
    _, text = machine.execute("journalctl -b -o json --no-pager SYSLOG_IDENTIFIER=sshd "
                              "+ SYSLOG_IDENTIFIER=sshd-session")
    entries = []
    for line in text.splitlines():
        try:
            entry = json.loads(line)
        except ValueError:
            continue
        message = message_of(entry)
        if message is not None and match in message:
            entries.append(entry)
    return entries


def message_of(entry):
    """An entry's MESSAGE as text: journalctl writes one that holds a
    control character (as sshd -e's "\\r") as an array of its bytes."""
    message = entry.get("MESSAGE")
    if isinstance(message, list):
        return bytes(message).decode("utf-8", "replace")
    return message if isinstance(message, str) else None


def list_a(version, *serials):
    """a's list from block_with_disconnect on, with these serials revoked and
    disconnected as well."""
    entries = ["serial 11", "disconnect 11"]
    for serial in serials:
        entries += [f"serial {serial}", f"disconnect {serial}"]
    return signed_list("a", version, entries)


def is_open(pid):
    return machine.execute(f"kill -0 {pid}")[0] == 0


def accepted(serial):
    """Whether sshd logged a login with the certificate of this serial."""
    return machine.execute(
        f"journalctl -b -o cat --no-pager | grep -q 'Accepted publickey for alice .*(serial {serial}) CA '"
    )[0] == 0


def block_with_disconnect():
    """A block with --disconnect ends the blocked computer's open connection
    at the next fetch, and the other computer's goes on; a block without it
    leaves the open connection."""
    certificate("alice-11", "ca-a", 11)
    certificate("alice-12", "ca-a", 12)
    # The blocked connection also starts a process of its own outside it,
    # as a terminal multiplexer's server is: it stays in the login session.
    blocked = open_session("alice-11", command="setsid sleep 901 </dev/null >/dev/null 2>&1 & sleep 900")
    other = open_session("alice-12")
    machine.wait_until_succeeds(
        "journalctl -b -o cat --no-pager | grep -c 'Accepted publickey for alice .*(serial 1[12]) CA ' "
        "| grep -qx 2", timeout=30)
    caps = machine.succeed(
        "systemctl show -p CapabilityBoundingSet --value ah-key-revocation-fetch.service").strip()
    calls = machine.succeed(
        "systemctl show -p SystemCallFilter --value ah-key-revocation-fetch.service").strip()
    init_caps = machine.succeed(
        "systemctl show -p CapabilityBoundingSet --value ah-key-revocation-init.service").strip()
    check("vacuity: the fetch unit that ends the connection has CAP_SYS_PTRACE alone and a "
          "system-call filter; the init unit no capability",
          caps == "cap_sys_ptrace" and calls != "" and init_caps == "",
          f"fetch {caps!r}, init {init_caps!r}, filter {len(calls)} chars")
    check("vacuity: both computers' connections are open and logged with their serials",
          is_open(blocked) and is_open(other) and accepted(11) and accepted(12),
          f"{blocked} {other}", DISCONNECT)

    publish("a", signed_list("a", 4, ["serial 11"]))
    journal = fetch()
    # Time enough for a connection that was going to end.
    machine.succeed("sleep 10")
    check("negative control: a block without --disconnect refuses new logins and leaves the "
          "open connection", not logs_in("alice-11") and is_open(blocked) and is_open(other),
          journal, DISCONNECT)

    publish("a", signed_list("a", 5, ["serial 11", "disconnect 11"]))
    journal = fetch()
    ended = ended_soon(blocked)
    check("the blocked computer's open connection ends at the fetch", ended,
          journal + machine.execute("cat /tmp/session-alice-11.log")[1], DISCONNECT)
    check("the fetcher says which connection it ended", "ended the connection of process" in journal
          and "serial 11" in journal, journal, DISCONNECT)
    # The process the connection started outside it stays in its login
    # session: named, with what it holds, and not ended.
    left = re.search(r"the login session (\w+) of the ended connection of certificate serial 11 "
                     r".*? stays, with (\d+) process", journal)
    kept = ""
    if left:
        scope = machine.succeed(f"systemctl show -p ControlGroup --value session-{left.group(1)}.scope").strip()
        kept = machine.execute(
            f"for p in $(cat /sys/fs/cgroup{scope}/cgroup.procs); do ps -o args= -p $p; done")[1]
    check("the fetcher names the login session the ended connection leaves, with its processes, "
          "and ends none of them",
          left is not None and int(left.group(2)) >= 1 and "sleep 901" in kept
          and f"loginctl terminate-session {left.group(1)}" in journal,
          f"{journal} | kept {kept}", DISCONNECT)
    if left:
        machine.execute(f"loginctl terminate-session {left.group(1)}")
    check("the other computer's connection goes on, and it still logs in",
          is_open(other) and logs_in("alice-12"), journal, DISCONNECT)
    machine.execute(f"kill {other}")


# The FIFOs lie in a folder of root's that is not sticky: in /tmp,
# fs.protected_fifos refuses root's write to alice's FIFO.
FIFOS = "/run/ah-test-fifos"

GATE = """read go < /run/ah-test-fifos/go.fifo
exec socat - TCP:127.0.0.1:22
"""

FORGE = """echo $$ > /tmp/forge.pid
( read go < /run/ah-test-fifos/forge.fifo
  echo "Accepted publickey for bob from 10.0.2.2 port 40122 ssh2: ED25519-CERT SHA256:2qQ8pR2Uu0BNSM4m2ncpx4ytWEnkjtl1pGzxiOm7k4c ID forged (serial 22) CA ED25519 $1"
) &
echo $! > /tmp/forge.child
"""


def bob_s_monitor():
    status, out = machine.execute("pgrep -f '^sshd-session: bob \\[priv\\]'")
    return out.split()[0] if status == 0 and out.split() else None


def forged_login_line():
    """alice, a local account, opens a stream to the journal tagged sshd from
    a process whose pid then goes to bob's connection, and writes a login
    line for bob with a serial a list disconnects. Nobody is ended, and as
    the line is another account's, it belongs to no connection: the round
    passes, records nothing unconfirmed, and only counts it. A real
    disconnect entry for bob's certificate ends him: the setup could end
    him."""
    certificate("bob-21", "ca-a", 21, "bob")
    machine.succeed(f"printf %s {shlex.quote(GATE)} > /tmp/gate.sh")
    machine.succeed(f"printf %s {shlex.quote(FORGE)} > /tmp/forge.sh && chmod 0755 /tmp/forge.sh")
    fp = fingerprint("a")
    client, monitor, forger = None, None, None
    for attempt in range(6):
        machine.execute(f"rm -rf /tmp/forge.pid /tmp/forge.child {FIFOS}")
        machine.succeed(f"mkdir -m 0755 {FIFOS} && mkfifo -m 0600 {FIFOS}/go.fifo "
                        f"&& mkfifo -m 0600 {FIFOS}/forge.fifo && chown alice {FIFOS}/forge.fifo")
        # Started twice detached, so that pid 1 reaps the stream's opener.
        machine.succeed(
            "( setpriv --reuid=alice --regid=users --init-groups "
            f"systemd-cat -t sshd sh /tmp/forge.sh {fp} </dev/null & )")
        machine.wait_until_succeeds("test -s /tmp/forge.child", timeout=10)
        forger = machine.succeed("cat /tmp/forge.pid").strip()
        machine.wait_until_fails(f"test -e /proc/{forger}", timeout=10)
        client = open_session("bob-21", "bob", options="-o 'ProxyCommand=sh /tmp/gate.sh'")
        # The next process the kernel makes takes the opener's pid: the
        # listener's child for bob's connection, unless another comes first.
        machine.succeed(f"sleep 0.5; echo $(({forger} - 1)) > /proc/sys/kernel/ns_last_pid; "
                        f"echo go > {FIFOS}/go.fifo")
        machine.wait_until_succeeds("journalctl -b -o cat --no-pager | grep -q "
                                    "'Accepted publickey for bob .*(serial 21) CA '", timeout=30)
        monitor = bob_s_monitor()
        if monitor == forger:
            break
        machine.execute(f"kill {client}; kill $(cat /tmp/forge.child)")
        machine.wait_until_succeeds("! pgrep -f '^sshd-session: bob '", timeout=30)
    check(f"vacuity: bob's connection is open, and its monitor took the pid of alice's "
          f"stream (attempts: {attempt + 1})",
          monitor is not None and monitor == forger and is_open(client),
          f"monitor {monitor} forger {forger}", FORGED)
    if monitor is None or monitor != forger:
        # The forger's child would wait on its FIFO for good.
        machine.execute(f"kill {client}; kill $(cat /tmp/forge.child)")
        return

    machine.succeed(f"echo go > {FIFOS}/forge.fifo")
    machine.wait_until_succeeds("journalctl -b -o cat --no-pager | grep -q 'ID forged (serial 22)'",
                                timeout=30)
    forged = journal_entries("ID forged (serial 22)")
    check("vacuity: the forged line is in the journal with bob's monitor's _PID, tagged sshd",
          len(forged) == 1 and forged[0].get("_PID") == monitor
          and forged[0].get("SYSLOG_IDENTIFIER") == "sshd",
          repr([{k: v for k, v in e.items() if k.startswith("_") or k == "SYSLOG_IDENTIFIER"}
                for e in forged]), FORGED)

    # A second line of alice's, over syslog this time: still hers, so only
    # counted.
    machine.succeed(
        "setpriv --reuid=alice --regid=users --init-groups logger -t sshd "
        + shlex.quote("Accepted publickey for bob from 10.0.2.2 port 40122 ssh2: ED25519-CERT "
                      "SHA256:2qQ8pR2Uu0BNSM4m2ncpx4ytWEnkjtl1pGzxiOm7k4c ID forged-syslog "
                      f"(serial 22) CA ED25519 {fp}"))
    machine.wait_until_succeeds("journalctl -b -o cat --no-pager | grep -q 'ID forged-syslog (serial 22)'",
                                timeout=30)
    alice = machine.succeed("id -u alice").strip()
    over_syslog = journal_entries("ID forged-syslog (serial 22)")
    check("vacuity: alice's second line came over syslog, as hers",
          len(over_syslog) == 1 and over_syslog[0].get("_TRANSPORT") == "syslog"
          and over_syslog[0].get("_UID") == alice,
          repr([{k: v for k, v in e.items() if k.startswith("_")} for e in over_syslog]), FORGED)

    publish("a", list_a(6, 22))
    journal = fetch()
    check("bob's connection stays: a line through alice's stream is no login of sshd's",
          is_open(client) and bob_s_monitor() == monitor, journal, FORGED)
    status = machine.succeed("systemctl show -p ExecMainStatus --value "
                             "ah-key-revocation-fetch.service").strip()
    recorded = machine.execute(f"test -e {STATE}/unconfirmed-disconnects")[0] == 0
    check("the fetcher ignores alice's line and only counts it: exit 0, nothing unconfirmed",
          status == "0" and not recorded and "2 forged login line(s) ignored" in journal
          and "not confirmed as closed" not in journal
          and "could not be confirmed as closed" not in journal,
          f"exit {status}, recorded {recorded}: {journal}", FORGED)

    publish("a", list_a(7, 22, 21))
    journal = fetch()
    check("negative control: a disconnect entry for bob's own certificate ends his connection",
          ended_soon(client), journal, FORGED)
    machine.execute("kill $(cat /tmp/forge.child)")


def main_pid(unit):
    return machine.succeed(f"systemctl show -p MainPID --value {unit}").strip()


def listener_on_stderr():
    """sshd -e logs to stderr, so its login lines reach the journal through
    the listener's stream, with the listener's pid. The listener survives a
    disconnect of such a login, and the login is counted as not confirmed."""
    machine.succeed("systemctl start ah-test-sshd-stderr.service")
    machine.wait_for_open_port(2222)
    listener = main_pid("ah-test-sshd-stderr.service")
    certificate("alice-15", "ca-a", 15)
    session = open_session("alice-15", port=2222)
    machine.wait_until_succeeds("journalctl -b -o cat --no-pager | grep -q "
                                "'Accepted publickey for alice .*(serial 15) CA '", timeout=30)
    lines = journal_entries("(serial 15) CA ")
    check("vacuity: the login line came through the listener's stream, with its pid",
          len(lines) == 1 and lines[0].get("_PID") == listener
          and lines[0].get("_TRANSPORT") == "stdout",
          repr([{k: v for k, v in e.items() if k.startswith("_")} for e in lines]), LISTENER)

    publish("a", list_a(8, 22, 21, 15))
    journal = fetch()
    check("the listener survives, and still serves",
          main_pid("ah-test-sshd-stderr.service") == listener
          and machine.execute(f"kill -0 {listener}")[0] == 0 and logs_in("alice-7", port=2222),
          journal, LISTENER)
    check("the login is counted as not confirmed as closed, as it came through a stream",
          "serial 15" in journal and "came through stdout" in journal, journal, LISTENER)
    check("its running connection, with no line of root's over syslog, is reported as one that "
          "cannot be told named, and stays open",
          "has no login line in this boot's journal that counts" in journal and "cannot be told" in journal
          and is_open(session), journal, LISTENER)
    machine.execute(f"kill {session}")


def socket_activated():
    """sshd -i, one process per connection that pid 1 starts: its connection
    ends at a disconnect entry like any other."""
    certificate("alice-16", "ca-a", 16)
    session = open_session("alice-16", port=2223)
    machine.wait_until_succeeds("journalctl -b -o cat --no-pager | grep -q "
                                "'Accepted publickey for alice .*(serial 16) CA '", timeout=30)
    lines = journal_entries("(serial 16) CA ")
    pid = lines[0].get("_PID") if len(lines) == 1 else None
    parent = machine.execute(f"ps -o ppid= -p {pid}")[1].strip() if pid else ""
    check("vacuity: the connection's process was started by pid 1, in an instance unit",
          parent == "1" and "@" in lines[0].get("_SYSTEMD_UNIT", "") and is_open(session),
          repr([{k: v for k, v in e.items() if k.startswith("_")} for e in lines]) + f" ppid {parent}",
          INETD)

    publish("a", list_a(9, 22, 21, 15, 16))
    journal = fetch()
    check("its connection ends at the fetch, and the fetcher says so",
          ended_soon(session) and "ended the connection of process" in journal
          and "serial 16" in journal, journal, INETD)


def fingerprint(authority):
    return machine.succeed(
        f"ssh-keygen -l -E sha256 -f {KEYS}/ca-{authority}.pub | cut -d' ' -f2"
    ).strip()


def another_authority_s_entries():
    """A list of b's that names a's CA blocks a's certificate of that serial
    (as when b blocks a computer while a is lost), and only that one; a list
    that names a CA no authority of the target has is refused whole."""
    certificate("alice-13", "ca-a", 13)
    certificate("alice-14", "ca-a", 14)
    check("vacuity: both of a's certificates log in before b names one",
          logs_in("alice-13") and logs_in("alice-14"), test=OTHER_CA)
    # a is lost: its list cannot be reached while b blocks a's certificate.
    machine.succeed(f"mv {LISTS}/a.txt {LISTS}/a.txt.away")
    publish("b", signed_list("b", 3, ["serial 7", f"serial 13 ca {fingerprint('a')}"]))
    journal = fetch()
    check("vacuity: a's list could not be reached in that round", "a: no answer" in journal,
          journal, OTHER_CA)
    check("b's entry under a's CA refuses a's certificate of serial 13", not logs_in("alice-13"),
          journal, OTHER_CA)
    check("negative control: a's certificate of serial 14 still logs in", logs_in("alice-14"),
          journal, OTHER_CA)
    good = file_sum()
    unknown = "SHA256:" + "A" * 43
    publish("b", signed_list("b", 4, [f"serial 14 ca {unknown}"]))
    journal = fetch()
    check("a list of b's naming a CA of no configured authority is refused, and the last good file stays",
          file_sum() == good and "refused, the last good list stays" in journal
          and "which is no configured authority's" in journal and logs_in("alice-14")
          and not logs_in("alice-13"), journal, OTHER_CA)
    machine.succeed(f"mv {LISTS}/a.txt.away {LISTS}/a.txt")


def signed_list(authority, version, entries):
    """The signed list of `authority` (a or b) as bytes in a file, whose path
    is returned."""
    fingerprint = machine.succeed(
        f"ssh-keygen -l -E sha256 -f {KEYS}/ca-{authority}.pub | cut -d' ' -f2"
    ).strip()
    body = (
        f"ah-key-revocations 1\nauthority {authority}\nca {fingerprint}\n"
        f"version {version}\nissued {1798000000 + version}\n"
        + "".join(f"{entry}\n" for entry in entries)
    )
    path = f"/tmp/{authority}-{version}"
    machine.succeed(f"printf %s {shlex.quote(body)} > {path}.body")
    machine.succeed(
        f"ssh-keygen -Y sign -f {KEYS}/list-{authority} -n {NAMESPACE} < {path}.body > {path}.sig"
    )
    machine.succeed(f"cat {path}.body {path}.sig > {path}.signed")
    return f"{path}.signed"


def publish(authority, source):
    machine.succeed(f"cp {source} {LISTS}/.{authority}.new && mv {LISTS}/.{authority}.new {LISTS}/{authority}.txt")


def fetch():
    """One round of the fetcher; its journal lines of this round only."""
    import json
    since = int(machine.succeed("date +%s%6N").strip())
    machine.execute("systemctl start ah-key-revocation-fetch.service")
    machine.succeed("journalctl --sync")
    _, text = machine.execute(
        "journalctl -u ah-key-revocation-fetch.service -o json --no-pager -n 200"
    )
    lines = []
    for line in text.splitlines():
        try:
            entry = json.loads(line)
        except ValueError:
            continue
        message = message_of(entry)
        if int(entry.get("__REALTIME_TIMESTAMP", "0")) >= since and message is not None:
            lines.append(message)
    return "\n".join(lines)


def file_sum():
    return machine.execute(f"sha256sum {REVOKED}")[1].split(" ")[0]


def listing():
    """What the revocation file revokes, as ssh-keygen lists it, without the
    time it was built: a file put back is built again."""
    return machine.succeed(f"ssh-keygen -Q -l -f {REVOKED} | grep -v '^# Generated at'")


def put_back(good):
    """A revocation file that does not load is put back from the last good
    lists at the next round, with the authorities unreachable. A damaged
    list (or none) shuts the account out; a file that is no list at all is
    read by sshd as a list of keys, which lets the revoked certificate in."""
    machine.succeed(f"cp {REVOKED} /tmp/good.krl")
    size = int(machine.succeed(f"stat -c %s {REVOKED}").strip())
    machine.succeed(f"head -c {size // 2} /tmp/good.krl > {REVOKED}")
    check("vacuity: with a cut revocation list, sshd refuses alice's certificate",
          not logs_in("alice-7"), test=PUT_BACK)
    journal = fetch()
    check("the next round puts the last good list back: alice logs in, the revoked one stays out",
          listing() == good and "put back from the last good lists" in journal
          and logs_in("alice-7") and not logs_in("alice-8"), journal, PUT_BACK)
    machine.succeed(f"printf 'not a key revocation list\\n' > {REVOKED}")
    check("vacuity: with a file that is no revocation list, the revoked certificate gets in",
          logs_in("alice-8"), test=PUT_BACK)
    journal = fetch()
    check("the next round puts it back as well: the revoked certificate is refused again",
          listing() == good and "put back from the last good lists" in journal
          and logs_in("alice-7") and not logs_in("alice-8"), journal, PUT_BACK)
    machine.succeed(f"rm -f {REVOKED}")
    journal = fetch()
    check("a missing file is put back too",
          listing() == good and "put back from the last good lists" in journal
          and logs_in("alice-7") and not logs_in("alice-8"), journal, PUT_BACK)
    # The file governs alice only: root and bob do not depend on it.
    _, others = machine.execute(
        "for u in root bob; do sshd -T -C user=$u,host=client,addr=127.0.0.1 | grep -i '^revokedkeys'; done")
    _, hers = machine.execute("sshd -T -C user=alice,host=client,addr=127.0.0.1 | grep -i '^revokedkeys'")
    check("the revocation file applies to alice's logins only, not to root's or bob's",
          REVOKED in hers and REVOKED not in others, hers + "|" + others, PUT_BACK)


def exit_status():
    """The exit status of the fetcher's last round."""
    return machine.succeed(
        "systemctl show -p ExecMainStatus --value ah-key-revocation-fetch.service").strip()


def trusted():
    """The CA file the fetcher keeps for alice's logins."""
    status, text = machine.execute(f"cat {TRUSTED}")
    return text if status == 0 else "<missing>"


def ca_line(authority):
    """The CA file's line for an authority's CA: the key, then its name."""
    return machine.succeed(f"cut -d' ' -f1,2 {KEYS}/ca-{authority}.pub").strip() + f" {authority}\n"


def no_ca_before_its_list():
    """Before a list of its authority is in, sshd takes no certificate of a
    CA for alice, whether the fetcher's CA file is empty or missing; bob's
    plain key, which no CA file governs, still logs him in."""
    # The timer's first round (30 s after boot) is over, so no round puts
    # the file back while it is missing; the next one is an hour away.
    machine.wait_until_succeeds(
        "test \"$(systemctl show -p ExecMainExitTimestampMonotonic --value "
        "ah-key-revocation-fetch.service)\" -gt 0", timeout=180)
    _, hers = machine.execute("sshd -T -C user=alice,host=client,addr=127.0.0.1 | grep -i '^trustedusercakeys'")
    _, his = machine.execute("sshd -T -C user=bob,host=client,addr=127.0.0.1 | grep -i '^trustedusercakeys'")
    check("vacuity: sshd takes alice's CAs from the fetcher's CA file, and bob's from another",
          TRUSTED in hers and TRUSTED not in his and "user-cas.pub" in his, hers + "|" + his, CA_FILE)
    made = machine.succeed(f"stat -c '%a %U %s' {TRUSTED}").strip()
    check("at boot the CA file is there, empty, root's and 0644", made == "644 root 0", made, CA_FILE)
    key("bob-plain")
    machine.succeed("install -d -m 700 -o bob -g users ~bob/.ssh")
    machine.succeed(f"install -m 600 -o bob -g users {KEYS}/bob-plain.pub ~bob/.ssh/authorized_keys")
    certificate("bob-30", "ca-a", 30, "bob")
    check("vacuity: a certificate of CA a logs bob in, so this sshd takes CA a's certificates",
          logs_in("bob-30", "bob"), test=CA_FILE)
    for state, command in [("empty", None), ("missing", f"rm -f {TRUSTED}")]:
        if command:
            machine.succeed(command)
        check(f"with the CA file {state}, sshd refuses alice's certificate of CA a",
              trusted() == ("" if state == "empty" else "<missing>") and not logs_in("alice-7"),
              trusted(), CA_FILE)
        check(f"with the CA file {state}, bob still logs in with his plain key",
              logs_in("bob-plain", "bob"), test=CA_FILE)

    journal = fetch()
    status = exit_status()
    check("a round with no list of any authority fails, names both, and writes the CA file empty",
          status == "1" and "no list of a, b has been accepted yet" in journal and trusted() == "",
          f"exit {status}: {journal}", CA_FILE)

    machine.succeed("systemctl start ah-test-lists.service")
    machine.wait_for_open_port(8080)
    publish("a", signed_list("a", 1, ["serial 8"]))
    journal = fetch()
    status = exit_status()
    check("with a's list in and b's not, the round fails naming b, and only CA a is trusted",
          status == "1" and "no list of b has been accepted yet" in journal
          and trusted() == ca_line("a"), f"exit {status}: {trusted()}: {journal}", CA_FILE)
    check("alice logs in with a certificate of CA a once a's list is in; the one it revokes stays out",
          logs_in("alice-7") and not logs_in("alice-8"), journal, CA_FILE)
    publish("b", signed_list("b", 1, []))
    journal = fetch()
    status = exit_status()
    check("with b's list in too, the round succeeds and both CAs are trusted, in order",
          status == "0" and trusted() == ca_line("a") + ca_line("b"),
          f"exit {status}: {trusted()}: {journal}", CA_FILE)
    return journal


def run():
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("sshd.service")

    _, listed = machine.execute(f"ssh-keygen -Q -l -f {REVOKED}")
    _, effective = machine.execute("sshd -T -C user=alice,host=client,addr=127.0.0.1 | grep -i '^revokedkeys'")
    check("vacuity: before sshd started, an empty file was written and sshd names it",
          "KRL version" in listed and REVOKED in effective, listed + effective)

    for name in ["ca-a", "ca-b", "list-a", "list-b"]:
        key(name)
    certificate("alice-7", "ca-a", 7)
    certificate("alice-8", "ca-a", 8)
    machine.succeed(f"cat {KEYS}/ca-a.pub {KEYS}/ca-b.pub > /var/lib/ah-test/user-cas.pub")
    journal = no_ca_before_its_list()
    check("a good list is applied: the certificate it revokes is refused",
          not logs_in("alice-8"), journal)
    check("a certificate the list does not name still logs in", logs_in("alice-7"), journal)
    good = file_sum()

    newer = signed_list("a", 2, ["serial 8", "serial 9"])
    size = int(machine.succeed(f"stat -c %s {newer}").strip())
    damaged = [
        ("cut", f"head -c {size // 2} {newer} > {LISTS}/a.txt"),
        ("cut in the signature", f"head -c {size - 30} {newer} > {LISTS}/a.txt"),
        ("empty", f": > {LISTS}/a.txt"),
        ("not a list", f"printf '<html>502 Bad Gateway</html>\\n' > {LISTS}/a.txt"),
        ("unreachable", "systemctl stop ah-test-lists.service"),
    ]
    for what, command in damaged:
        machine.succeed(command)
        journal = fetch()
        same = file_sum() == good
        check(f"a {what} answer leaves the last good file in place",
              same and "the last good list stays" in journal, journal)
        check(f"after a {what} answer alice still logs in, and the revoked certificate stays refused",
              logs_in("alice-7") and not logs_in("alice-8"), journal)
    put_back(listing())

    machine.succeed("systemctl start ah-test-lists.service")
    machine.wait_for_open_port(8080)
    publish("a", signed_list("a", 1, ["serial 8"]))
    publish("b", signed_list("b", 2, ["serial 7"]))
    journal = fetch()
    check("b's serial 7 reaches none of a's certificates, and a's block stays",
          logs_in("alice-7") and not logs_in("alice-8"), journal)

    # Negative control: a newer list of a's lifts its block, so the file is
    # the fetcher's to change.
    publish("a", signed_list("a", 3, []))
    journal = fetch()
    check("negative control: a newer list of a's that lists nothing lets serial 8 in again",
          logs_in("alice-8") and logs_in("alice-7"), journal)

    another_authority_s_entries()
    block_with_disconnect()
    forged_login_line()
    listener_on_stderr()
    socket_activated()


try:
    run()
except Exception as error:  # a check of its own, not a lost run
    check("harness: the test script ran to its end", False, repr(error))
finally:
    save()
