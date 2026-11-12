# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""`just voice-gemini-key-setup` (keys/gemini-key-setup) and the bench's
reader (keys/gemini-key.sh through keys/with-gemini-key), end to end, with a
fake key (VMP-M8).

    python3 -m unittest discover -s PoC/voice-mode/keys/tests

Standard library unittest, like wake-and-voice-id/tests: the scripts under
test are bash and need no dev shell, venv or model.

What runs for real: the bash scripts, bash's `read -s` on a real
pseudo-terminal (so "hidden input" is the terminal's own echo being off, read
back from the terminal's master side), the real curl, which sends the
verification request over real HTTP, and the real filesystem: the key file,
its directory and their modes, symbolic links included, live in the test's
temporary HOME. Every other child process the scripts start is a recording
shim that logs its argv, so the tests can assert that the key is on no
command line.

Doubles, and why each is justified:
- A local HTTP server (127.0.0.1, port 0) stands in for the Gemini API
  (generativelanguage.googleapis.com). The real one needs a real key, the
  network and an account, and must never see a test's fake key; the stub
  accepts exactly one fake key and rejects others the way Google does
  (HTTP 400, "API key not valid"), and records the request so the tests can
  check that the key travelled in the x-goog-api-key header and not the URL.
  The scripts accept this base URL only for loopback (VOICE_GEMINI_API_BASE).
- infra's sealing script (scripts/dev-credentials/seal-agent-harbor-voice.sh
  under MCL_INFRA_DIR) is a stub in a scratch "infra checkout". The real one
  encrypts to the team's age recipients and writes a ciphertext into an
  infra working tree; a test must not need infra, the team's keys or age,
  and must never seal a fake key where it could be committed. The stub keeps
  the real script's contract (metacraft-labs/infra#2305 at 4e21a4e2): it
  refuses arguments; refuses an existing gemini-api-key.age before reading
  stdin unless FORCE=1; reads the first line of stdin, a trailing newline
  allowed; refuses a key not matching ^AIza[0-9A-Za-z_-]{35}$; writes the
  .age file (a placeholder holding the key's digest, never the key); and
  prints only the path and the key's length. It logs its argv, its working
  directory, FORCE and the sha256 and length of what it read on stdin, never
  the value, so the tests can prove the key arrived on stdin and not in
  argv. STUB_SEAL_FAIL makes it fail; STUB_SEAL_ECHO makes it echo its
  input, to prove the recipe redacts a sealing script's output.
- `age`, `jq` and `nix-instantiate` are tripwires: the recipe only checks
  that they are on PATH (the real sealing script runs them), and the stub
  never runs them, so a call fails the test.
- `security` is a tripwire, not a store: the Keychain path is gone, and the
  shim fails loudly if anything runs it. tearDown asserts it was never
  called, in every test. setUp asserts that every tool the scripts could run
  resolves to its shim on the PATH they are given, so no test can reach
  /usr/bin/security or the operator's login Keychain.
- `gcloud` is a stub: the real `services api-keys create` creates a real key
  in a real project, and the real `get-key-string` returns a real key. The
  stub answers the read-only queries (account, access token, billing,
  enabled services, the project's API keys) and, like the real create,
  prints the new key string on stderr (googlecloudsdk
  services_util.PrintOperationWithResponse), so the tests prove the script
  hides it. STUB_GCLOUD_KEYS lists the keys `api-keys list` reports, as
  "<id>=<display name>" separated by ";", to test reuse of an existing key.
  It also records whether gcloud's file logging was disabled for each call,
  and whether its stdin was a terminal (a gcloud that cannot prompt must
  not get one).
  A stubbed gcloud is also the only way to test an expired login: a real
  one needs a real Google account whose login has expired or needs
  reauthentication, which no test can arrange, and the real
  `print-access-token` puts a real token on stdout. STUB_GCLOUD_AUTH makes
  `auth print-access-token` answer as gcloud does when the login works
  (a fake token on stdout), needs reauthentication, or has no credentials,
  with gcloud's own error text (googlecloudsdk/core/credentials/
  exceptions.py and google_auth_credentials.py), or fails for another
  reason; STUB_GCLOUD_REAUTH_ON names a later command (billing, services,
  list or create) that fails with the reauthentication error after the
  check passed, as when the login expires between two calls;
  STUB_GCLOUD_ERROR_TAIL makes the reauthentication error long, to prove the
  script stops with its login status however much gcloud says.
- `open` is a stub so no browser is ever opened.
"""

import hashlib
import http.server
import json
import os
import pty
import re
import shutil
import signal
import stat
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
RUN_SH = os.path.join(os.path.dirname(KEYS), "conductor", "run.sh")

GOOD_KEY = "AIzaFAKE-test-key-not-a-secret-01234567"
OTHER_KEY = "AIzaFAKE-other-key-not-a-secret98765432"
FAKE_TOKEN = "ya29.FAKE-access-token-not-a-secret-0123456789"
BAD_KEY = "AIzaFAKE-rejected-key-not-a-secret-0000"
API_SERVICE = "generativelanguage.googleapis.com"
SET = "agent-harbor-voice"
KEY_FILE = "gemini-api-key"
SEAL_REL = "scripts/dev-credentials/seal-agent-harbor-voice.sh"
SEALED_REL = "secrets/dev-credentials/agent-harbor-voice/gemini-api-key.age"
# infra's sealing script's key format (seal-agent-harbor-voice.sh --pattern).
INFRA_KEY_PATTERN = r"^AIza[0-9A-Za-z_-]{35}$"
EXISTING_ID = "ah-voice-poc-gemini-20261112180407"
DISPLAY = "Agent Harbor voice PoC (VMP-M8)"


def sha(value):
    return hashlib.sha256(value.encode()).hexdigest()


# Each shim logs {"tool", "argv", "file_logging_disabled", "stdin_tty",
# "cwd"} as one JSON line.
SHIM_HEAD = f"""#!{sys.executable}
import json, os, sys
def log(**extra):
    entry = {{"tool": os.path.basename(sys.argv[0]), "argv": sys.argv[1:],
        "file_logging_disabled": os.environ.get("CLOUDSDK_CORE_DISABLE_FILE_LOGGING"),
        "stdin_tty": os.isatty(0), "cwd": os.getcwd()}}
    entry.update(extra)
    with open(os.environ["STUB_LOG"], "a") as f:
        f.write(json.dumps(entry) + "\\n")
"""

# The Keychain path is removed: any `security` call is a failure.
SECURITY = SHIM_HEAD + r"""
log()
print("security tripwire: the voice PoC must not use the Keychain", file=sys.stderr)
sys.exit(97)
"""

# infra's sealing script, with the real one's contract (header): records
# what reached it on stdin by digest only.
SEAL = SHIM_HEAD + r"""
import hashlib, re
if len(sys.argv) > 1:
    log(refused="arguments")
    print("dev-credentials: takes no arguments (not printed); pipe the key to stdin", file=sys.stderr)
    sys.exit(1)
infra = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
dest = os.path.join(infra, "secrets", "dev-credentials", "agent-harbor-voice", "gemini-api-key.age")
if os.path.lexists(dest) and os.environ.get("FORCE", "0") != "1":
    log(refused="exists", force=os.environ.get("FORCE"))
    print(f"dev-credentials: {dest} exists; FORCE=1 replaces it (after a key rotation)", file=sys.stderr)
    sys.exit(1)
data = sys.stdin.read()
value = data.split("\n", 1)[0].rstrip("\r")
log(stdin_sha256=hashlib.sha256(value.encode()).hexdigest(), stdin_len=len(data),
    stdin_lines=data.count("\n"), force=os.environ.get("FORCE"))
if os.environ.get("STUB_SEAL_ECHO"):
    print("sealing " + value)
if os.environ.get("STUB_SEAL_FAIL"):
    print("seal-agent-harbor-voice.sh: age: no recipients for set agent-harbor-voice", file=sys.stderr)
    sys.exit(1)
if not re.fullmatch(r"AIza[0-9A-Za-z_-]{35}", value):
    print("dev-credentials: the key does not match --pattern (not printed); nothing was sealed", file=sys.stderr)
    sys.exit(1)
os.makedirs(os.path.dirname(dest), exist_ok=True)
with open(dest, "w") as f:
    f.write("stub ciphertext of " + hashlib.sha256(value.encode()).hexdigest() + "\n")
print(f"sealed a {len(value)}-character key as agent-harbor-voice/gemini-api-key; commit agent-harbor-voice/gemini-api-key.age")
"""

# The sealing script's tools: only looked up on PATH by the recipe.
TOOL_TRIPWIRE = SHIM_HEAD + r"""
log()
print("tripwire: the stubbed sealing script never runs this tool", file=sys.stderr)
sys.exit(98)
"""
SEAL_TOOLS = ("age", "jq", "nix-instantiate")

GCLOUD = SHIM_HEAD + r"""
log()
a = sys.argv[1:]
# gcloud's own error texts (googlecloudsdk/core/credentials/exceptions.py:
# TokenRefreshReauthError over google_auth_credentials.py's ReauthFailError,
# and NoActiveAccountException; store.py: NoCredentialsForAccountException).
def reauth(cmd):
    print("ERROR: (gcloud.%s) There was a problem reauthenticating while refreshing your current auth tokens: "
          "Reauthentication failed. cannot prompt during non-interactive execution.\n"
          "Please retry your command or run:\n\n  $ gcloud auth login\n\nto obtain new credentials." % cmd,
          file=sys.stderr)
    # STUB_GCLOUD_ERROR_TAIL: that many more bytes of error output, as a long
    # trace at debug verbosity would add, far beyond a pipe's buffer.
    tail = int(os.environ.get("STUB_GCLOUD_ERROR_TAIL", "0"))
    while tail > 0:
        sys.stderr.write("DEBUG: more of gcloud's error output\n")
        tail -= 36
    sys.exit(1)
def no_credentials(cmd):
    print("ERROR: (gcloud.%s) Your current active account [%s] does not have any valid credentials\n"
          "Please run:\n\n  $ gcloud auth login\n\nto obtain new credentials."
          % (cmd, os.environ["STUB_GCLOUD_ACCOUNT"]), file=sys.stderr)
    sys.exit(1)
reauth_on = os.environ.get("STUB_GCLOUD_REAUTH_ON", "")
if a[:3] == ["config", "get-value", "account"]:
    print(os.environ["STUB_GCLOUD_ACCOUNT"])
elif a[:2] == ["auth", "print-access-token"]:
    auth = os.environ.get("STUB_GCLOUD_AUTH", "ok")
    if auth == "reauth":
        reauth("auth.print-access-token")
    elif auth == "no-credentials":
        no_credentials("auth.print-access-token")
    elif auth == "network":
        print("ERROR: (gcloud.auth.print-access-token) HTTPSConnectionPool(host='oauth2.googleapis.com', port=443): "
              "Max retries exceeded", file=sys.stderr)
        sys.exit(1)
    print(os.environ["STUB_GCLOUD_TOKEN"])
elif a[:3] == ["billing", "projects", "describe"]:
    if reauth_on == "billing":
        reauth("billing.projects.describe")
    if os.environ.get("STUB_GCLOUD_BILLING_DENIED"):
        print("ERROR: (gcloud.billing.projects.describe) PERMISSION_DENIED: The caller does not have permission",
              file=sys.stderr)
        sys.exit(1)
    print("WARNING: a harmless notice on stderr", file=sys.stderr)
    print("True")
elif a[:2] == ["services", "list"]:
    if reauth_on == "services":
        reauth("services.list")
    if not os.environ.get("STUB_GCLOUD_API_DISABLED"):
        print("generativelanguage.googleapis.com")
elif a[:3] == ["services", "api-keys", "list"]:
    if reauth_on == "list":
        reauth("services.api-keys.list")
    # As the real list with --format='value(name,displayName)': the resource
    # name (with the project NUMBER) and the display name, tab-separated.
    for entry in filter(None, os.environ.get("STUB_GCLOUD_KEYS", "").split(";")):
        key_id, display = entry.split("=", 1)
        print("projects/123456789/locations/global/keys/%s\t%s" % (key_id, display))
elif a[:3] == ["services", "api-keys", "create"]:
    if reauth_on == "create":
        reauth("services.api-keys.create")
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

OPEN = SHIM_HEAD + "log()\n"


def curl_shim(real_curl):
    return SHIM_HEAD + f"log()\nos.execv({real_curl!r}, [{real_curl!r}] + sys.argv[1:])\n"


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
        try:
            rc = self.proc.wait(timeout)
        except subprocess.TimeoutExpired:
            # A script stuck at a prompt the test did not expect: end its
            # session (start_new_session) so no test leaves it behind.
            os.killpg(self.proc.pid, signal.SIGKILL)
            self.proc.wait(10)
            raise AssertionError(f"timed out after {timeout} s:\n{self.text()}")
        for t in self.threads[:2]:
            t.join(5)
        time.sleep(0.1)
        if self.master is not None:
            os.close(self.master)
        return rc




class KeysTestBase(unittest.TestCase):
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
        # realpath: macOS's TMPDIR is under /var, a link to /private/var, and
        # the seal stub reports its cwd resolved.
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="voice-gemini-key-test."))
        self.addCleanup(shutil.rmtree, self.tmp)
        bindir = os.path.join(self.tmp, "bin")
        os.mkdir(bindir)
        real_curl = shutil.which("curl")
        self.assertIsNotNone(real_curl, "curl is required")
        for name, body in (("security", SECURITY), ("gcloud", GCLOUD), ("open", OPEN),
                           ("curl", curl_shim(real_curl))) + tuple((t, TOOL_TRIPWIRE) for t in SEAL_TOOLS):
            self.write_exe(os.path.join(bindir, name), body)
        # Guard: every tool the scripts run resolves to a shim, never the
        # real one (above all /usr/bin/security and the login Keychain).
        shim_path = os.pathsep.join([bindir, os.path.dirname(shutil.which("bash")), "/usr/bin", "/bin"])
        for name in ("security", "gcloud", "open", "curl") + SEAL_TOOLS:
            self.assertEqual(shutil.which(name, path=shim_path), os.path.join(bindir, name), name)
        # A scratch infra checkout holding only the stubbed sealing script.
        self.infra = os.path.join(self.tmp, "infra")
        self.seal_script = os.path.join(self.infra, SEAL_REL)
        os.makedirs(os.path.dirname(self.seal_script))
        self.write_exe(self.seal_script, SEAL)
        self.log = os.path.join(self.tmp, "argv.jsonl")
        self.home = os.path.join(self.tmp, "home")
        os.mkdir(self.home)
        self.key_dir = os.path.join(self.home, ".config", "metacraft", "dev-credentials", SET)
        self.key_path = os.path.join(self.key_dir, KEY_FILE)
        self.env = {
            "PATH": shim_path,
            "HOME": self.home, "TERM": "dumb", "LANG": "C",
            "STUB_LOG": self.log,
            "STUB_GCLOUD_ACCOUNT": "operator@example.com", "STUB_GCLOUD_KEY": GOOD_KEY,
            "STUB_GCLOUD_TOKEN": FAKE_TOKEN,
            "VOICE_GEMINI_API_BASE": self.base,
            "VOICE_GEMINI_VERIFY_ATTEMPTS": "2", "VOICE_GEMINI_VERIFY_DELAY": "0",
            "MCL_INFRA_DIR": self.infra,
        }

    def tearDown(self):
        # The Keychain path is gone: no test may reach `security` at all.
        self.assertEqual(self.calls("security"), [], "something ran security (the Keychain path)")
        for tool in SEAL_TOOLS:
            self.assertEqual(self.calls(tool), [], f"something ran {tool}")

    # -- helpers ---------------------------------------------------------

    @staticmethod
    def write_exe(path, body):
        with open(path, "w") as f:
            f.write(body)
        os.chmod(path, 0o755)

    def calls(self, tool=None):
        if not os.path.exists(self.log):
            return []
        with open(self.log) as f:
            entries = [json.loads(line) for line in f]
        return [e for e in entries if tool is None or e["tool"] == tool]

    def seals(self):
        return self.calls("seal-agent-harbor-voice.sh")

    def assert_sealed(self, key):
        """infra's script ran once, in the infra checkout, with no argument,
        and got exactly the key, as one line, on stdin."""
        [seal] = self.seals()
        self.assertEqual(seal["argv"], [], "the sealing script got arguments")
        self.assertEqual(seal["cwd"], self.infra)
        self.assertFalse(seal["stdin_tty"])
        self.assertEqual(seal["stdin_sha256"], sha(key))
        self.assertEqual(seal["stdin_lines"], 1)
        self.assertEqual(seal["stdin_len"], len(key) + 1, "not exactly one newline-terminated line")
        self.assertRegex(key, INFRA_KEY_PATTERN)
        self.assertTrue(os.path.exists(os.path.join(self.infra, SEALED_REL)))

    def write_key_file(self, content, dir_mode=0o700, file_mode=0o600, key_dir=None):
        key_dir = key_dir or self.key_dir
        os.makedirs(key_dir, exist_ok=True)
        os.chmod(key_dir, dir_mode)
        path = os.path.join(key_dir, KEY_FILE)
        with open(path, "w") as f:
            f.write(content)
        os.chmod(path, file_mode)
        return path

    def assert_key_never_exposed(self, run, key, allowed_file=None):
        """Not on the terminal (echo), stdout, stderr, any child's argv, the
        request URL, or any file but `allowed_file` (the key file of
        --store local-file)."""
        if run is not None:
            self.assertNotIn(key.encode(), bytes(run.term), "the key was echoed on the terminal")
            self.assertNotIn(key.encode(), bytes(run.out), "the key reached stdout")
            self.assertNotIn(key.encode(), bytes(run.err), "the key reached stderr")
        for call in self.calls():
            self.assertNotIn(key, " ".join(call["argv"]), f"the key is in {call['tool']}'s argv")
        for root, _, files in os.walk(self.tmp):
            for name in files:
                path = os.path.join(root, name)
                if path == allowed_file:
                    continue
                with open(path, "rb") as f:
                    self.assertNotIn(key.encode(), f.read(), f"the key is in {path}")
        for req in StubGemini.requests:
            self.assertNotIn(key, req["path"], "the key is in the request URL")

    def load(self, env=None, extra_env=None):
        """The bench's loader reads the key file into a child's environment;
        the child prints only digests, never the key."""
        child = ("import hashlib, os\n"
                 "for n in ('GEMINI_API_KEY', 'GOOGLE_API_KEY'):\n"
                 "    v = os.environ.get(n)\n"
                 "    print(n, hashlib.sha256(v.encode()).hexdigest() if v is not None else 'unset')\n")
        env = dict(env or self.env)
        env.update(extra_env or {})
        return subprocess.run([LOADER, "--", sys.executable, "-c", child], env=env,
                              capture_output=True, text=True, timeout=30)

    def assert_loads(self, key, **kw):
        result = self.load(**kw)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"GEMINI_API_KEY {sha(key)}", result.stdout)
        self.assertNotIn(key, result.stdout + result.stderr)
        return result


