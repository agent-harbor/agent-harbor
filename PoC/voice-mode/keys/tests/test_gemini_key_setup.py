# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""`just voice-gemini-key-setup` (keys/gemini-key-setup) and the bench's
loader (keys/with-gemini-key), end to end, with a fake key (VMP-M8).

    python3 -m unittest discover -s PoC/voice-mode/keys/tests

Standard library unittest, like wake-and-voice-id/tests: the scripts under
test are bash and need no dev shell, venv or model.

What runs for real: the two bash scripts, bash's `read -s` on a real
pseudo-terminal (so "hidden input" is the terminal's own echo being off, read
back from the terminal's master side), and the real curl, which sends the
verification request over real HTTP. Every child process the scripts start
(curl, security, gcloud, open) is a recording shim that logs its argv, so the
tests can assert that the key is on no command line.

Doubles, and why each is justified:
- A local HTTP server (127.0.0.1, port 0) stands in for the Gemini API
  (generativelanguage.googleapis.com). The real one needs a real key, the
  network and an account, and must never see a test's fake key; the stub
  accepts exactly one fake key and rejects others the way Google does
  (HTTP 400, "API key not valid"), and records the request so the tests can
  check that the key travelled in the x-goog-api-key header and not the URL.
  The scripts accept this base URL only for loopback (VOICE_GEMINI_API_BASE).
- `security` is a stub implementing the two commands the scripts use
  (`-i` with `add-generic-password` on stdin, and `find-generic-password
  -w`), backed by a JSON file in the test's temporary directory. The real
  store is the operator's login Keychain; a test must not write it (and a
  `security -i` given a keychain path that does not exist silently writes to
  the login keychain instead, found while writing this test). setUp asserts
  that every tool the scripts run resolves to its shim on the PATH they are
  given, so no test can reach /usr/bin/security. The stub can also report
  success without storing (STUB_SECURITY_DROP), to prove the script reads
  the item back instead of trusting security's exit status.
- `gcloud` is a stub: the real `services api-keys create` creates a real key
  in a real project. The stub answers the read-only queries (account,
  billing, enabled services) and, like the real create, prints the new key
  string on stderr (googlecloudsdk services_util.PrintOperationWithResponse),
  so the tests prove the script hides it. It also records whether gcloud's
  file logging was disabled for each call.
- `open` is a stub so no browser is ever opened.
- `uname` reports Darwin, because the store is macOS-only and the security
  stub replaces it; the tests then mean the same on any host.
"""

import hashlib
import http.server
import json
import os
import pty
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
KEYS = os.path.dirname(HERE)
SETUP = os.path.join(KEYS, "gemini-key-setup")
LOADER = os.path.join(KEYS, "with-gemini-key")

GOOD_KEY = "AIzaFAKE-test-key-not-a-secret-0123456789"
BAD_KEY = "AIzaFAKE-rejected-key-not-a-secret-00000"
API_SERVICE = "generativelanguage.googleapis.com"
SERVICE = "agent-harbor.voice-poc.gemini-api-key"
ACCOUNT = "GEMINI_API_KEY"

# Each shim logs {"tool", "argv", "file_logging_disabled"} as one JSON line.
SHIM_HEAD = f"""#!{sys.executable}
import json, os, sys
def log():
    with open(os.environ["STUB_LOG"], "a") as f:
        f.write(json.dumps({{"tool": os.path.basename(sys.argv[0]), "argv": sys.argv[1:],
            "file_logging_disabled": os.environ.get("CLOUDSDK_CORE_DISABLE_FILE_LOGGING")}}) + "\\n")
log()
"""

SECURITY = SHIM_HEAD + r"""
import shlex
path = os.environ["STUB_STORE"]
store = json.load(open(path)) if os.path.exists(path) else {}
def opts(words):
    out, i = {}, 0
    while i < len(words):
        w = words[i]
        if w in ("-U",):
            out[w] = True; i += 1
        elif w.startswith("-") and i + 1 < len(words):
            out[w] = words[i + 1]; i += 2
        else:
            i += 1
    return out