class SetupUrlRouteTest(KeysTestBase):
    def test_url_route_hides_input_verifies_and_pipes_the_key_to_infras_sealing_script(self):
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
        self.assertEqual([c["argv"] for c in self.calls("open")], [["https://aistudio.google.com/apikey"]])
        self.assertEqual(len(StubGemini.requests), 1)
        self.assertEqual(StubGemini.requests[0]["key"], GOOD_KEY)
        self.assertTrue(StubGemini.requests[0]["path"].startswith("/v1beta/models"))
        self.assert_sealed(GOOD_KEY)
        # The script's own line (path and length only) is shown, and the next
        # step says the .age file must reach infra's live by a pull request.
        self.assertIn(f"sealed a {len(GOOD_KEY)}-character key as {SET}/{KEY_FILE}", run.text())
        self.assertIn("Next step (nothing here does it for you)", run.text())
        self.assertIn(os.path.join(self.infra, SEALED_REL), run.text())
        self.assertIn("open a pull request into live", run.text())
        self.assertIn(self.key_path, run.text())
        # Sealing into infra writes nothing on this host.
        self.assertFalse(os.path.lexists(self.key_path))
        # The url route never touches gcloud.
        self.assertEqual(self.calls("gcloud"), [])

    def test_a_relative_infra_dir_finds_and_runs_the_sealing_script(self):
        # The recipe changes into the checkout before running the script, so
        # the script's path must not depend on the directory it started in.
        self.env["MCL_INFRA_DIR"] = os.path.relpath(self.infra)
        run = Run([SETUP, "--route", "url", "--no-open"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        self.assertEqual(run.wait(), 0, run.text())
        self.assert_sealed(GOOD_KEY)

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
        self.assertIn("nothing was sealed or written", run.text())
        self.assertEqual(len(StubGemini.requests), 3)
        self.assertEqual(self.seals(), [], "a rejected key reached the sealing script")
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
        self.assert_sealed(GOOD_KEY)
        self.assert_key_never_exposed(run, malformed)

    def test_input_closed_at_the_key_prompt_seals_nothing(self):
        run = Run([SETUP, "--route=url", "--no-open"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.eof()
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("input closed before a key was given", run.text())
        self.assertEqual(StubGemini.requests, [])
        self.assertEqual(self.seals(), [])

    def test_a_failing_sealing_script_is_reported(self):
        self.env["STUB_SEAL_FAIL"] = "1"
        run = Run([SETUP, "--route", "url", "--no-open"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("infra's sealing script failed (exit status 1)", run.text())
        self.assertIn("age: no recipients", run.text())  # the script's own reason is shown
        self.assertIn("the key was verified but not sealed", run.text())
        self.assertNotIn("Next step", run.text())
        self.assert_key_never_exposed(run, GOOD_KEY)

    def test_a_sealing_script_that_echoes_its_input_cannot_print_the_key(self):
        self.env["STUB_SEAL_ECHO"] = "1"
        run = Run([SETUP, "--route", "url", "--no-open"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        rc = run.wait()
        self.assertEqual(rc, 0, run.text())
        # Vacuity guard: the stub's echo line reached the output, redacted.
        self.assertIn("sealing <redacted>", run.text())
        self.assert_key_never_exposed(run, GOOD_KEY)

    def test_a_missing_sealing_script_stops_before_any_key_is_obtained(self):
        self.env["MCL_INFRA_DIR"] = os.path.join(self.tmp, "no-infra-here")
        run = Run([SETUP, "--route", "gcloud", "--project", "agent-harbor-voice-poc"], self.env)
        rc = run.wait()
        text = run.text()
        self.assertEqual(rc, 4, text)
        self.assertIn(os.path.join(self.tmp, "no-infra-here", SEAL_REL), text)
        self.assertIn("MCL_INFRA_DIR=<path to your metacraft-labs/infra checkout> "
                      "just voice-gemini-key-setup --route gcloud --project agent-harbor-voice-poc", text)
        self.assertIn("just voice-gemini-key-setup --route gcloud --project agent-harbor-voice-poc --store local-file",
                      text)
        self.assertIn("Nothing was created, read or sealed", text)
        self.assertEqual(self.calls(), [], "a tool ran before the sealing script was found")
        self.assertEqual(StubGemini.requests, [])

    def test_an_already_sealed_key_stops_before_any_key_is_obtained(self):
        sealed = os.path.join(self.infra, SEALED_REL)
        os.makedirs(os.path.dirname(sealed))
        with open(sealed, "w") as f:
            f.write("an earlier ciphertext\n")
        run = Run([SETUP, "--route", "gcloud", "--project", "agent-harbor-voice-poc"], self.env)
        rc = run.wait()
        text = run.text()
        self.assertEqual(rc, 1, text)
        self.assertIn(sealed, text)
        self.assertIn("FORCE=1 just voice-gemini-key-setup --route gcloud --project agent-harbor-voice-poc", text)
        self.assertIn("Nothing was created, read or sealed", text)
        self.assertEqual(self.calls(), [], "a tool ran before the existing seal was noticed")
        self.assertEqual(StubGemini.requests, [])
        with open(sealed) as f:
            self.assertEqual(f.read(), "an earlier ciphertext\n")

    def test_force_reaches_the_sealing_script_and_replaces_the_seal(self):
        sealed = os.path.join(self.infra, SEALED_REL)
        os.makedirs(os.path.dirname(sealed))
        with open(sealed, "w") as f:
            f.write("an earlier ciphertext\n")
        self.env["FORCE"] = "1"
        run = Run([SETUP, "--route", "url", "--no-open"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        rc = run.wait()
        self.assertEqual(rc, 0, run.text())
        self.assert_sealed(GOOD_KEY)
        self.assertEqual(self.seals()[0]["force"], "1")
        with open(sealed) as f:
            self.assertEqual(f.read(), f"stub ciphertext of {sha(GOOD_KEY)}\n")
        self.assert_key_never_exposed(run, GOOD_KEY)

    def test_a_missing_sealing_tool_stops_before_any_key_is_obtained(self):
        os.remove(os.path.join(self.tmp, "bin", "age"))
        self.assertIsNone(shutil.which("age", path=self.env["PATH"]), "a real age is on the test PATH")
        run = Run([SETUP, "--route", "url", "--no-open"], self.env)
        rc = run.wait()
        text = run.text()
        self.assertEqual(rc, 4, text)
        self.assertIn("needs age on PATH", text)
        self.assertIn(f"nix develop {self.infra} -c just voice-gemini-key-setup --route url --no-open", text)
        self.assertEqual(self.calls(), [], "a tool ran before the missing tool was noticed")
        self.assertEqual(StubGemini.requests, [])

    def test_the_default_infra_checkout_is_under_home(self):
        # Without MCL_INFRA_DIR the script is looked for in ~/m/dev/infra.
        del self.env["MCL_INFRA_DIR"]
        run = Run([SETUP, "--route", "url", "--no-open"], self.env)
        rc = run.wait()
        self.assertEqual(rc, 4, run.text())
        self.assertIn(os.path.join(self.home, "m", "dev", "infra", SEAL_REL), run.text())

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

    def test_bad_options_are_refused(self):
        for argv, message in ((["--store", "keychain"], "--store must be infra or local-file"),
                              (["--route", "url", "--key-id", EXISTING_ID], "belong to the gcloud route"),
                              (["--key-id", EXISTING_ID, "--new-key"], "exclude each other"),
                              (["--key-id", "Bad Id"], "--key-id is not an API key ID")):
            with self.subTest(argv=argv):
                run = Run([SETUP] + argv, self.env)
                rc = run.wait()
                self.assertEqual(rc, 1, run.text())
                self.assertIn(message, run.text())
        self.assertEqual(self.calls(), [])

    def test_help_documents_the_exit_statuses_and_the_key_file(self):
        result = subprocess.run([SETUP, "--help"], env=self.env, capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0)
        for needle in ("Exit status:", "  0  ", "  1  ", "  3  ", "  4  ", self.key_path,
                       "AGENT_HARBOR_VOICE_CREDENTIALS_DIR", SEAL_REL, "--store <infra|local-file>",
                       "--key-id", "--new-key", 'display name starting "Agent Harbor voice PoC"'):
            self.assertIn(needle, result.stdout)


class SetupLocalFileTest(KeysTestBase):
    def test_local_file_writes_the_key_0600_in_a_0700_directory_and_the_loader_reads_it(self):
        # No infra needed at all for a third-party developer.
        self.env["MCL_INFRA_DIR"] = os.path.join(self.tmp, "no-infra-here")
        run = Run([SETUP, "--route", "url", "--no-open", "--store", "local-file"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        rc = run.wait()
        self.assertEqual(rc, 0, run.text())
        self.assertIn(f"Wrote the key to {self.key_path} (mode 0600, directory 0700).", run.text())
        self.assertEqual(stat.S_IMODE(os.stat(self.key_dir).st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(os.stat(self.key_path).st_mode), 0o600)
        with open(self.key_path) as f:
            self.assertEqual(f.read(), GOOD_KEY + "\n")
        self.assertEqual(os.listdir(self.key_dir), [KEY_FILE], "a temporary file was left behind")
        self.assertEqual(self.seals(), [])
        self.assert_key_never_exposed(run, GOOD_KEY, allowed_file=self.key_path)
        self.assert_loads(GOOD_KEY)

    def test_local_file_never_replaces_an_existing_file(self):
        self.write_key_file(OTHER_KEY + "\n")
        run = Run([SETUP, "--route=url", "--no-open", "--store=local-file"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn(f"{self.key_path} already exists; it was left as it is", run.text())
        with open(self.key_path) as f:
            self.assertEqual(f.read(), OTHER_KEY + "\n")
        self.assert_key_never_exposed(run, GOOD_KEY, allowed_file=None)

    def test_local_file_never_writes_through_a_deployed_link(self):
        # A link like the one infra's module deploys, to a copy elsewhere.
        target_dir = os.path.join(self.tmp, "agenix")
        os.makedirs(target_dir)
        target = os.path.join(target_dir, KEY_FILE)
        with open(target, "w") as f:
            f.write(OTHER_KEY + "\n")
        os.makedirs(self.key_dir, mode=0o700)
        os.symlink(target, self.key_path)
        run = Run([SETUP, "--route=url", "--no-open", "--store=local-file"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        self.assertEqual(run.wait(), 1, run.text())
        with open(target) as f:
            self.assertEqual(f.read(), OTHER_KEY + "\n")
        self.assert_key_never_exposed(run, GOOD_KEY)

    def test_local_file_honours_the_override_directory(self):
        override = os.path.join(self.tmp, "elsewhere", "voice-creds")
        self.env["AGENT_HARBOR_VOICE_CREDENTIALS_DIR"] = override
        run = Run([SETUP, "--route=url", "--no-open", "--store=local-file"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        self.assertEqual(run.wait(), 0, run.text())
        path = os.path.join(override, KEY_FILE)
        self.assertEqual(stat.S_IMODE(os.stat(path).st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(os.stat(override).st_mode), 0o700)
        self.assertFalse(os.path.lexists(self.key_path))
        self.assert_key_never_exposed(run, GOOD_KEY, allowed_file=path)


class SetupGcloudRouteTest(KeysTestBase):
    def gcloud_run(self, *extra):
        run = Run([SETUP, "--route", "gcloud", *extra], self.env)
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

    def key_string_reads(self):
        return [c["argv"][3] for c in self.calls("gcloud") if c["argv"][:3] == ["services", "api-keys", "get-key-string"]]

    def gcloud_cmds(self):
        """Each gcloud call as its first words, in order."""
        return [c["argv"][:3] if c["argv"][:2] == ["services", "api-keys"] else c["argv"][:2]
                for c in self.calls("gcloud")]

    def test_gcloud_route_shows_account_and_project_and_aborts_without_confirmation(self):
        run = self.gcloud_run()
        run.send("no")
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("aborted without confirmation; nothing was created", run.text())
        self.assertEqual(self.creates(), [])
        self.assertEqual(self.seals(), [])
        # Only read-only gcloud commands ran.
        self.assertEqual(self.gcloud_cmds(), [["config", "get-value"], ["auth", "print-access-token"],
                                              ["billing", "projects"], ["services", "list"],
                                              ["services", "api-keys", "list"]])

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
        self.assertEqual(argv[argv.index("--display-name") + 1], DISPLAY)
        key_id = argv[argv.index("--key-id") + 1]
        self.assertEqual(self.key_string_reads(), [f"projects/zahary-sandbox/locations/global/keys/{key_id}"])
        # gcloud's file log would record the key string: off for every call.
        for call in self.calls("gcloud"):
            self.assertEqual(call["file_logging_disabled"], "true", call["argv"])
        # The create's stderr carried the key (as the real one does) and was not shown.
        self.assertNotIn("keyString", run.text())
        self.assert_key_never_exposed(run, GOOD_KEY)
        self.assertEqual([r["key"] for r in StubGemini.requests], [GOOD_KEY])
        self.assert_sealed(GOOD_KEY)

    def test_an_existing_key_is_reused_not_created(self):
        # The project already has this recipe's key, and an unrelated one.
        self.env["STUB_GCLOUD_KEYS"] = f"other-key=Some other key;{EXISTING_ID}={DISPLAY}"
        self.env["STUB_GCLOUD_KEY"] = GOOD_KEY
        run = Run([SETUP, "--route", "gcloud"], self.env)
        rc = run.wait()
        text = run.text()
        self.assertEqual(rc, 0, text)
        self.assertIn(f"Reusing the existing API key {EXISTING_ID} in project zahary-sandbox", text)
        self.assertNotIn("Type yes to continue", text)
        self.assertEqual(self.creates(), [], "a second key was created")
        self.assertEqual(self.key_string_reads(), [f"projects/123456789/locations/global/keys/{EXISTING_ID}"])
        [listing] = [c for c in self.calls("gcloud") if c["argv"][:3] == ["services", "api-keys", "list"]]
        self.assertEqual(listing["argv"][listing["argv"].index("--project") + 1], "zahary-sandbox")
        self.assertEqual([r["key"] for r in StubGemini.requests], [GOOD_KEY])
        self.assert_sealed(GOOD_KEY)
        self.assert_key_never_exposed(run, GOOD_KEY)
        for call in self.calls("gcloud"):
            self.assertEqual(call["file_logging_disabled"], "true", call["argv"])

    def test_the_named_key_is_reused_without_listing(self):
        self.env["STUB_GCLOUD_KEYS"] = f"{EXISTING_ID}={DISPLAY}"
        run = Run([SETUP, "--route", "gcloud", "--project", "agent-harbor-voice-poc", "--key-id", EXISTING_ID],
                  self.env)
        rc = run.wait()
        self.assertEqual(rc, 0, run.text())
        self.assertEqual(self.creates(), [])
        self.assertNotIn(["services", "api-keys", "list"], self.gcloud_cmds())
        self.assertEqual(self.key_string_reads(),
                         [f"projects/agent-harbor-voice-poc/locations/global/keys/{EXISTING_ID}"])
        self.assert_sealed(GOOD_KEY)

    def test_several_existing_keys_stop_and_ask_for_one(self):
        self.env["STUB_GCLOUD_KEYS"] = (f"{EXISTING_ID}={DISPLAY};"
                                        f"ah-voice-poc-gemini-20261105090000={DISPLAY}")
        run = Run([SETUP, "--route", "gcloud"], self.env)
        rc = run.wait()
        text = run.text()
        self.assertEqual(rc, 1, text)
        self.assertIn("Project zahary-sandbox has 2 keys this recipe made", text)
        self.assertIn(EXISTING_ID, text)
        self.assertIn("ah-voice-poc-gemini-20261105090000", text)
        self.assertIn("--key-id", text)
        self.assertEqual(self.creates(), [])
        self.assertEqual(self.key_string_reads(), [])
        self.assertEqual(self.seals(), [])

    def test_new_key_creates_even_when_one_exists(self):
        self.env["STUB_GCLOUD_KEYS"] = f"{EXISTING_ID}={DISPLAY}"
        run = self.gcloud_run("--new-key")
        run.send("yes")
        self.assertEqual(run.wait(), 0, run.text())
        self.assertEqual(len(self.creates()), 1)
        self.assertNotIn(["services", "api-keys", "list"], self.gcloud_cmds())

    def test_an_existing_key_that_fails_verification_is_not_sealed(self):
        self.env["STUB_GCLOUD_KEYS"] = f"{EXISTING_ID}={DISPLAY}"
        self.env["STUB_GCLOUD_KEY"] = BAD_KEY
        run = Run([SETUP, "--route", "gcloud"], self.env)
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn(f"the existing key {EXISTING_ID} did not pass verification", run.text())
        self.assertEqual(self.creates(), [])
        self.assertEqual(self.seals(), [])
        self.assert_key_never_exposed(run, BAD_KEY)

    def test_gcloud_route_verification_failure_refuses_to_seal(self):
        self.env["STUB_GCLOUD_KEY"] = BAD_KEY
        run = self.gcloud_run()
        run.send("y")
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("did not pass verification; nothing was sealed", run.text())
        self.assertIn("gcloud services api-keys delete projects/zahary-sandbox/locations/global/keys/", run.text())
        self.assertEqual(len(StubGemini.requests), 2)  # VOICE_GEMINI_VERIFY_ATTEMPTS
        self.assertEqual(self.seals(), [])
        self.assert_key_never_exposed(run, BAD_KEY)

    def test_gcloud_route_refuses_a_malformed_key_string(self):
        # Whatever gcloud returns goes into curl's config, so it must pass
        # the same format check as a pasted key.
        self.env["STUB_GCLOUD_KEY"] = 'AIzaFAKE-not-a-secret" -w injected'
        run = self.gcloud_run()
        run.send("yes")
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("could not read the new key's string; nothing was sealed", run.text())
        self.assertEqual(StubGemini.requests, [])
        self.assertEqual(self.seals(), [])

    def test_gcloud_route_stops_before_creating_when_the_api_is_disabled(self):
        self.env["STUB_GCLOUD_API_DISABLED"] = "1"
        run = Run([SETUP, "--route", "gcloud"], self.env)
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn(f"gcloud services enable {API_SERVICE} --project zahary-sandbox", run.text())
        self.assertNotIn("Type yes to continue", run.text())
        self.assertEqual(self.creates(), [])

    # -- gcloud login -----------------------------------------------------

    def assert_login_stop(self, run, rc, step):
        """Stopped with the documented status and what to do next, before
        anything was created or sealed."""
        text = run.text()
        self.assertEqual(rc, 3, text)
        self.assertIn("gcloud cannot use its login", text)
        self.assertIn(step, text)
        self.assertIn("  gcloud auth login\n", text)
        self.assertIn("just voice-gemini-key-setup --route url", text)
        self.assertIn("nothing was created and nothing was sealed", text)
        self.assertNotIn("Type yes to continue", text)
        self.assertEqual(self.creates(), [])
        self.assertEqual(self.seals(), [])
        self.assertEqual(StubGemini.requests, [])
        self.assert_key_never_exposed(run, FAKE_TOKEN)

    def test_an_expired_gcloud_login_is_detected_up_front(self):
        self.env["STUB_GCLOUD_AUTH"] = "reauth"
        run = Run([SETUP, "--route", "gcloud"], self.env)
        rc = run.wait()
        self.assert_login_stop(run, rc, "checking gcloud's login")
        self.assertIn("gcloud cannot use its login for operator@example.com", run.text())
        # gcloud's own reason is shown, so a misclassified failure is visible.
        self.assertIn("gcloud: ERROR: (gcloud.auth.print-access-token) There was a problem reauthenticating",
                      run.text())
        # Nothing after the check ran: no billing, services or create call.
        self.assertEqual(self.gcloud_cmds(), [["config", "get-value"], ["auth", "print-access-token"]])
        [probe] = [c for c in self.calls("gcloud") if c["argv"][:2] == ["auth", "print-access-token"]]
        # The check cannot prompt: prompts off and no terminal on stdin.
        self.assertIn("--quiet", probe["argv"])
        self.assertFalse(probe["stdin_tty"])

    def test_no_active_gcloud_account_stops_before_any_other_gcloud_call(self):
        self.env["STUB_GCLOUD_ACCOUNT"] = ""
        run = Run([SETUP, "--route", "gcloud"], self.env)
        rc = run.wait()
        self.assert_login_stop(run, rc, "reading gcloud's active account (there is none)")
        self.assertEqual(self.gcloud_cmds(), [["config", "get-value"]])

    def test_an_active_account_without_credentials_is_a_login_problem(self):
        self.env["STUB_GCLOUD_AUTH"] = "no-credentials"
        run = Run([SETUP, "--route", "gcloud", "--project", "other-project-1"], self.env)
        rc = run.wait()
        self.assert_login_stop(run, rc, "checking gcloud's login")
        # The rerun command keeps a non-default project.
        self.assertIn("just voice-gemini-key-setup --route gcloud --project other-project-1", run.text())
        self.assertEqual(self.gcloud_cmds(), [["config", "get-value"], ["auth", "print-access-token"]])

    def test_a_check_that_fails_for_another_reason_is_not_called_a_login_problem(self):
        self.env["STUB_GCLOUD_AUTH"] = "network"
        run = Run([SETUP, "--route", "gcloud"], self.env)
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("Max retries exceeded", run.text())
        self.assertIn("gcloud could not get an access token", run.text())
        self.assertNotIn("gcloud cannot use its login", run.text())
        self.assertEqual(self.gcloud_cmds(), [["config", "get-value"], ["auth", "print-access-token"]])
        self.assertEqual(self.creates(), [])

    def test_a_valid_gcloud_login_is_checked_first_and_the_route_proceeds(self):
        run = self.gcloud_run()
        run.send("no")
        rc = run.wait()
        self.assertEqual(rc, 1, run.text())
        self.assertIn("aborted without confirmation", run.text())
        self.assertEqual(self.gcloud_cmds()[:2], [["config", "get-value"], ["auth", "print-access-token"]])
        # Vacuity guard: the stub did print the token, to the script's
        # discarded stdout, so its absence everywhere below means something.
        self.assertTrue(any(c["argv"][:2] == ["auth", "print-access-token"] for c in self.calls("gcloud")))
        self.assert_key_never_exposed(run, FAKE_TOKEN)
        self.assertNotIn("cannot use its login", run.text())

    def test_the_billing_check_stops_the_same_way_on_a_reauth_failure(self):
        self.env["STUB_GCLOUD_REAUTH_ON"] = "billing"
        run = Run([SETUP, "--route", "gcloud"], self.env)
        rc = run.wait()
        self.assert_login_stop(run, rc, "reading project zahary-sandbox's billing state")
        self.assertIn("gcloud: ERROR: (gcloud.billing.projects.describe)", run.text())
        self.assertEqual(self.gcloud_cmds(), [["config", "get-value"], ["auth", "print-access-token"],
                                              ["billing", "projects"]])

    def test_a_billing_state_that_cannot_be_read_for_another_reason_is_shown_as_unknown(self):
        self.env["STUB_GCLOUD_BILLING_DENIED"] = "1"
        run = Run([SETUP, "--route", "gcloud"], self.env)
        run.expect("Type yes to continue:")
        self.assertIn("Billing:               unknown", run.text())
        self.assertNotIn("PERMISSION_DENIED", run.text())
        run.send("no")
        self.assertEqual(run.wait(), 1, run.text())

    def test_later_gcloud_steps_stop_the_same_way_on_a_reauth_failure(self):
        for where, step, confirm in (("services", "listing project zahary-sandbox's enabled services", False),
                                     ("list", "listing project zahary-sandbox's API keys", False),
                                     ("create", "creating the key", True)):
            with self.subTest(where=where):
                if os.path.exists(self.log):
                    os.remove(self.log)
                self.env["STUB_GCLOUD_REAUTH_ON"] = where
                run = Run([SETUP, "--route", "gcloud"], self.env)
                if confirm:
                    run.expect("Type yes to continue:")
                    run.send("yes")
                rc = run.wait()
                text = run.text()
                self.assertEqual(rc, 3, text)
                self.assertIn(step, text)
                self.assertIn("  gcloud auth login\n", text)
                self.assertIn("just voice-gemini-key-setup --route url", text)
                if not confirm:
                    self.assertEqual(self.creates(), [])
                self.assertEqual(self.seals(), [])
                self.assertEqual(StubGemini.requests, [])

    def test_a_long_login_error_still_stops_with_the_login_status(self):
        # 1 MiB of error output, far beyond a pipe's buffer: only its first
        # line is shown, and taking that line must not cost the exit status
        # (a writer killed by SIGPIPE under pipefail would make it 141).
        self.env["STUB_GCLOUD_AUTH"] = "reauth"
        self.env["STUB_GCLOUD_ERROR_TAIL"] = str(1 << 20)
        run = Run([SETUP, "--route", "gcloud"], self.env)
        rc = run.wait()
        self.assert_login_stop(run, rc, "checking gcloud's login")
        self.assertIn("gcloud: ERROR: (gcloud.auth.print-access-token) There was a problem reauthenticating",
                      run.text())
        self.assertNotIn("more of gcloud's error output", run.text())

    def test_the_url_route_needs_no_gcloud_login(self):
        self.env["STUB_GCLOUD_AUTH"] = "reauth"
        self.env["STUB_GCLOUD_ACCOUNT"] = ""
        run = Run([SETUP, "--route", "url", "--no-open"], self.env)
        run.expect("Paste the Gemini API key (input hidden):")
        run.send(GOOD_KEY)
        rc = run.wait()
        self.assertEqual(rc, 0, run.text())
        self.assertEqual(self.calls("gcloud"), [])
        self.assertNotIn("cannot use its login", run.text())
        self.assert_sealed(GOOD_KEY)


class ReaderTest(KeysTestBase):
    """keys/with-gemini-key, through gemini-key.sh: the one reader of the key
    file, as conductor/run.sh --talker gemini also uses it."""

    def assert_refused(self, result, *needles):
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(result.stdout, "", "the command ran without a usable key")
        for needle in needles:
            self.assertIn(needle, result.stderr)

    def test_a_present_file_reaches_the_child_environment_only(self):
        self.write_key_file(GOOD_KEY + "\n")
        result = self.assert_loads(GOOD_KEY)
        self.assertEqual(result.stderr, "")

    def test_a_key_file_with_a_crlf_and_blanks_is_trimmed(self):
        self.write_key_file("  " + GOOD_KEY + " \r\n\n")
        self.assert_loads(GOOD_KEY)

    def test_a_missing_file_fails_naming_the_path_the_variable_and_the_remedy(self):
        marker = os.path.join(self.tmp, "ran")
        result = subprocess.run([LOADER, "touch", marker], env=self.env, capture_output=True, text=True,
                                timeout=30)
        self.assert_refused(result, f"no Gemini API key at {self.key_path}",
                            "$AGENT_HARBOR_VOICE_CREDENTIALS_DIR",
                            f'mkdir -p -m 0700 "{self.key_dir}"',
                            f'( umask 077; cat > "{self.key_path}" )',
                            "just voice-gemini-key-setup --store local-file",
                            "Third-party developers", "home-switch")
        self.assertFalse(os.path.exists(marker))

    def test_an_empty_file_fails(self):
        self.write_key_file("\n")
        result = self.load()
        self.assert_refused(result, f"{self.key_path} is empty")

    def test_a_malformed_file_fails_without_printing_it(self):
        content = "GEMINI_API_KEY=" + GOOD_KEY
        self.write_key_file(content + "\n")
        result = self.load()
        self.assert_refused(result, "does not hold one Gemini API key")
        self.assertNotIn(GOOD_KEY, result.stderr)

    def test_the_override_directory_replaces_the_default(self):
        # A key in the default place must not be read when the variable is set.
        self.write_key_file(OTHER_KEY + "\n")
        override = os.path.join(self.tmp, "unlocked", SET)
        self.write_key_file(GOOD_KEY + "\n", key_dir=override)
        self.assert_loads(GOOD_KEY, extra_env={"AGENT_HARBOR_VOICE_CREDENTIALS_DIR": override})
        # An empty variable is unset: the default is read.
        self.assert_loads(OTHER_KEY, extra_env={"AGENT_HARBOR_VOICE_CREDENTIALS_DIR": ""})
        # A missing file under the override names the override's path.
        result = self.load(extra_env={"AGENT_HARBOR_VOICE_CREDENTIALS_DIR": os.path.join(self.tmp, "nowhere")})
        self.assert_refused(result, f"no Gemini API key at {os.path.join(self.tmp, 'nowhere', KEY_FILE)}")

    def test_xdg_config_home_moves_the_default(self):
        xdg = os.path.join(self.tmp, "xdg")
        self.write_key_file(GOOD_KEY + "\n", key_dir=os.path.join(xdg, "metacraft", "dev-credentials", SET))
        self.assert_loads(GOOD_KEY, extra_env={"XDG_CONFIG_HOME": xdg})

    def test_a_deployed_link_to_a_0600_file_is_accepted(self):
        # infra's module: the set directory 0700, the file a link to agenix's
        # decrypted copy (0600) in a directory agenix leaves 0755.
        agenix = os.path.join(self.tmp, "agenix", "mcl-dev-credentials", SET)
        os.makedirs(agenix)
        os.chmod(agenix, 0o755)
        target = os.path.join(agenix, KEY_FILE)
        with open(target, "w") as f:
            f.write(GOOD_KEY + "\n")
        os.chmod(target, 0o600)
        os.makedirs(self.key_dir, mode=0o700)
        os.chmod(self.key_dir, 0o700)
        os.symlink(target, self.key_path)
        self.assert_loads(GOOD_KEY)

    def test_a_link_to_a_readable_file_is_refused(self):
        target = os.path.join(self.tmp, "readable-key")
        with open(target, "w") as f:
            f.write(GOOD_KEY + "\n")
        os.chmod(target, 0o644)
        os.makedirs(self.key_dir, mode=0o700)
        os.chmod(self.key_dir, 0o700)
        os.symlink(target, self.key_path)
        result = self.load()
        self.assert_refused(result, f"the key file {self.key_path} must be accessible only to you",
                            "-rw-r--r--", f'chmod 600 "{self.key_path}"')
        self.assertNotIn(GOOD_KEY, result.stderr)

    def test_a_group_or_world_accessible_file_is_refused(self):
        for mode, shown in ((0o640, "-rw-r-----"), (0o604, "-rw----r--"), (0o620, "-rw--w----")):
            with self.subTest(mode=oct(mode)):
                self.write_key_file(GOOD_KEY + "\n", file_mode=mode)
                result = self.load()
                self.assert_refused(result, "must be accessible only to you", shown)
                self.assertNotIn(GOOD_KEY, result.stderr)

    def test_a_directory_that_is_not_0700_is_refused(self):
        for mode, shown in ((0o755, "drwxr-xr-x"), (0o750, "drwxr-x---")):
            with self.subTest(mode=oct(mode)):
                self.write_key_file(GOOD_KEY + "\n", dir_mode=mode)
                result = self.load()
                self.assert_refused(result, f"the key directory {self.key_dir} must be 0700", shown,
                                    f'chmod 700 "{self.key_dir}"')

    def test_a_dangling_link_is_explained(self):
        os.makedirs(self.key_dir, mode=0o700)
        missing = os.path.join(self.tmp, "agenix", "gone")
        os.symlink(missing, self.key_path)
        result = self.load()
        self.assert_refused(result, f"{self.key_path} is a link to {missing}, which does not exist",
                            "age identity")

    def test_a_key_in_the_environment_is_replaced_by_the_file(self):
        # The file is the only source: an environment key is not a fallback
        # and does not win either; GOOGLE_API_KEY is removed so talkers.py
        # cannot pick it up.
        self.write_key_file(GOOD_KEY + "\n")
        result = self.assert_loads(GOOD_KEY, extra_env={"GEMINI_API_KEY": BAD_KEY, "GOOGLE_API_KEY": OTHER_KEY})
        self.assertIn("GOOGLE_API_KEY unset", result.stdout)
        self.assertIn("note: ignoring GEMINI_API_KEY from the environment", result.stderr)
        self.assertIn("note: ignoring GOOGLE_API_KEY from the environment", result.stderr)
        for value in (BAD_KEY, OTHER_KEY):
            self.assertNotIn(value, result.stdout + result.stderr)

    def test_an_environment_key_is_no_fallback_for_a_missing_file(self):
        result = self.load(extra_env={"GEMINI_API_KEY": GOOD_KEY})
        self.assert_refused(result, f"no Gemini API key at {self.key_path}")
        self.assertNotIn(GOOD_KEY, result.stderr)

    def test_the_key_never_reaches_output_or_argv(self):
        self.write_key_file(GOOD_KEY + "\n")
        result = self.assert_loads(GOOD_KEY)
        # The child got it (digest above); nothing printed it, and no shim
        # saw it on a command line.
        self.assertNotIn(GOOD_KEY, result.stdout + result.stderr)
        self.assert_key_never_exposed(None, GOOD_KEY, allowed_file=self.key_path)


class NoKeychainTest(unittest.TestCase):
    """Static guard beside the runtime tripwire: no script on the key path
    calls `security` or names the old Keychain item."""

    def test_no_script_uses_the_keychain(self):
        scripts = [os.path.join(KEYS, n) for n in ("gemini-key-setup", "gemini-key.sh", "with-gemini-key")]
        scripts.append(RUN_SH)
        for path in scripts:
            with open(path) as f:
                text = f.read()
            with self.subTest(path=os.path.basename(path)):
                self.assertIsNone(re.search(r"\bsecurity\b|generic-password|agent-harbor\.voice-poc|[Kk]eychain",
                                            text))


if __name__ == "__main__":
    unittest.main()