args = sys.argv[1:]
if args[:1] == ["-i"]:
    for line in sys.stdin:
        words = shlex.split(line)
        if not words:
            continue
        if words[0] != "add-generic-password" or os.environ.get("STUB_SECURITY_FAIL"):
            print("add-generic-password: returned -25299", file=sys.stderr)
            sys.exit(45)
        if os.environ.get("STUB_SECURITY_DROP"):
            # Report success but store nothing: the script must not trust
            # `security -i`'s exit status alone, and reads the item back.
            continue
        o = opts(words[1:])
        k = o["-s"] + "|" + o["-a"]
        if k in store and "-U" not in o:
            sys.exit(45)
        store[k] = o["-w"]
        json.dump(store, open(path, "w"))
    sys.exit(0)
if args[:1] == ["find-generic-password"]:
    o = opts(args[1:])
    k = o.get("-s", "") + "|" + o.get("-a", "")
    if k not in store:
        print("security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.",
              file=sys.stderr)
        sys.exit(44)
    print(store[k])
    sys.exit(0)
sys.exit(2)
"""

GCLOUD = SHIM_HEAD + r"""
a = sys.argv[1:]
if a[:3] == ["config", "get-value", "account"]:
    print(os.environ["STUB_GCLOUD_ACCOUNT"])
elif a[:3] == ["billing", "projects", "describe"]:
    print("True")
elif a[:2] == ["services", "list"]:
    if not os.environ.get("STUB_GCLOUD_API_DISABLED"):
        print("generativelanguage.googleapis.com")
elif a[:3] == ["services", "api-keys", "create"]:
    # As the real create does: the finished operation, key string included, on stderr.
    print('Operation [operations/akmf.fake] complete. Result: {\n'
          '    "keyString": "%s",\n    "name": "projects/1/locations/global/keys/x"\n}'
          % os.environ["STUB_GCLOUD_KEY"], file=sys.stderr)
elif a[:3] == ["services", "api-keys", "get-key-string"]:
    print(os.environ["STUB_GCLOUD_KEY"])
else:
    print("gcloud stub: unexpected " + " ".join(a), file=sys.stderr)
    sys.exit(2)
"""

OPEN = SHIM_HEAD

UNAME = "#!/bin/sh\necho Darwin\n"


def curl_shim(real_curl):
    return SHIM_HEAD + f"os.execv({real_curl!r}, [{real_curl!r}] + sys.argv[1:])\n"


class StubGemini(http.server.BaseHTTPRequestHandler):
    """GET /v1beta/models: 200 for GOOD_KEY in x-goog-api-key, else 400."""

    requests = []

    def do_GET(self):
        StubGemini.requests.append({"path": self.path, "key": self.headers.get("x-goog-api-key")})
        if self.path.startswith("/v1beta/models") and self.headers.get("x-goog-api-key") == GOOD_KEY:
            code, body = 200, {"models": [{"name": "models/fake-model"}], "nextPageToken": "x"}
        else:
            code, body = 400, {"error": {"code": 400, "message": "API key not valid. Please pass a valid API key.",
                                         "status": "INVALID_ARGUMENT"}}
        data = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


class Run:
    """A script with its stdin on a pseudo-terminal and stdout/stderr on
    pipes. `term` is what the terminal shows of the input (its echo)."""

    def __init__(self, argv, env, tty=True):
        self.out, self.err, self.term = bytearray(), bytearray(), bytearray()
        self.lock = threading.Lock()
        self.master = None
        if tty:
            self.master, slave = pty.openpty()
            stdin = slave
        else:
            stdin = subprocess.PIPE
        self.proc = subprocess.Popen(argv, stdin=stdin, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                     env=env, start_new_session=True)
        if tty:
            os.close(slave)
        self.threads = [threading.Thread(target=self._pump, args=(self.proc.stdout.fileno(), self.out), daemon=True),
                        threading.Thread(target=self._pump, args=(self.proc.stderr.fileno(), self.err), daemon=True)]
        if tty:
            self.threads.append(threading.Thread(target=self._pump, args=(self.master, self.term), daemon=True))
        for t in self.threads:
            t.start()

    def _pump(self, fd, buf):
        while True:
            try:
                chunk = os.read(fd, 4096)
            except OSError:
                return
            if not chunk:
                return
            with self.lock:
                buf.extend(chunk)

    def text(self):
        with self.lock:
            return (self.out + self.err).decode(errors="replace")

    def expect(self, needle, timeout=20):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if needle in self.text():
                return
            if self.proc.poll() is not None:
                time.sleep(0.2)
                if needle in self.text():
                    return
                raise AssertionError(f"exited {self.proc.returncode} before {needle!r}:\n{self.text()}")
            time.sleep(0.02)
        raise AssertionError(f"timed out waiting for {needle!r}:\n{self.text()}")

    def send(self, line):
        os.write(self.master, line.encode() + b"\r")

    def eof(self):
        os.write(self.master, b"\x04")

    def wait(self, timeout=60):
        rc = self.proc.wait(timeout)
        for t in self.threads[:2]:
            t.join(5)
        time.sleep(0.1)
        if self.master is not None:
            os.close(self.master)
        return rc


class GeminiKeySetupTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), StubGemini)
        threading.Thread(target=cls.server.serve_forever, daemon=True).start()
        cls.base = f"http://127.0.0.1:{cls.server.server_address[1]}"

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def setUp(self):
        StubGemini.requests = []
        self.tmp = tempfile.mkdtemp(prefix="voice-gemini-key-test.")
        self.addCleanup(shutil.rmtree, self.tmp)
        bindir = os.path.join(self.tmp, "bin")
        os.mkdir(bindir)
        real_curl = shutil.which("curl")
        self.assertIsNotNone(real_curl, "curl is required")
        for name, body in (("security", SECURITY), ("gcloud", GCLOUD), ("open", OPEN),
                           ("uname", UNAME), ("curl", curl_shim(real_curl))):
            path = os.path.join(bindir, name)
            with open(path, "w") as f:
                f.write(body)
            os.chmod(path, 0o755)
        # Guard: every tool the scripts run resolves to a shim, never the
        # real one (above all /usr/bin/security and the login Keychain).
        shim_path = os.pathsep.join([bindir, os.path.dirname(shutil.which("bash")), "/usr/bin", "/bin"])
        for name in ("security", "gcloud", "open", "uname", "curl"):
            self.assertEqual(shutil.which(name, path=shim_path), os.path.join(bindir, name), name)
        self.log = os.path.join(self.tmp, "argv.jsonl")
        self.store = os.path.join(self.tmp, "keychain.json")
        home = os.path.join(self.tmp, "home")
        os.mkdir(home)
        self.env = {
            "PATH": shim_path,
            "HOME": home, "TERM": "dumb", "LANG": "C",
            "STUB_LOG": self.log, "STUB_STORE": self.store,
            "STUB_GCLOUD_ACCOUNT": "operator@example.com", "STUB_GCLOUD_KEY": GOOD_KEY,
            "VOICE_GEMINI_API_BASE": self.base,
            "VOICE_GEMINI_VERIFY_ATTEMPTS": "2", "VOICE_GEMINI_VERIFY_DELAY": "0",
        }

    # -- helpers ---------------------------------------------------------

    def calls(self, tool=None):
        if not os.path.exists(self.log):
            return []
        with open(self.log) as f:
            entries = [json.loads(line) for line in f]
        return [e for e in entries if tool is None or e["tool"] == tool]

    def stored(self):
        if not os.path.exists(self.store):
            return {}
        with open(self.store) as f:
            return json.load(f)

    def assert_key_never_exposed(self, run, key):
        """Not on the terminal (echo), stdout, stderr, any child's argv, or
        any file but the simulated Keychain."""
        self.assertNotIn(key.encode(), bytes(run.term), "the key was echoed on the terminal")
        self.assertNotIn(key.encode(), bytes(run.out), "the key reached stdout")
        self.assertNotIn(key.encode(), bytes(run.err), "the key reached stderr")
        for call in self.calls():
            self.assertNotIn(key, " ".join(call["argv"]), f"the key is in {call['tool']}'s argv")
        for root, _, files in os.walk(self.tmp):
            for name in files:
                path = os.path.join(root, name)
                if path == self.store:
                    continue
                with open(path, "rb") as f:
                    self.assertNotIn(key.encode(), f.read(), f"the key is in {path}")
        for req in StubGemini.requests:
            self.assertNotIn(key, req["path"], "the key is in the request URL")

    def adds(self):
        return [c for c in self.calls("security") if c["argv"][:1] == ["-i"]]

    def load_with_loader(self):
        """The bench's loader reads the sealed key back into a child's
        environment; the child prints only the key's sha256."""
        child = "import hashlib, os; print(hashlib.sha256(os.environ['GEMINI_API_KEY'].encode()).hexdigest())"
        return subprocess.run([LOADER, "--", sys.executable, "-c", child], env=self.env,
                              capture_output=True, text=True, timeout=30)

    # -- URL route ---------------------------------------------------------

    def test_url_route_hides_input_verifies_seals_and_the_loader_reads_it_back(self):
        run = Run([SETUP], self.env)
        run.expect("Route [1=gcloud, 2=url]:")
        run.send("2")
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        rc = run.wait()
        self.assertEqual(rc, 0, run.text())
        self.assertIn("Gemini API key verified.", run.text())
        self.assertIn(f"Received a key of {len(GOOD_KEY)} characters", run.text())
        # Vacuity guard: the terminal did echo what was typed while echo was on.
        self.assertIn(b"2", bytes(run.term))
        self.assert_key_never_exposed(run, GOOD_KEY)
        # The browser was asked to open AI Studio's key page, and nothing else.
        self.assertEqual([c["argv"] for c in self.calls("open")], [["https://aistudio.google.com/apikey"]])
        # Verification: one request, key in the header.
        self.assertEqual(len(StubGemini.requests), 1)
        self.assertEqual(StubGemini.requests[0]["key"], GOOD_KEY)
        self.assertTrue(StubGemini.requests[0]["path"].startswith("/v1beta/models"))
        # Sealed in the chosen store under the documented item, read back.
        self.assertEqual(self.stored(), {f"{SERVICE}|{ACCOUNT}": GOOD_KEY})
        loaded = self.load_with_loader()
        self.assertEqual(loaded.returncode, 0, loaded.stderr)
        self.assertEqual(loaded.stdout.strip(), hashlib.sha256(GOOD_KEY.encode()).hexdigest())
        self.assertNotIn(GOOD_KEY, loaded.stdout + loaded.stderr)
        for call in self.calls():
            self.assertNotIn(GOOD_KEY, " ".join(call["argv"]))

    def test_a_rejected_key_is_never_sealed(self):
        run = Run([SETUP, "--route", "url", "--no-open"], self.env)
        for _ in range(3):
            run.expect("Paste the Gemini API key (input hidden):")
            before = run.text().count("Paste the Gemini API key")
            run.send(BAD_KEY)
            deadline = time.monotonic() + 20
            while run.text().count("rejected the key") < before and time.monotonic() < deadline:
                time.sleep(0.02)
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("API key not valid", run.text())
        self.assertIn("nothing was sealed", run.text())
        self.assertEqual(len(StubGemini.requests), 3)
        self.assertEqual(self.adds(), [], "security was asked to store a rejected key")
        self.assertEqual(self.stored(), {})
        self.assertEqual(self.calls("open"), [], "--no-open still opened a browser")
        self.assert_key_never_exposed(run, BAD_KEY)

    def test_a_malformed_key_is_neither_sent_nor_sealed(self):
        malformed = 'AIzaFAKE-not-a-secret" -w injected'
        run = Run([SETUP, "--route=url", "--no-open"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(malformed)
        run.expect("does not look like an API key")
        self.assertEqual(StubGemini.requests, [])
        # Vacuity guard: a well-formed key at the next prompt is accepted, so
        # the refusal was about the quote and spaces, not every key.
        run.send(GOOD_KEY)
        rc = run.wait()
        self.assertEqual(rc, 0, run.text())
        self.assertEqual([r["key"] for r in StubGemini.requests], [GOOD_KEY])
        self.assertEqual(self.stored(), {f"{SERVICE}|{ACCOUNT}": GOOD_KEY})
        self.assert_key_never_exposed(run, malformed)

    def test_input_closed_at_the_key_prompt_seals_nothing(self):
        run = Run([SETUP, "--route=url", "--no-open"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.eof()
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("input closed before a key was given", run.text())
        self.assertEqual(StubGemini.requests, [])
        self.assertEqual(self.adds(), [])

    def test_sealing_failure_is_reported_and_the_store_stays_empty(self):
        self.env["STUB_SECURITY_FAIL"] = "1"
        run = Run([SETUP, "--route", "url", "--no-open"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("Sealing the key in the Keychain failed", run.text())
        self.assertEqual(self.stored(), {})
        self.assert_key_never_exposed(run, GOOD_KEY)

    def test_a_seal_that_does_not_read_back_is_reported(self):
        self.env["STUB_SECURITY_DROP"] = "1"
        run = Run([SETUP, "--route", "url", "--no-open"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("does not read back as the key just sealed", run.text())
        self.assertNotIn("Sealed in your login Keychain", run.text())
        self.assertEqual(len(self.adds()), 1)
        self.assertEqual(self.stored(), {})
        self.assert_key_never_exposed(run, GOOD_KEY)

    def test_a_key_piped_without_a_terminal_is_refused(self):
        run = Run([SETUP, "--route", "url", "--no-open"], self.env, tty=False)
        run.proc.stdin.write(GOOD_KEY.encode() + b"\n")
        run.proc.stdin.close()
        rc = run.wait()
        self.assertEqual(rc, 1)
        self.assertIn("run this from a terminal", run.text())
        self.assertEqual(StubGemini.requests, [])
        self.assertEqual(self.calls(), [])

    def test_the_api_base_must_be_https_or_loopback(self):
        self.env["VOICE_GEMINI_API_BASE"] = "http://example.com"
        run = Run([SETUP, "--route", "url", "--no-open"], self.env)
        rc = run.wait()
        self.assertEqual(rc, 1)
        self.assertIn("VOICE_GEMINI_API_BASE must be", run.text())

    # -- gcloud route ------------------------------------------------------

    def gcloud_run(self):
        run = Run([SETUP, "--route", "gcloud"], self.env)
        run.expect("Type yes to continue:")
        text = run.text()
        self.assertIn("Active gcloud account: operator@example.com", text)
        self.assertIn("Project:               zahary-sandbox", text)
        self.assertIn("Billing:               ENABLED", text)
        self.assertIn("can incur charges", text)
        self.assertIn("free tier applies only to projects without billing", text)
        return run

    def creates(self):
        return [c for c in self.calls("gcloud") if c["argv"][:3] == ["services", "api-keys", "create"]]

    def test_gcloud_route_shows_account_and_project_and_aborts_without_confirmation(self):
        run = self.gcloud_run()
        run.send("no")
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("aborted without confirmation; nothing was created", run.text())
        self.assertEqual(self.creates(), [])
        self.assertEqual(self.stored(), {})
        # Only read-only gcloud commands ran.
        for call in self.calls("gcloud"):
            self.assertIn(call["argv"][:2], (["config", "get-value"], ["billing", "projects"], ["services", "list"]))

    def test_gcloud_route_aborts_when_the_confirmation_input_closes(self):
        run = self.gcloud_run()
        run.eof()
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertEqual(self.creates(), [])

    def test_gcloud_route_creates_a_restricted_key_verifies_and_seals_it(self):
        run = self.gcloud_run()
        run.send("yes")
        rc = run.wait()
        self.assertEqual(rc, 0, run.text())
        [create] = self.creates()
        argv = create["argv"]
        self.assertIn(f"--api-target=service={API_SERVICE}", argv)
        self.assertEqual(argv[argv.index("--project") + 1], "zahary-sandbox")
        key_id = argv[argv.index("--key-id") + 1]
        [get] = [c for c in self.calls("gcloud") if c["argv"][:3] == ["services", "api-keys", "get-key-string"]]
        self.assertEqual(get["argv"][3], f"projects/zahary-sandbox/locations/global/keys/{key_id}")
        # gcloud's file log would record the key string: off for every call.
        for call in self.calls("gcloud"):
            self.assertEqual(call["file_logging_disabled"], "true", call["argv"])
        # The create's stderr carried the key (as the real one does) and was not shown.
        self.assertNotIn("keyString", run.text())
        self.assert_key_never_exposed(run, GOOD_KEY)
        self.assertEqual([r["key"] for r in StubGemini.requests], [GOOD_KEY])
        self.assertEqual(self.stored(), {f"{SERVICE}|{ACCOUNT}": GOOD_KEY})
        loaded = self.load_with_loader()
        self.assertEqual(loaded.stdout.strip(), hashlib.sha256(GOOD_KEY.encode()).hexdigest())

    def test_gcloud_route_verification_failure_refuses_to_seal(self):
        self.env["STUB_GCLOUD_KEY"] = BAD_KEY
        run = self.gcloud_run()
        run.send("y")
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("did not pass verification; nothing was sealed", run.text())
        self.assertIn("gcloud services api-keys delete projects/zahary-sandbox/locations/global/keys/", run.text())
        self.assertEqual(len(StubGemini.requests), 2)  # VOICE_GEMINI_VERIFY_ATTEMPTS
        self.assertEqual(self.adds(), [])
        self.assertEqual(self.stored(), {})
        self.assert_key_never_exposed(run, BAD_KEY)

    def test_gcloud_route_refuses_a_malformed_key_string(self):
        # Whatever gcloud returns goes into the `security -i` line, so it
        # must pass the same format check as a pasted key.
        self.env["STUB_GCLOUD_KEY"] = 'AIzaFAKE-not-a-secret" -w injected'
        run = self.gcloud_run()
        run.send("yes")
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("could not read the new key's string; nothing was sealed", run.text())
        self.assertEqual(StubGemini.requests, [])
        self.assertEqual(self.adds(), [])
        self.assertEqual(self.stored(), {})

    def test_gcloud_route_stops_before_creating_when_the_api_is_disabled(self):
        self.env["STUB_GCLOUD_API_DISABLED"] = "1"
        run = Run([SETUP, "--route", "gcloud"], self.env)
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn(f"gcloud services enable {API_SERVICE} --project zahary-sandbox", run.text())
        self.assertNotIn("Type yes to continue", run.text())
        self.assertEqual(self.creates(), [])

    # -- loader ------------------------------------------------------------

    def test_the_loader_fails_without_a_sealed_key_and_runs_nothing(self):
        marker = os.path.join(self.tmp, "ran")
        result = subprocess.run([LOADER, "touch", marker], env=self.env, capture_output=True, text=True,
                                timeout=30)
        self.assertEqual(result.returncode, 1)
        self.assertIn("just voice-gemini-key-setup", result.stderr)
        self.assertFalse(os.path.exists(marker))

    def test_the_loader_keeps_an_explicit_key(self):
        with open(self.store, "w") as f:
            json.dump({f"{SERVICE}|{ACCOUNT}": GOOD_KEY}, f)
        self.env["GEMINI_API_KEY"] = BAD_KEY
        loaded = self.load_with_loader()
        self.assertEqual(loaded.stdout.strip(), hashlib.sha256(BAD_KEY.encode()).hexdigest())
        self.assertEqual(self.calls("security"), [])


if __name__ == "__main__":
    unittest.main()
